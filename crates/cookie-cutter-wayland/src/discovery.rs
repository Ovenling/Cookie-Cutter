use ovenling_wayland::{DiscoveryError, connect_wayland_until, dispatch_until};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    os::fd::{AsFd, BorrowedFd},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::ReadEventsGuard,
    protocol::{wl_callback, wl_output, wl_registry, wl_seat, wl_shm},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1,
};

use crate::{
    AdvertisedGlobal, CapabilityReport, KnownProtocol, OutputInfo, OutputMode, OutputSubpixel,
    OutputTransform, SeatInfo, capture::ActiveWlrCapture, ext_capture::ActiveExtCapture,
};

/// Maximum time used by [`WaylandDiscovery::connect_to_env`] for socket
/// connection, registry enumeration, and initial output/seat metadata.
pub const DEFAULT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Registry and metadata changes observed after connecting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DiscoveryEvent {
    GlobalAdded {
        global: AdvertisedGlobal,
    },
    GlobalRemoved {
        registry_name: u32,
        interface: String,
    },
    OutputAdded {
        output: OutputInfo,
    },
    OutputChanged {
        output: OutputInfo,
    },
    OutputRemoved {
        registry_name: u32,
    },
    SeatAdded {
        seat: SeatInfo,
    },
    SeatChanged {
        seat: SeatInfo,
    },
    SeatRemoved {
        registry_name: u32,
    },
}

/// Immutable daemon-facing view of the currently discovered Wayland state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoverySnapshot {
    pub generation: u64,
    pub capabilities: CapabilityReport,
    pub outputs: Vec<OutputInfo>,
    pub seats: Vec<SeatInfo>,
    /// Events not yet removed with [`WaylandDiscovery::take_events`].
    pub events: Vec<DiscoveryEvent>,
}

/// Live registry/metadata boundary owned by the daemon's Wayland thread.
///
/// Construction completes a bounded registry barrier and one bounded metadata
/// barrier. No screen content is requested, and this type exposes no
/// capture-success API.
#[derive(Debug)]
pub struct WaylandDiscovery {
    pub(crate) connection: Connection,
    pub(crate) registry: wl_registry::WlRegistry,
    pub(crate) event_queue: EventQueue<DiscoveryState>,
    pub(crate) state: DiscoveryState,
}

impl WaylandDiscovery {
    /// Connects using `WAYLAND_SOCKET` or `WAYLAND_DISPLAY`, discovers globals,
    /// binds output/seat metadata objects, and completes their initial bounded
    /// setup using [`DEFAULT_DISCOVERY_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError`] when environment-based connection, registry
    /// initialization, or the initial metadata synchronization fails.
    pub fn connect_to_env() -> Result<Self, DiscoveryError> {
        Self::connect_to_env_with_timeout(DEFAULT_DISCOVERY_TIMEOUT)
    }

    /// Connects and completes initial discovery within one overall `timeout`.
    ///
    /// Unlike `wayland_client::globals::registry_queue_init`, this method does
    /// not use a blocking roundtrip. The socket connection and both setup
    /// barriers are driven by a deadline-aware poll loop, so unrelated Wayland
    /// events cannot extend the deadline.
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError::Timeout`] if the overall deadline expires.
    pub fn connect_to_env_with_timeout(timeout: Duration) -> Result<Self, DiscoveryError> {
        Self::connect_to_env_cancellable(timeout, &AtomicBool::new(false))
    }

    /// Cancellable form of [`Self::connect_to_env_with_timeout`].
    ///
    /// `cancel` is observed before connection and at most every 20 ms while
    /// waiting for the compositor. No helper thread is detached on timeout or
    /// cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError::Cancelled`] when `cancel` becomes true, or
    /// [`DiscoveryError::Timeout`] when the single overall deadline expires.
    pub fn connect_to_env_cancellable(
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<Self, DiscoveryError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(DiscoveryError::TimeoutOverflow)?;
        let timeout_ms = timeout.as_millis();
        let connection = connect_wayland_until(deadline, timeout_ms, cancel)?;
        Self::initialize_connection(connection, deadline, timeout_ms, cancel)
    }

    fn initialize_connection(
        connection: Connection,
        deadline: Instant,
        timeout_ms: u128,
        cancel: &AtomicBool,
    ) -> Result<Self, DiscoveryError> {
        let mut event_queue = connection.new_event_queue::<DiscoveryState>();
        let mut state = DiscoveryState::new(Vec::new());
        let queue_handle = event_queue.handle();
        let registry = connection.display().get_registry(&queue_handle, ());
        await_barrier(
            &connection,
            &mut event_queue,
            &mut state,
            DiscoveryBarrier::Registry,
            deadline,
            timeout_ms,
            cancel,
        )?;

        state.bind_initial(&registry, &queue_handle);
        await_barrier(
            &connection,
            &mut event_queue,
            &mut state,
            DiscoveryBarrier::Metadata,
            deadline,
            timeout_ms,
            cancel,
        )?;

        Ok(Self {
            connection,
            registry,
            event_queue,
            state,
        })
    }

    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    #[must_use]
    pub fn snapshot(&self) -> DiscoverySnapshot {
        self.state.snapshot()
    }

    /// Removes and returns queued topology/metadata notifications.
    pub fn take_events(&mut self) -> Vec<DiscoveryEvent> {
        std::mem::take(&mut self.state.events)
    }

    /// Dispatches events already read from the Wayland socket.
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError`] on protocol, connection, or dispatch failure.
    pub fn dispatch_pending(&mut self) -> Result<usize, DiscoveryError> {
        Ok(self.event_queue.dispatch_pending(&mut self.state)?)
    }

    /// Waits for and dispatches at least one batch of Wayland events.
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError`] on protocol, connection, or dispatch failure.
    pub fn blocking_dispatch(&mut self) -> Result<usize, DiscoveryError> {
        Ok(self.event_queue.blocking_dispatch(&mut self.state)?)
    }

    /// Completes a display synchronization roundtrip and dispatches its events.
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError`] on protocol, connection, or dispatch failure.
    pub fn roundtrip(&mut self) -> Result<usize, DiscoveryError> {
        Ok(self.event_queue.roundtrip(&mut self.state)?)
    }

    /// Flushes pending outbound Wayland requests.
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError`] when the compositor connection cannot be flushed.
    pub fn flush(&self) -> Result<(), DiscoveryError> {
        self.connection.flush()?;
        Ok(())
    }

    /// Prepares an event-loop-coordinated socket read.
    ///
    /// After `ReadEventsGuard::read`, call [`Self::dispatch_pending`]. If this
    /// returns `None`, dispatch pending events before preparing another read.
    #[must_use]
    pub fn prepare_read(&self) -> Option<ReadEventsGuard> {
        self.connection.prepare_read()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscoveryBarrier {
    Registry,
    Metadata,
}

fn await_barrier(
    connection: &Connection,
    event_queue: &mut EventQueue<DiscoveryState>,
    state: &mut DiscoveryState,
    barrier: DiscoveryBarrier,
    deadline: Instant,
    timeout_ms: u128,
    cancel: &AtomicBool,
) -> Result<(), DiscoveryError> {
    connection.display().sync(&event_queue.handle(), barrier);
    dispatch_until(
        connection,
        event_queue,
        state,
        |s| s.barrier_complete(barrier),
        deadline,
        timeout_ms,
        cancel,
    )
}

impl AsFd for WaylandDiscovery {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.event_queue.as_fd()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RegistryObject(u32);

#[derive(Debug)]
pub(crate) struct DiscoveryState {
    pub(crate) globals: Vec<AdvertisedGlobal>,
    pub(crate) outputs: BTreeMap<u32, OutputInfo>,
    pub(crate) output_proxies: BTreeMap<u32, wl_output::WlOutput>,
    pub(crate) capture_shm: Option<(u32, wl_shm::WlShm)>,
    xdg_outputs: BTreeMap<u32, zxdg_output_v1::ZxdgOutputV1>,
    xdg_output_manager: Option<(u32, ZxdgOutputManagerV1)>,
    seats: BTreeMap<u32, SeatInfo>,
    seat_proxies: BTreeMap<u32, wl_seat::WlSeat>,
    events: Vec<DiscoveryEvent>,
    pub(crate) generation: u64,
    pub(crate) active_wlr_capture: Option<ActiveWlrCapture>,
    pub(crate) active_ext_capture: Option<ActiveExtCapture>,
    pub(crate) next_capture_id: u64,
    registry_barrier_complete: bool,
    metadata_barrier_complete: bool,
}

impl DiscoveryState {
    fn new(globals: Vec<AdvertisedGlobal>) -> Self {
        Self {
            globals,
            outputs: BTreeMap::new(),
            output_proxies: BTreeMap::new(),
            capture_shm: None,
            xdg_outputs: BTreeMap::new(),
            xdg_output_manager: None,
            seats: BTreeMap::new(),
            seat_proxies: BTreeMap::new(),
            events: Vec::new(),
            generation: 0,
            active_wlr_capture: None,
            active_ext_capture: None,
            next_capture_id: 1,
            registry_barrier_complete: false,
            metadata_barrier_complete: false,
        }
    }

    fn barrier_complete(&self, barrier: DiscoveryBarrier) -> bool {
        match barrier {
            DiscoveryBarrier::Registry => self.registry_barrier_complete,
            DiscoveryBarrier::Metadata => self.metadata_barrier_complete,
        }
    }

    fn snapshot(&self) -> DiscoverySnapshot {
        let outputs: Vec<_> = self.outputs.values().cloned().collect();
        let seats: Vec<_> = self.seats.values().cloned().collect();
        DiscoverySnapshot {
            generation: self.generation,
            capabilities: CapabilityReport::from_advertised(&self.globals, &seats),
            outputs,
            seats,
            events: self.events.clone(),
        }
    }

    fn record(&mut self, event: DiscoveryEvent) {
        self.generation = self.generation.wrapping_add(1);
        self.events.push(event);
    }

    fn bind_initial(
        &mut self,
        registry: &wl_registry::WlRegistry,
        queue_handle: &QueueHandle<Self>,
    ) {
        self.bind_xdg_manager_if_available(registry, queue_handle);
        self.bind_capture_shm_if_available(registry, queue_handle);
        let globals = self.globals.clone();
        for global in globals {
            match KnownProtocol::from_interface_name(&global.interface) {
                Some(KnownProtocol::Output) => {
                    self.bind_output(registry, queue_handle, &global);
                }
                Some(KnownProtocol::Seat) => {
                    self.bind_seat(registry, queue_handle, &global);
                }
                _ => {}
            }
        }
    }

    fn bind_capture_shm_if_available(
        &mut self,
        registry: &wl_registry::WlRegistry,
        queue_handle: &QueueHandle<Self>,
    ) {
        if self.capture_shm.is_some() {
            return;
        }
        let Some(global) = self
            .globals
            .iter()
            .find(|global| {
                global.interface == KnownProtocol::SharedMemory.interface_name()
                    && global.advertised_version > 0
            })
            .cloned()
        else {
            return;
        };
        let shm = registry.bind(global.registry_name, 1, queue_handle, ());
        self.capture_shm = Some((global.registry_name, shm));
    }

    fn bind_output(
        &mut self,
        registry: &wl_registry::WlRegistry,
        queue_handle: &QueueHandle<Self>,
        global: &AdvertisedGlobal,
    ) {
        if self.output_proxies.contains_key(&global.registry_name) || global.advertised_version == 0
        {
            return;
        }
        let version = global
            .advertised_version
            .min(wl_output::WlOutput::interface().version);
        let proxy = registry.bind(
            global.registry_name,
            version,
            queue_handle,
            RegistryObject(global.registry_name),
        );
        let info = OutputInfo::new(global.registry_name, global.advertised_version);
        self.outputs.insert(global.registry_name, info.clone());
        self.output_proxies.insert(global.registry_name, proxy);
        self.record(DiscoveryEvent::OutputAdded { output: info });
        self.attach_xdg_output(global.registry_name, queue_handle);
    }

    fn attach_xdg_output(&mut self, registry_name: u32, queue_handle: &QueueHandle<Self>) {
        if self.xdg_outputs.contains_key(&registry_name) {
            return;
        }
        let Some((_, manager)) = &self.xdg_output_manager else {
            return;
        };
        let Some(output) = self.output_proxies.get(&registry_name) else {
            return;
        };
        let xdg_output =
            manager.get_xdg_output(output, queue_handle, RegistryObject(registry_name));
        self.xdg_outputs.insert(registry_name, xdg_output);
    }

    fn bind_seat(
        &mut self,
        registry: &wl_registry::WlRegistry,
        queue_handle: &QueueHandle<Self>,
        global: &AdvertisedGlobal,
    ) {
        if self.seat_proxies.contains_key(&global.registry_name) || global.advertised_version == 0 {
            return;
        }
        let version = global
            .advertised_version
            .min(wl_seat::WlSeat::interface().version);
        let proxy = registry.bind(
            global.registry_name,
            version,
            queue_handle,
            RegistryObject(global.registry_name),
        );
        let info = SeatInfo::new(global.registry_name, global.advertised_version);
        self.seats.insert(global.registry_name, info.clone());
        self.seat_proxies.insert(global.registry_name, proxy);
        self.record(DiscoveryEvent::SeatAdded { seat: info });
    }

    fn bind_xdg_manager_if_available(
        &mut self,
        registry: &wl_registry::WlRegistry,
        queue_handle: &QueueHandle<Self>,
    ) {
        if self.xdg_output_manager.is_some() {
            return;
        }
        let Some(global) = self
            .globals
            .iter()
            .find(|global| global.interface == KnownProtocol::XdgOutput.interface_name())
            .cloned()
        else {
            return;
        };
        if global.advertised_version == 0 {
            return;
        }
        let version = global
            .advertised_version
            .min(ZxdgOutputManagerV1::interface().version);
        let manager = registry.bind(global.registry_name, version, queue_handle, ());
        self.xdg_output_manager = Some((global.registry_name, manager));

        let output_names: Vec<_> = self.output_proxies.keys().copied().collect();
        for output_name in output_names {
            self.attach_xdg_output(output_name, queue_handle);
        }
    }

    fn remove_global(
        &mut self,
        registry: &wl_registry::WlRegistry,
        queue_handle: &QueueHandle<Self>,
        registry_name: u32,
    ) {
        let removed = self
            .globals
            .iter()
            .find(|global| global.registry_name == registry_name)
            .cloned();
        self.globals
            .retain(|global| global.registry_name != registry_name);

        if let Some(xdg_output) = self.xdg_outputs.remove(&registry_name) {
            xdg_output.destroy();
        }
        if let Some(output) = self.output_proxies.remove(&registry_name) {
            if output.version() >= 3 {
                output.release();
            }
            self.outputs.remove(&registry_name);
            self.record(DiscoveryEvent::OutputRemoved { registry_name });
        }
        if let Some(seat) = self.seat_proxies.remove(&registry_name) {
            if seat.version() >= 5 {
                seat.release();
            }
            self.seats.remove(&registry_name);
            self.record(DiscoveryEvent::SeatRemoved { registry_name });
        }
        if self
            .xdg_output_manager
            .as_ref()
            .is_some_and(|(name, _)| *name == registry_name)
        {
            if let Some((_, manager)) = self.xdg_output_manager.take() {
                manager.destroy();
            }
            for (_, xdg_output) in std::mem::take(&mut self.xdg_outputs) {
                xdg_output.destroy();
            }
            self.bind_xdg_manager_if_available(registry, queue_handle);
        }
        if self
            .capture_shm
            .as_ref()
            .is_some_and(|(name, _)| *name == registry_name)
        {
            self.capture_shm = None;
            self.bind_capture_shm_if_available(registry, queue_handle);
        }

        if let Some(global) = removed {
            self.record(DiscoveryEvent::GlobalRemoved {
                registry_name,
                interface: global.interface,
            });
        }
    }

    fn changed_output(&mut self, registry_name: u32) {
        if let Some(output) = self.outputs.get(&registry_name).cloned() {
            self.record(DiscoveryEvent::OutputChanged { output });
        }
    }

    fn changed_seat(&mut self, registry_name: u32) {
        if let Some(seat) = self.seats.get(&registry_name).cloned() {
            self.record(DiscoveryEvent::SeatChanged { seat });
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for DiscoveryState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                let global = AdvertisedGlobal {
                    registry_name: name,
                    interface,
                    advertised_version: version,
                };
                state.globals.retain(|known| known.registry_name != name);
                state.globals.push(global.clone());
                if !state.registry_barrier_complete {
                    return;
                }
                state.record(DiscoveryEvent::GlobalAdded {
                    global: global.clone(),
                });
                match KnownProtocol::from_interface_name(&global.interface) {
                    Some(KnownProtocol::Output) => {
                        state.bind_output(registry, queue_handle, &global);
                    }
                    Some(KnownProtocol::Seat) => {
                        state.bind_seat(registry, queue_handle, &global);
                    }
                    Some(KnownProtocol::XdgOutput) => {
                        state.bind_xdg_manager_if_available(registry, queue_handle);
                    }
                    Some(KnownProtocol::SharedMemory) => {
                        state.bind_capture_shm_if_available(registry, queue_handle);
                    }
                    _ => {}
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if state.registry_barrier_complete {
                    state.remove_global(registry, queue_handle, name);
                } else {
                    state.globals.retain(|global| global.registry_name != name);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, DiscoveryBarrier> for DiscoveryState {
    fn event(
        state: &mut Self,
        _callback: &wl_callback::WlCallback,
        event: wl_callback::Event,
        barrier: &DiscoveryBarrier,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            return;
        }
        match barrier {
            DiscoveryBarrier::Registry => state.registry_barrier_complete = true,
            DiscoveryBarrier::Metadata => state.metadata_barrier_complete = true,
        }
    }
}

impl Dispatch<wl_output::WlOutput, RegistryObject> for DiscoveryState {
    fn event(
        state: &mut Self,
        _output: &wl_output::WlOutput,
        event: wl_output::Event,
        data: &RegistryObject,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let Some(info) = state.outputs.get_mut(&data.0) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                x,
                y,
                physical_width,
                physical_height,
                subpixel,
                make,
                model,
                transform,
            } => {
                info.compositor_position = Some((x, y));
                info.physical_size_mm = (physical_width > 0 && physical_height > 0)
                    .then_some((physical_width, physical_height));
                info.subpixel = map_subpixel(subpixel);
                info.make = (!make.is_empty()).then_some(make);
                info.model = (!model.is_empty()).then_some(model);
                info.transform = map_transform(transform);
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                let flags = match flags {
                    WEnum::Value(flags) => Some(flags),
                    WEnum::Unknown(_) => None,
                };
                info.update_mode(OutputMode {
                    width,
                    height,
                    refresh_millihz: refresh,
                    current: flags
                        .as_ref()
                        .is_some_and(|flags| flags.contains(wl_output::Mode::Current)),
                    preferred: flags
                        .as_ref()
                        .is_some_and(|flags| flags.contains(wl_output::Mode::Preferred)),
                });
            }
            wl_output::Event::Done => info.wl_done = true,
            wl_output::Event::Scale { factor } => info.scale = factor.max(1),
            wl_output::Event::Name { name } => info.name = Some(name),
            wl_output::Event::Description { description } => {
                info.description = Some(description);
            }
            _ => {}
        }
        state.changed_output(data.0);
    }
}

impl Dispatch<wl_seat::WlSeat, RegistryObject> for DiscoveryState {
    fn event(
        state: &mut Self,
        _seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        data: &RegistryObject,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let Some(info) = state.seats.get_mut(&data.0) else {
            return;
        };
        match event {
            wl_seat::Event::Capabilities { capabilities } => {
                let capabilities = match capabilities {
                    WEnum::Value(capabilities) => Some(capabilities),
                    WEnum::Unknown(_) => None,
                };
                info.has_pointer = capabilities
                    .as_ref()
                    .is_some_and(|value| value.contains(wl_seat::Capability::Pointer));
                info.has_keyboard = capabilities
                    .as_ref()
                    .is_some_and(|value| value.contains(wl_seat::Capability::Keyboard));
                info.has_touch = capabilities
                    .as_ref()
                    .is_some_and(|value| value.contains(wl_seat::Capability::Touch));
            }
            wl_seat::Event::Name { name } => info.name = Some(name),
            _ => {}
        }
        state.changed_seat(data.0);
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for DiscoveryState {
    fn event(
        _state: &mut Self,
        _manager: &ZxdgOutputManagerV1,
        _event: <ZxdgOutputManagerV1 as Proxy>::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, RegistryObject> for DiscoveryState {
    fn event(
        state: &mut Self,
        _output: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        data: &RegistryObject,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let Some(info) = state.outputs.get_mut(&data.0) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                info.logical_position = Some((x, y));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                info.logical_size = Some((width, height));
            }
            zxdg_output_v1::Event::Done => info.xdg_done = true,
            zxdg_output_v1::Event::Name { name } => info.name = Some(name),
            zxdg_output_v1::Event::Description { description } => {
                info.description = Some(description);
            }
            _ => {}
        }
        state.changed_output(data.0);
    }
}

#[allow(clippy::match_wildcard_for_single_variants)]
pub(crate) fn map_transform(transform: WEnum<wl_output::Transform>) -> OutputTransform {
    match transform {
        WEnum::Value(value) => match value {
            wl_output::Transform::Normal => OutputTransform::Normal,
            wl_output::Transform::_90 => OutputTransform::Rotate90,
            wl_output::Transform::_180 => OutputTransform::Rotate180,
            wl_output::Transform::_270 => OutputTransform::Rotate270,
            wl_output::Transform::Flipped => OutputTransform::Flipped,
            wl_output::Transform::Flipped90 => OutputTransform::Flipped90,
            wl_output::Transform::Flipped180 => OutputTransform::Flipped180,
            wl_output::Transform::Flipped270 => OutputTransform::Flipped270,
            _ => OutputTransform::Unknown(value as u32),
        },
        WEnum::Unknown(raw) => OutputTransform::Unknown(raw),
    }
}

#[allow(clippy::match_wildcard_for_single_variants)]
fn map_subpixel(subpixel: WEnum<wl_output::Subpixel>) -> OutputSubpixel {
    match subpixel {
        WEnum::Value(value) => match value {
            wl_output::Subpixel::Unknown => OutputSubpixel::Unknown,
            wl_output::Subpixel::None => OutputSubpixel::None,
            wl_output::Subpixel::HorizontalRgb => OutputSubpixel::HorizontalRgb,
            wl_output::Subpixel::HorizontalBgr => OutputSubpixel::HorizontalBgr,
            wl_output::Subpixel::VerticalRgb => OutputSubpixel::VerticalRgb,
            wl_output::Subpixel::VerticalBgr => OutputSubpixel::VerticalBgr,
            _ => OutputSubpixel::Unrecognized(value as u32),
        },
        WEnum::Unknown(raw) => OutputSubpixel::Unrecognized(raw),
    }
}

#[cfg(test)]
mod tests {
    use std::{os::unix::net::UnixStream, sync::atomic::Ordering};
    use std::{
        sync::{Arc, atomic::AtomicBool},
        thread,
    };

    use super::*;

    fn stalled_connection() -> (Connection, UnixStream) {
        let (client, server) = UnixStream::pair().expect("create local Wayland socket pair");
        let connection = Connection::from_socket(client).expect("wrap local Wayland socket");
        (connection, server)
    }

    #[test]
    fn stalled_registry_is_bounded_by_the_overall_deadline() {
        let (connection, _server) = stalled_connection();
        let timeout = Duration::from_millis(35);
        let deadline = Instant::now()
            .checked_add(timeout)
            .expect("short deadline fits");
        let started = Instant::now();

        let error = WaylandDiscovery::initialize_connection(
            connection,
            deadline,
            timeout.as_millis(),
            &AtomicBool::new(false),
        )
        .expect_err("a silent compositor must time out");

        assert!(matches!(error, DiscoveryError::Timeout { timeout_ms: 35 }));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn public_pre_cancelled_setup_returns_before_environment_access() {
        let cancelled = AtomicBool::new(true);

        let error =
            WaylandDiscovery::connect_to_env_cancellable(Duration::from_secs(5), &cancelled)
                .expect_err("pre-cancelled setup must stop");

        assert!(matches!(error, DiscoveryError::Cancelled));
    }

    #[test]
    fn zero_timeout_expires_before_environment_access() {
        let error = WaylandDiscovery::connect_to_env_with_timeout(Duration::ZERO)
            .expect_err("zero-duration setup must time out");

        assert!(matches!(error, DiscoveryError::Timeout { timeout_ms: 0 }));
    }

    #[test]
    fn cancellation_interrupts_a_stalled_registry_wait() {
        let (connection, _server) = stalled_connection();
        let timeout = Duration::from_secs(5);
        let deadline = Instant::now()
            .checked_add(timeout)
            .expect("short deadline fits");
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancelled);
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            worker_cancel.store(true, Ordering::Release);
        });
        let started = Instant::now();

        let error = WaylandDiscovery::initialize_connection(
            connection,
            deadline,
            timeout.as_millis(),
            &cancelled,
        )
        .expect_err("cancelled setup must stop");
        worker.join().expect("cancellation worker finishes");

        assert!(matches!(error, DiscoveryError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
