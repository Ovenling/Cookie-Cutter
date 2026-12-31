use std::{
    io::ErrorKind,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use cookie_cutter_core::{ImageMemoryBudget, ImageMemoryReservation};
use rustix::event::{PollFd, PollFlags};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, backend::WaylandError, protocol::wl_shm,
};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_frame_v1, ext_image_copy_capture_manager_v1,
        ext_image_copy_capture_session_v1,
    },
};

use crate::{
    BudgetedCaptureTransaction, CaptureBackend, CaptureDamage, CaptureFrame, CaptureFrameLayout,
    CaptureTransaction, ExtCaptureFailureReason, KnownProtocol, OutputInfo, OutputTransform,
    PresentationTimestamp, WaylandDiscovery, WlrCaptureError, WlrCaptureOptions,
    capture::{
        CANCELLATION_POLL_INTERVAL, ResourceUsage, SharedMemoryBacking, allocate_backing,
        dispatch_error, duration_to_timespec, image_memory_error, map_shm_format, poll_retry,
        pread_exact, reserve_resources,
    },
    discovery::{DiscoveryState, map_transform},
};

// A compositor controls how many damage events describe one frame. Retain
// useful fine-grained metadata for ordinary frames, then collapse an excessive
// stream into one conservative bounding rectangle instead of allowing the
// daemon's resident metadata to grow without a protocol-defined bound.
const MAX_DAMAGE_RECTS_PER_FRAME: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExtObjectKey {
    transaction_id: u64,
    output_registry_name: u32,
}

#[derive(Debug, Default)]
struct ConstraintBatch {
    started: bool,
    size: Option<(u32, u32)>,
    shm_formats: Vec<wl_shm::Format>,
}

#[derive(Debug, Default)]
struct DamageSet {
    rectangles: Vec<CaptureDamage>,
    coalesced: bool,
}

impl DamageSet {
    fn record(&mut self, damage: CaptureDamage) {
        if self.coalesced {
            let existing = self
                .rectangles
                .first_mut()
                .expect("a coalesced damage set retains one rectangle");
            *existing = damage_union(*existing, damage);
            return;
        }
        if self.rectangles.len() < MAX_DAMAGE_RECTS_PER_FRAME {
            self.rectangles.push(damage);
            return;
        }

        let mut bounding = damage;
        for existing in self.rectangles.drain(..) {
            bounding = damage_union(bounding, existing);
        }
        self.rectangles.push(bounding);
        self.coalesced = true;
    }

    fn is_empty(&self) -> bool {
        self.rectangles.is_empty()
    }

    fn take(&mut self) -> Vec<CaptureDamage> {
        self.coalesced = false;
        std::mem::take(&mut self.rectangles)
    }
}

fn damage_union(left: CaptureDamage, right: CaptureDamage) -> CaptureDamage {
    let min_x = left.x.min(right.x);
    let min_y = left.y.min(right.y);
    // Every operand was already validated inside one u32-sized buffer. Use
    // u64 for the edge arithmetic so the aggregation cannot wrap even when a
    // malformed unit-test value reaches this private helper.
    let max_x = (u64::from(left.x) + u64::from(left.width))
        .max(u64::from(right.x) + u64::from(right.width));
    let max_y = (u64::from(left.y) + u64::from(left.height))
        .max(u64::from(right.y) + u64::from(right.height));
    CaptureDamage {
        x: min_x,
        y: min_y,
        width: u32::try_from(max_x.saturating_sub(u64::from(min_x))).unwrap_or(u32::MAX),
        height: u32::try_from(max_y.saturating_sub(u64::from(min_y))).unwrap_or(u32::MAX),
    }
}

#[derive(Debug, Clone, Copy)]
struct ExtConstraints {
    layout: CaptureFrameLayout,
    wire_format: wl_shm::Format,
}

#[derive(Debug)]
struct PendingExtFrame {
    transaction_index: usize,
    output: OutputInfo,
    source: ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    session: ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
    frame: Option<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1>,
    constraint_batch: ConstraintBatch,
    constraints: Option<ExtConstraints>,
    backing: Option<SharedMemoryBacking>,
    transform: Option<OutputTransform>,
    damage: DamageSet,
    presentation_timestamp: Option<PresentationTimestamp>,
    result: Option<CaptureFrame>,
}

/// Protocol objects and resources for an in-flight ext transaction.
#[derive(Debug)]
pub(crate) struct ActiveExtCapture {
    id: u64,
    topology_generation: u64,
    options: WlrCaptureOptions,
    source_manager:
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    capture_manager: ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    shm: wl_shm::WlShm,
    frames: std::collections::BTreeMap<u32, PendingExtFrame>,
    resources: ResourceUsage,
    memory_reservation: ImageMemoryReservation,
    cancel: Arc<AtomicBool>,
    submitted: bool,
    failure: Option<WlrCaptureError>,
}

impl ActiveExtCapture {
    fn constraints_ready(&self) -> bool {
        self.frames
            .values()
            .all(|pending| pending.constraints.is_some() && !pending.constraint_batch.started)
    }

    fn complete(&self) -> bool {
        self.frames.values().all(|pending| pending.result.is_some())
    }

    fn destroy(mut self) {
        for pending in self.frames.values_mut() {
            if let Some(frame) = pending.frame.take() {
                frame.destroy();
            }
            if let Some(backing) = pending.backing.take() {
                backing.buffer.destroy();
            }
            pending.session.destroy();
            pending.source.destroy();
        }
        self.capture_manager.destroy();
        self.source_manager.destroy();
    }

    fn into_transaction(mut self) -> Result<BudgetedCaptureTransaction, WlrCaptureError> {
        let mut frames = Vec::with_capacity(self.frames.len());
        for pending in self.frames.values_mut() {
            let Some(frame) = pending.result.take() else {
                self.destroy();
                return Err(WlrCaptureError::Dispatch {
                    message: "ext capture completion barrier had a missing frame".to_owned(),
                });
            };
            frames.push(frame);
        }
        frames.sort_by_key(|frame| frame.transaction_index);
        for pending in self.frames.values() {
            pending.session.destroy();
            pending.source.destroy();
        }
        self.capture_manager.destroy();
        self.source_manager.destroy();
        self.memory_reservation
            .try_resize(self.resources.bytes)
            .map_err(image_memory_error)?;
        Ok(BudgetedCaptureTransaction {
            transaction: CaptureTransaction {
                backend: CaptureBackend::ExtImageCopy,
                topology_generation: self.topology_generation,
                frames,
            },
            reservation: self.memory_reservation,
        })
    }
}

impl WaylandDiscovery {
    /// Captures every active output with ext image-copy capture v1.
    ///
    /// Sources, sessions, and frame objects are created back-to-back. After
    /// every session advertises a complete constraint batch, all buffers are
    /// allocated before any capture is submitted; attach, full damage, and
    /// capture requests are then emitted together and flushed once.
    ///
    /// # Errors
    ///
    /// Returns an all-or-nothing error. This method never falls back to wlr.
    pub fn capture_all_outputs_ext(
        &mut self,
        options: WlrCaptureOptions,
    ) -> Result<CaptureTransaction, WlrCaptureError> {
        let budget = ImageMemoryBudget::new(options.max_transaction_bytes);
        self.capture_all_outputs_ext_with_budget(
            options,
            &budget,
            &Arc::new(AtomicBool::new(false)),
        )
        .map(BudgetedCaptureTransaction::into_unbudgeted)
    }

    pub(crate) fn capture_all_outputs_ext_with_budget(
        &mut self,
        options: WlrCaptureOptions,
        memory_budget: &ImageMemoryBudget,
        cancel: &Arc<AtomicBool>,
    ) -> Result<BudgetedCaptureTransaction, WlrCaptureError> {
        let options = options.validate()?;
        if cancel.load(Ordering::Acquire) {
            return Err(WlrCaptureError::Cancelled);
        }
        let deadline = Instant::now().checked_add(options.timeout).ok_or_else(|| {
            WlrCaptureError::InvalidOptions {
                reason: "capture timeout overflows the monotonic clock".to_owned(),
            }
        })?;
        self.event_queue
            .dispatch_pending(&mut self.state)
            .map_err(|error| dispatch_error(&error))?;
        self.start_ext_capture(options, memory_budget, Arc::clone(cancel))?;

        loop {
            if cancel.load(Ordering::Acquire) {
                self.cancel_ext_capture()?;
                return Err(WlrCaptureError::Cancelled);
            }
            self.event_queue
                .dispatch_pending(&mut self.state)
                .map_err(|error| {
                    self.abort_ext_capture();
                    dispatch_error(&error)
                })?;
            if cancel.load(Ordering::Acquire) {
                self.cancel_ext_capture()?;
                return Err(WlrCaptureError::Cancelled);
            }
            let started_generation = self
                .state
                .active_ext_capture
                .as_ref()
                .map(|capture| capture.topology_generation)
                .ok_or_else(|| WlrCaptureError::Dispatch {
                    message: "active ext capture transaction disappeared".to_owned(),
                })?;
            if self.state.generation != started_generation {
                let error = WlrCaptureError::TopologyChanged {
                    started_generation,
                    current_generation: self.state.generation,
                };
                self.abort_ext_capture();
                return Err(error);
            }
            if let Some(error) = self
                .state
                .active_ext_capture
                .as_mut()
                .and_then(|capture| capture.failure.take())
            {
                self.abort_ext_capture();
                return Err(error);
            }
            if Instant::now() >= deadline {
                self.abort_ext_capture();
                return Err(WlrCaptureError::Timeout {
                    timeout_ms: options.timeout.as_millis(),
                });
            }

            let should_submit = self
                .state
                .active_ext_capture
                .as_ref()
                .is_some_and(|capture| !capture.submitted && capture.constraints_ready());
            if should_submit {
                let queue_handle = self.event_queue.handle();
                if let Err(error) = submit_ext_frames(&mut self.state, &queue_handle) {
                    self.abort_ext_capture();
                    return Err(error);
                }
                if let Err(error) = self.connection.flush() {
                    self.abort_ext_capture();
                    return Err(WlrCaptureError::Io {
                        operation: "ext capture submission flush",
                        message: error.to_string(),
                    });
                }
                continue;
            }

            if self
                .state
                .active_ext_capture
                .as_ref()
                .is_some_and(ActiveExtCapture::complete)
            {
                let Some(capture) = self.state.active_ext_capture.take() else {
                    return Err(WlrCaptureError::Dispatch {
                        message: "active ext capture disappeared at completion".to_owned(),
                    });
                };
                let result = capture.into_transaction();
                self.connection
                    .flush()
                    .map_err(|error| WlrCaptureError::Io {
                        operation: "successful ext capture cleanup flush",
                        message: error.to_string(),
                    })?;
                return result;
            }

            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                self.abort_ext_capture();
                return Err(WlrCaptureError::Timeout {
                    timeout_ms: options.timeout.as_millis(),
                });
            };
            let Some(read_guard) = self.connection.prepare_read() else {
                continue;
            };
            if let Err(error) = self.connection.flush() {
                drop(read_guard);
                self.abort_ext_capture();
                return Err(WlrCaptureError::Io {
                    operation: "ext Wayland connection flush",
                    message: error.to_string(),
                });
            }
            let poll_window = remaining.min(CANCELLATION_POLL_INTERVAL);
            let timeout = duration_to_timespec(poll_window);
            let poll_deadline = Instant::now()
                .checked_add(poll_window)
                .unwrap_or(deadline)
                .min(deadline);
            let mut descriptors = [PollFd::from_borrowed_fd(
                read_guard.connection_fd(),
                PollFlags::IN | PollFlags::ERR | PollFlags::HUP,
            )];
            match poll_retry(&mut descriptors, poll_deadline, &timeout) {
                Ok(0) => {
                    drop(read_guard);
                }
                Ok(_) => match read_guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) => {
                        self.abort_ext_capture();
                        return Err(WlrCaptureError::Io {
                            operation: "ext Wayland socket read",
                            message: error.to_string(),
                        });
                    }
                },
                Err(error) => {
                    drop(read_guard);
                    self.abort_ext_capture();
                    return Err(WlrCaptureError::Io {
                        operation: "ext Wayland socket poll",
                        message: error.to_string(),
                    });
                }
            }
        }
    }

    fn start_ext_capture(
        &mut self,
        options: WlrCaptureOptions,
        memory_budget: &ImageMemoryBudget,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), WlrCaptureError> {
        if self.state.active_ext_capture.is_some() || self.state.active_wlr_capture.is_some() {
            return Err(WlrCaptureError::AlreadyActive);
        }
        let source_global =
            required_global(&self.state, KnownProtocol::ExtOutputImageCaptureSource)?;
        let capture_global = required_global(&self.state, KnownProtocol::ExtImageCopyCapture)?;
        let shm_global = required_global(&self.state, KnownProtocol::SharedMemory)?;
        let outputs: Vec<_> = self
            .state
            .outputs
            .iter()
            .filter_map(|(name, output)| {
                self.state
                    .output_proxies
                    .get(name)
                    .map(|proxy| (*name, output.clone(), proxy.clone()))
            })
            .collect();
        if outputs.is_empty() {
            return Err(WlrCaptureError::NoOutputs);
        }
        if outputs.len() > options.max_outputs {
            return Err(WlrCaptureError::TooManyOutputs {
                count: outputs.len(),
                limit: options.max_outputs,
            });
        }
        if outputs.len() != self.state.outputs.len() {
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: None,
                reason: "an output metadata record has no live wl_output proxy".to_owned(),
            });
        }
        let shm = self
            .state
            .capture_shm
            .as_ref()
            .filter(|(registry_name, _)| *registry_name == shm_global.registry_name)
            .map(|(_, shm)| shm.clone())
            .ok_or(WlrCaptureError::BackendUnavailable {
                interface: KnownProtocol::SharedMemory.interface_name(),
            })?;
        let queue_handle = self.event_queue.handle();
        let registry = &self.registry;
        let source_manager: ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 =
            registry.bind(source_global.registry_name, 1, &queue_handle, ());
        let capture_manager: ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1 =
            registry.bind(capture_global.registry_name, 1, &queue_handle, ());

        let transaction_id = self.state.next_capture_id;
        self.state.next_capture_id = self.state.next_capture_id.wrapping_add(1).max(1);
        let capture_options = if options.overlay_cursor {
            ext_image_copy_capture_manager_v1::Options::PaintCursors
        } else {
            ext_image_copy_capture_manager_v1::Options::empty()
        };
        let mut frames = std::collections::BTreeMap::new();
        for (transaction_index, (registry_name, output, output_proxy)) in
            outputs.into_iter().enumerate()
        {
            let key = ExtObjectKey {
                transaction_id,
                output_registry_name: registry_name,
            };
            let source = source_manager.create_source(&output_proxy, &queue_handle, ());
            let session =
                capture_manager.create_session(&source, capture_options, &queue_handle, key);
            let frame = session.create_frame(&queue_handle, key);
            frames.insert(
                registry_name,
                PendingExtFrame {
                    transaction_index,
                    output,
                    source,
                    session,
                    frame: Some(frame),
                    constraint_batch: ConstraintBatch::default(),
                    constraints: None,
                    backing: None,
                    transform: None,
                    damage: DamageSet::default(),
                    presentation_timestamp: None,
                    result: None,
                },
            );
        }
        self.state.active_ext_capture = Some(ActiveExtCapture {
            id: transaction_id,
            topology_generation: self.state.generation,
            options,
            source_manager,
            capture_manager,
            shm,
            frames,
            resources: ResourceUsage {
                bytes: 0,
                pixels: 0,
                largest_frame_bytes: 0,
            },
            memory_reservation: memory_budget.try_reserve(0).map_err(image_memory_error)?,
            cancel,
            submitted: false,
            failure: None,
        });
        if let Err(error) = self.connection.flush() {
            self.abort_ext_capture();
            return Err(WlrCaptureError::Io {
                operation: "initial ext source/session/frame flush",
                message: error.to_string(),
            });
        }
        Ok(())
    }

    fn abort_ext_capture(&mut self) {
        if let Some(capture) = self.state.active_ext_capture.take() {
            capture.destroy();
            let _ = self.connection.flush();
        }
    }

    fn cancel_ext_capture(&mut self) -> Result<(), WlrCaptureError> {
        if let Some(capture) = self.state.active_ext_capture.take() {
            capture.destroy();
            self.connection
                .flush()
                .map_err(|error| WlrCaptureError::Io {
                    operation: "cancelled ext capture cleanup flush",
                    message: error.to_string(),
                })?;
        }
        Ok(())
    }
}

fn required_global(
    state: &DiscoveryState,
    protocol: KnownProtocol,
) -> Result<crate::AdvertisedGlobal, WlrCaptureError> {
    state
        .globals
        .iter()
        .find(|global| {
            global.interface == protocol.interface_name() && global.advertised_version > 0
        })
        .cloned()
        .ok_or(WlrCaptureError::BackendUnavailable {
            interface: protocol.interface_name(),
        })
}

fn submit_ext_frames(
    state: &mut DiscoveryState,
    queue_handle: &QueueHandle<DiscoveryState>,
) -> Result<(), WlrCaptureError> {
    let Some(active) = state.active_ext_capture.as_ref() else {
        return Err(WlrCaptureError::Dispatch {
            message: "ext transaction disappeared before frame submission".to_owned(),
        });
    };
    if active.submitted {
        return Ok(());
    }
    if active.cancel.load(Ordering::Acquire) {
        return Err(WlrCaptureError::Cancelled);
    }
    let plans: Vec<_> = active
        .frames
        .iter()
        .map(|(registry_name, pending)| {
            let constraints = pending
                .constraints
                .ok_or_else(|| WlrCaptureError::InvalidFrame {
                    output_registry_name: Some(*registry_name),
                    reason: "ext frame has no complete buffer constraints".to_owned(),
                })?;
            let frame = pending
                .frame
                .clone()
                .ok_or_else(|| WlrCaptureError::InvalidFrame {
                    output_registry_name: Some(*registry_name),
                    reason: "ext frame object disappeared before submission".to_owned(),
                })?;
            Ok((*registry_name, constraints, frame))
        })
        .collect::<Result<_, WlrCaptureError>>()?;
    let shm = active.shm.clone();
    let options = active.options;
    let mut resources = active.resources;
    for (_, constraints, _) in &plans {
        resources = reserve_resources(resources, constraints.layout, options)?;
    }
    let peak_bytes = resources
        .bytes
        .checked_add(resources.largest_frame_bytes)
        .ok_or(WlrCaptureError::TransactionTooLarge {
            limit: options.max_transaction_bytes,
        })?;
    state
        .active_ext_capture
        .as_mut()
        .expect("active ext capture was checked above")
        .memory_reservation
        .try_resize(peak_bytes)
        .map_err(image_memory_error)?;

    let mut allocated = Vec::with_capacity(plans.len());
    for (registry_name, constraints, frame) in plans {
        if state
            .active_ext_capture
            .as_ref()
            .is_some_and(|active| active.cancel.load(Ordering::Acquire))
        {
            destroy_allocated(allocated);
            return Err(WlrCaptureError::Cancelled);
        }
        let backing = match allocate_backing(
            &shm,
            constraints.layout,
            constraints.wire_format,
            queue_handle,
        ) {
            Ok(backing) => backing,
            Err(mut error) => {
                attach_output(&mut error, registry_name);
                destroy_allocated(allocated);
                return Err(error);
            }
        };
        let Ok(width) = i32::try_from(constraints.layout.width) else {
            backing.buffer.destroy();
            destroy_allocated(allocated);
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: Some(registry_name),
                reason: "ext frame width exceeds damage request limits".to_owned(),
            });
        };
        let Ok(height) = i32::try_from(constraints.layout.height) else {
            backing.buffer.destroy();
            destroy_allocated(allocated);
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: Some(registry_name),
                reason: "ext frame height exceeds damage request limits".to_owned(),
            });
        };
        allocated.push((registry_name, frame, width, height, backing));
    }

    let Some(active) = state.active_ext_capture.as_mut() else {
        destroy_allocated(allocated);
        return Err(WlrCaptureError::Dispatch {
            message: "ext transaction disappeared during frame allocation".to_owned(),
        });
    };
    active.resources = resources;
    let mut submissions = Vec::with_capacity(allocated.len());
    let mut allocated = allocated.into_iter();
    while let Some((registry_name, frame, width, height, backing)) = allocated.next() {
        let buffer = backing.buffer.clone();
        let Some(pending) = active.frames.get_mut(&registry_name) else {
            backing.buffer.destroy();
            destroy_allocated(allocated.collect());
            return Err(WlrCaptureError::InvalidFrame {
                output_registry_name: Some(registry_name),
                reason: "ext frame state disappeared before submission".to_owned(),
            });
        };
        pending.backing = Some(backing);
        submissions.push((frame, buffer, width, height));
    }
    for (frame, buffer, width, height) in submissions {
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, width, height);
        frame.capture();
    }
    active.submitted = true;
    Ok(())
}

type AllocatedExtBuffer = (
    u32,
    ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
    i32,
    i32,
    SharedMemoryBacking,
);

fn destroy_allocated(allocated: Vec<AllocatedExtBuffer>) {
    for (_, _, _, _, backing) in allocated {
        backing.buffer.destroy();
    }
}

fn finish_constraint_batch(
    batch: &mut ConstraintBatch,
    options: WlrCaptureOptions,
    output_registry_name: u32,
) -> Result<ExtConstraints, WlrCaptureError> {
    let Some((width, height)) = batch.size else {
        return Err(WlrCaptureError::InvalidFrame {
            output_registry_name: Some(output_registry_name),
            reason: "ext constraint batch ended without buffer_size".to_owned(),
        });
    };
    let preference = [
        wl_shm::Format::Argb8888,
        wl_shm::Format::Xrgb8888,
        wl_shm::Format::Abgr8888,
        wl_shm::Format::Xbgr8888,
        wl_shm::Format::Rgba8888,
        wl_shm::Format::Rgbx8888,
        wl_shm::Format::Bgra8888,
        wl_shm::Format::Bgrx8888,
    ];
    let wire_format = preference
        .into_iter()
        .find(|candidate| batch.shm_formats.contains(candidate))
        .ok_or_else(|| WlrCaptureError::InvalidFrame {
            output_registry_name: Some(output_registry_name),
            reason: "ext session advertised no supported 32-bit wl_shm format".to_owned(),
        })?;
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| WlrCaptureError::InvalidFrame {
            output_registry_name: Some(output_registry_name),
            reason: "ext wl_shm stride overflowed".to_owned(),
        })?;
    let layout =
        CaptureFrameLayout::checked(width, height, stride, map_shm_format(wire_format), options)
            .map_err(|mut error| {
                attach_output(&mut error, output_registry_name);
                error
            })?;
    *batch = ConstraintBatch::default();
    Ok(ExtConstraints {
        layout,
        wire_format,
    })
}

fn validate_damage(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    layout: CaptureFrameLayout,
    output_registry_name: u32,
) -> Result<CaptureDamage, WlrCaptureError> {
    if x < 0 || y < 0 || width <= 0 || height <= 0 {
        return Err(WlrCaptureError::InvalidFrame {
            output_registry_name: Some(output_registry_name),
            reason: format!("invalid ext damage rectangle ({x}, {y}) {width}x{height}"),
        });
    }
    let x = u32::try_from(x).map_err(|_| WlrCaptureError::InvalidFrame {
        output_registry_name: Some(output_registry_name),
        reason: "ext damage x does not fit u32".to_owned(),
    })?;
    let y = u32::try_from(y).map_err(|_| WlrCaptureError::InvalidFrame {
        output_registry_name: Some(output_registry_name),
        reason: "ext damage y does not fit u32".to_owned(),
    })?;
    let width = u32::try_from(width).map_err(|_| WlrCaptureError::InvalidFrame {
        output_registry_name: Some(output_registry_name),
        reason: "ext damage width does not fit u32".to_owned(),
    })?;
    let height = u32::try_from(height).map_err(|_| WlrCaptureError::InvalidFrame {
        output_registry_name: Some(output_registry_name),
        reason: "ext damage height does not fit u32".to_owned(),
    })?;
    if x.checked_add(width)
        .is_none_or(|right| right > layout.width)
        || y.checked_add(height)
            .is_none_or(|bottom| bottom > layout.height)
    {
        return Err(WlrCaptureError::InvalidFrame {
            output_registry_name: Some(output_registry_name),
            reason: format!(
                "ext damage rectangle ({x}, {y}) {width}x{height} exceeds {}x{} buffer",
                layout.width, layout.height
            ),
        });
    }
    Ok(CaptureDamage {
        x,
        y,
        width,
        height,
    })
}

fn finish_ext_frame(state: &mut DiscoveryState, key: ExtObjectKey) {
    if state.active_ext_capture.as_ref().is_some_and(|active| {
        active.id == key.transaction_id && active.cancel.load(Ordering::Acquire)
    }) {
        fail_active(state, WlrCaptureError::Cancelled);
        return;
    }
    let Some(active) = state.active_ext_capture.as_mut() else {
        return;
    };
    if active.id != key.transaction_id || active.failure.is_some() {
        return;
    }
    let Some(pending) = active.frames.get_mut(&key.output_registry_name) else {
        return;
    };
    let Some(constraints) = pending.constraints else {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "ext ready arrived without active constraints".to_owned(),
            },
        );
        return;
    };
    let Some(transform) = pending.transform else {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "ext ready arrived without transform metadata".to_owned(),
            },
        );
        return;
    };
    let Some(presentation_timestamp) = pending.presentation_timestamp else {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "ext ready arrived without presentation_time metadata".to_owned(),
            },
        );
        return;
    };
    if pending.damage.is_empty() {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "first ext frame carried no damage metadata".to_owned(),
            },
        );
        return;
    }
    let Some(backing) = pending.backing.take() else {
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "ext ready arrived without an attached wl_shm buffer".to_owned(),
            },
        );
        return;
    };
    let Ok(byte_len) = usize::try_from(constraints.layout.byte_len()) else {
        backing.buffer.destroy();
        if let Some(frame) = pending.frame.take() {
            frame.destroy();
        }
        fail_active(
            state,
            WlrCaptureError::InvalidFrame {
                output_registry_name: Some(key.output_registry_name),
                reason: "ext frame does not fit this platform's address space".to_owned(),
            },
        );
        return;
    };
    let mut bytes = crate::CaptureBytes::zeroed(byte_len);
    let read_result = pread_exact(&backing.fd, &mut bytes);
    backing.buffer.destroy();
    if let Some(frame) = pending.frame.take() {
        frame.destroy();
    }
    if let Err(error) = read_result {
        fail_active(
            state,
            WlrCaptureError::Io {
                operation: "ext captured memfd read",
                message: error.to_string(),
            },
        );
        return;
    }
    pending.result = Some(CaptureFrame {
        transaction_index: pending.transaction_index,
        output: pending.output.clone(),
        layout: constraints.layout,
        buffer_transform: transform,
        source_y_inverted: false,
        source_flags: 0,
        presentation_timestamp,
        damage: pending.damage.take(),
        bytes,
    });
}

fn fail_active(state: &mut DiscoveryState, error: WlrCaptureError) {
    if let Some(active) = state.active_ext_capture.as_mut()
        && active.failure.is_none()
    {
        active.failure = Some(error);
    }
}

fn attach_output(error: &mut WlrCaptureError, output_registry_name: u32) {
    if let WlrCaptureError::InvalidFrame {
        output_registry_name: output,
        ..
    } = error
    {
        *output = Some(output_registry_name);
    }
}

fn ext_failure_reason(
    reason: WEnum<ext_image_copy_capture_frame_v1::FailureReason>,
) -> ExtCaptureFailureReason {
    match reason {
        WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::Unknown) => {
            ExtCaptureFailureReason::Unknown
        }
        WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints) => {
            ExtCaptureFailureReason::BufferConstraints
        }
        WEnum::Value(ext_image_copy_capture_frame_v1::FailureReason::Stopped) => {
            ExtCaptureFailureReason::Stopped
        }
        WEnum::Value(value) => ExtCaptureFailureReason::Unrecognized(value as u32),
        WEnum::Unknown(raw) => ExtCaptureFailureReason::Unrecognized(raw),
    }
}

impl Dispatch<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1, ()>
    for DiscoveryState
{
    fn event(
        _state: &mut Self,
        _proxy: &ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        _event: ext_output_image_capture_source_manager_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_image_capture_source_v1::ExtImageCaptureSourceV1, ()> for DiscoveryState {
    fn event(
        _state: &mut Self,
        _proxy: &ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        _event: ext_image_capture_source_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1, ()>
    for DiscoveryState
{
    fn event(
        _state: &mut Self,
        _proxy: &ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
        _event: ext_image_copy_capture_manager_v1::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ExtObjectKey>
    for DiscoveryState
{
    fn event(
        state: &mut Self,
        _proxy: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        key: &ExtObjectKey,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let key = *key;
        let Some(active) = state
            .active_ext_capture
            .as_ref()
            .filter(|active| active.id == key.transaction_id)
        else {
            return;
        };
        if matches!(event, ext_image_copy_capture_session_v1::Event::Stopped) {
            fail_active(
                state,
                WlrCaptureError::ExtSessionStopped {
                    output_registry_name: key.output_registry_name,
                },
            );
            return;
        }
        if active.submitted {
            fail_active(
                state,
                WlrCaptureError::ExtConstraintsChanged {
                    output_registry_name: key.output_registry_name,
                },
            );
            return;
        }
        let options = active.options;
        let Some(pending) = state
            .active_ext_capture
            .as_mut()
            .and_then(|active| active.frames.get_mut(&key.output_registry_name))
        else {
            return;
        };
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                pending.constraint_batch.started = true;
                if pending
                    .constraint_batch
                    .size
                    .replace((width, height))
                    .is_some()
                {
                    fail_active(
                        state,
                        WlrCaptureError::InvalidFrame {
                            output_registry_name: Some(key.output_registry_name),
                            reason: "ext constraint batch sent duplicate buffer_size".to_owned(),
                        },
                    );
                }
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                pending.constraint_batch.started = true;
                if let WEnum::Value(format) = format
                    && !pending.constraint_batch.shm_formats.contains(&format)
                {
                    pending.constraint_batch.shm_formats.push(format);
                }
            }
            ext_image_copy_capture_session_v1::Event::DmabufDevice { .. }
            | ext_image_copy_capture_session_v1::Event::DmabufFormat { .. } => {
                pending.constraint_batch.started = true;
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                match finish_constraint_batch(
                    &mut pending.constraint_batch,
                    options,
                    key.output_registry_name,
                ) {
                    Ok(constraints) => pending.constraints = Some(constraints),
                    Err(error) => fail_active(state, error),
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, ExtObjectKey>
    for DiscoveryState
{
    fn event(
        state: &mut Self,
        _proxy: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        key: &ExtObjectKey,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        let key = *key;
        if state
            .active_ext_capture
            .as_ref()
            .is_none_or(|active| active.id != key.transaction_id)
        {
            return;
        }
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform { transform } => {
                let value = map_transform(transform);
                let Some(pending) = state
                    .active_ext_capture
                    .as_mut()
                    .and_then(|active| active.frames.get_mut(&key.output_registry_name))
                else {
                    return;
                };
                if pending.transform.replace(value).is_some() {
                    fail_active(
                        state,
                        WlrCaptureError::InvalidFrame {
                            output_registry_name: Some(key.output_registry_name),
                            reason: "ext frame sent duplicate transform metadata".to_owned(),
                        },
                    );
                }
            }
            ext_image_copy_capture_frame_v1::Event::Damage {
                x,
                y,
                width,
                height,
            } => {
                let layout = state
                    .active_ext_capture
                    .as_ref()
                    .and_then(|active| active.frames.get(&key.output_registry_name))
                    .and_then(|pending| pending.constraints)
                    .map(|constraints| constraints.layout);
                let Some(layout) = layout else {
                    fail_active(
                        state,
                        WlrCaptureError::InvalidFrame {
                            output_registry_name: Some(key.output_registry_name),
                            reason: "ext damage arrived without active constraints".to_owned(),
                        },
                    );
                    return;
                };
                match validate_damage(x, y, width, height, layout, key.output_registry_name) {
                    Ok(damage) => {
                        if let Some(pending) = state
                            .active_ext_capture
                            .as_mut()
                            .and_then(|active| active.frames.get_mut(&key.output_registry_name))
                        {
                            pending.damage.record(damage);
                        }
                    }
                    Err(error) => fail_active(state, error),
                }
            }
            ext_image_copy_capture_frame_v1::Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => match PresentationTimestamp::checked(tv_sec_hi, tv_sec_lo, tv_nsec) {
                Ok(timestamp) => {
                    if let Some(pending) = state
                        .active_ext_capture
                        .as_mut()
                        .and_then(|active| active.frames.get_mut(&key.output_registry_name))
                        && pending.presentation_timestamp.replace(timestamp).is_some()
                    {
                        fail_active(
                            state,
                            WlrCaptureError::InvalidFrame {
                                output_registry_name: Some(key.output_registry_name),
                                reason: "ext frame sent duplicate presentation_time metadata"
                                    .to_owned(),
                            },
                        );
                    }
                }
                Err(mut error) => {
                    attach_output(&mut error, key.output_registry_name);
                    fail_active(state, error);
                }
            },
            ext_image_copy_capture_frame_v1::Event::Ready => finish_ext_frame(state, key),
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                let reason = ext_failure_reason(reason);
                if let Some(pending) = state
                    .active_ext_capture
                    .as_mut()
                    .and_then(|active| active.frames.get_mut(&key.output_registry_name))
                {
                    if let Some(frame) = pending.frame.take() {
                        frame.destroy();
                    }
                    if let Some(backing) = pending.backing.take() {
                        backing.buffer.destroy();
                    }
                }
                fail_active(
                    state,
                    WlrCaptureError::ExtFrameFailed {
                        output_registry_name: key.output_registry_name,
                        reason,
                    },
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayland_client::protocol::wl_output;

    #[test]
    fn constraint_selection_is_deterministic_and_prefers_argb() {
        let mut batch = ConstraintBatch {
            started: true,
            size: Some((64, 32)),
            shm_formats: vec![wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888],
        };
        let constraints = finish_constraint_batch(&mut batch, WlrCaptureOptions::default(), 7)
            .expect("supported constraints");
        assert_eq!(constraints.layout.width, 64);
        assert_eq!(constraints.layout.height, 32);
        assert_eq!(constraints.layout.stride, 256);
        assert_eq!(constraints.layout.format, crate::ShmPixelFormat::Argb8888);
        assert!(!batch.started);
        assert!(batch.size.is_none());
        assert!(batch.shm_formats.is_empty());
    }

    #[test]
    fn constraint_batch_requires_size_and_supported_shm() {
        let mut no_size = ConstraintBatch {
            started: true,
            size: None,
            shm_formats: vec![wl_shm::Format::Argb8888],
        };
        assert!(finish_constraint_batch(&mut no_size, WlrCaptureOptions::default(), 4).is_err());

        let mut unsupported = ConstraintBatch {
            started: true,
            size: Some((20, 10)),
            shm_formats: vec![wl_shm::Format::Rgb565],
        };
        assert!(
            finish_constraint_batch(&mut unsupported, WlrCaptureOptions::default(), 4).is_err()
        );
    }

    #[test]
    fn damage_validation_rejects_negative_zero_and_out_of_bounds() {
        let layout = CaptureFrameLayout {
            width: 100,
            height: 50,
            stride: 400,
            format: crate::ShmPixelFormat::Argb8888,
        };
        assert_eq!(
            validate_damage(10, 5, 20, 10, layout, 3).expect("valid damage"),
            CaptureDamage {
                x: 10,
                y: 5,
                width: 20,
                height: 10,
            }
        );
        assert!(validate_damage(-1, 0, 1, 1, layout, 3).is_err());
        assert!(validate_damage(0, 0, 0, 1, layout, 3).is_err());
        assert!(validate_damage(90, 0, 11, 1, layout, 3).is_err());
    }

    #[test]
    fn ordinary_damage_metadata_is_retained_up_to_the_bound() {
        let mut damage = DamageSet::default();
        for x in 0..MAX_DAMAGE_RECTS_PER_FRAME {
            damage.record(CaptureDamage {
                x: u32::try_from(x).unwrap(),
                y: 0,
                width: 1,
                height: 1,
            });
        }

        assert_eq!(damage.rectangles.len(), MAX_DAMAGE_RECTS_PER_FRAME);
        assert!(!damage.coalesced);
    }

    #[test]
    fn excessive_damage_metadata_collapses_to_one_conservative_union() {
        let mut damage = DamageSet::default();
        for x in 0..MAX_DAMAGE_RECTS_PER_FRAME {
            damage.record(CaptureDamage {
                x: u32::try_from(x).unwrap(),
                y: 2,
                width: 1,
                height: 2,
            });
        }
        damage.record(CaptureDamage {
            x: 500,
            y: 10,
            width: 2,
            height: 3,
        });
        damage.record(CaptureDamage {
            x: 20,
            y: 0,
            width: 1,
            height: 1,
        });

        assert!(damage.coalesced);
        assert_eq!(
            damage.rectangles,
            vec![CaptureDamage {
                x: 0,
                y: 0,
                width: 502,
                height: 13,
            }]
        );

        assert_eq!(damage.take().len(), 1);
        assert!(damage.is_empty());
        assert!(!damage.coalesced);
    }

    #[test]
    fn preserves_unknown_ext_failure_reason() {
        assert_eq!(
            ext_failure_reason(WEnum::Unknown(91)),
            ExtCaptureFailureReason::Unrecognized(91)
        );
    }

    #[test]
    fn ext_constraints_use_shared_transaction_resource_limits() {
        let options = WlrCaptureOptions {
            max_total_pixels: 150,
            max_frame_bytes: 1_000,
            max_transaction_bytes: 70_000,
            ..WlrCaptureOptions::default()
        };
        let mut batch = ConstraintBatch {
            started: true,
            size: Some((10, 10)),
            shm_formats: vec![wl_shm::Format::Argb8888],
        };
        let constraints = finish_constraint_batch(&mut batch, options, 12).expect("valid frame");
        let empty = ResourceUsage {
            bytes: 0,
            pixels: 0,
            largest_frame_bytes: 0,
        };
        let one = reserve_resources(empty, constraints.layout, options).expect("one frame fits");
        assert!(matches!(
            reserve_resources(one, constraints.layout, options),
            Err(WlrCaptureError::TransactionTooManyPixels { limit: 150 })
        ));
    }

    #[test]
    fn ext_transform_metadata_preserves_rotation_and_unknown_values() {
        assert_eq!(
            map_transform(WEnum::Value(wl_output::Transform::_90)),
            OutputTransform::Rotate90
        );
        assert_eq!(
            map_transform(WEnum::Unknown(47)),
            OutputTransform::Unknown(47)
        );
    }
}
