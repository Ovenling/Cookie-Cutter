//! Capture-time window geometry from KDE's optional Plasma Wayland interface.

use std::{
    collections::{HashMap, HashSet},
    io::ErrorKind,
    os::fd::{AsFd, BorrowedFd},
    time::Instant,
};

use cookie_cutter_core::{GlobalLogical, Rect};
use cookie_cutter_wayland::WaylandDiscovery;
use futures_lite::future;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::WaylandError,
    protocol::{wl_callback, wl_registry},
};

use super::{DesktopSnapshot, MAX_WINDOWS};
use bindings::org_kde_plasma_window_management as management;
use bindings::{org_kde_plasma_stacking_order as stack, org_kde_plasma_window as window};

// KDE's XML is bundled unmodified from plasma-wayland-protocols 1.21.0.
#[allow(
    dead_code,
    missing_debug_implementations,
    clippy::all,
    clippy::pedantic
)]
mod bindings {
    use wayland_client;
    use wayland_client::protocol::*;

    mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "src/window_targets/plasma-protocol/plasma-window-management.xml"
        );
    }

    use self::__interfaces::*;

    wayland_scanner::generate_client_code!(
        "src/window_targets/plasma-protocol/plasma-window-management.xml"
    );
}

const PROTOCOL_VERSION: u32 = 20; // The first version that reports capture exclusion.
const MAX_MEMBERSHIPS: usize = 128;
const MAX_ID_LENGTH: usize = 64;
const KWIN: &str = "org.kde.KWin";

pub(super) fn snapshot(deadline: Instant) -> Option<DesktopSnapshot> {
    // An inherited WAYLAND_SOCKET is a single owned fd. Capture discovery,
    // rather than this optional provider, must be the one to consume it.
    if std::env::var_os("WAYLAND_SOCKET").is_some() {
        return None;
    }
    let mut discovery = WaylandDiscovery::connect_to_env_with_timeout(
        deadline.checked_duration_since(Instant::now())?,
    )
    .ok()?;
    let connection = discovery.connection().clone();
    let mut queue = connection.new_event_queue::<PlasmaState>();
    let handle = queue.handle();
    let mut state = PlasmaState::default();
    let _registry = connection.display().get_registry(&handle, ());

    synchronize(&mut discovery, &mut queue, &mut state, deadline)?;
    let manager = state.manager.clone()?;
    synchronize(&mut discovery, &mut queue, &mut state, deadline)?;
    let _order = manager.get_stacking_order(&handle, ());
    synchronize(&mut discovery, &mut queue, &mut state, deadline)?;
    if !state.stacking_done {
        return None;
    }

    let outputs = discovery
        .snapshot()
        .outputs
        .into_iter()
        .map(|output| {
            let (x, y) = output.logical_position?;
            let (width, height) = output.logical_size?;
            let rect = rect(x, y, width, height)?;
            Some((output.name?, rect))
        })
        .collect::<Option<Vec<_>>>()?;
    if outputs.is_empty() {
        return None;
    }

    // Window metadata was collected in a short-lived Wayland connection. Close
    // it before querying the desktop's current workspace and activity.
    drop(queue);
    drop(connection);
    drop(discovery);
    let context = current_context(
        deadline,
        !state.windows.is_empty(),
        state
            .windows
            .values()
            .any(|window| !window.activities.is_empty()),
    )?;
    let windows = state.visible_windows(&context);
    Some(DesktopSnapshot { outputs, windows })
}

fn synchronize(
    discovery: &mut WaylandDiscovery,
    queue: &mut EventQueue<PlasmaState>,
    state: &mut PlasmaState,
    deadline: Instant,
) -> Option<()> {
    let connection = discovery.connection().clone();
    state.synchronized = false;
    connection.display().sync(&queue.handle(), ());
    while Instant::now() < deadline {
        queue.dispatch_pending(state).ok()?;
        discovery.dispatch_pending().ok()?;
        if state.invalid {
            return None;
        }
        if state.synchronized {
            return Some(());
        }
        match connection.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {
                wait(connection.as_fd(), PollFlags::OUT, deadline)?;
                continue;
            }
            Err(_) => return None,
        }
        let Some(read) = connection.prepare_read() else {
            continue;
        };
        wait(read.connection_fd(), PollFlags::IN, deadline)?;
        match read.read() {
            Ok(_) => {}
            Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
            Err(_) => return None,
        }
    }
    None
}

fn wait(fd: BorrowedFd<'_>, interest: PollFlags, deadline: Instant) -> Option<()> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    let timeout = Timespec {
        tv_sec: remaining.as_secs().try_into().ok()?,
        tv_nsec: remaining.subsec_nanos().into(),
    };
    let mut descriptor = [PollFd::from_borrowed_fd(fd, interest)];
    poll(&mut descriptor, Some(&timeout)).ok()?;
    let events = descriptor[0].revents();
    (events.contains(interest)
        && !events.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL))
    .then_some(())
}

#[derive(Default)]
struct PlasmaState {
    manager: Option<management::OrgKdePlasmaWindowManagement>,
    windows: HashMap<String, Window>,
    stacking: Vec<String>,
    stacking_done: bool,
    synchronized: bool,
    invalid: bool,
}

#[derive(Default)]
struct Window {
    frame: Option<Rect<GlobalLogical>>,
    flags: Option<u32>,
    desktops: HashSet<String>,
    activities: HashSet<String>,
    initialized: bool,
}

struct DesktopContext {
    showing_desktop: bool,
    desktop: String,
    activity: Option<String>,
}

impl PlasmaState {
    fn visible_windows(&self, context: &DesktopContext) -> Vec<Rect<GlobalLogical>> {
        if context.showing_desktop {
            return Vec::new();
        }
        let excluded =
            management::State::Minimized as u32 | management::State::ExcludeFromCapture as u32;
        let mut seen = HashSet::new();
        // KWin's stack is bottom-to-top. The editor's hit test uses the first target.
        self.stacking
            .iter()
            .rev()
            .filter(|id| seen.insert(*id))
            .filter_map(|id| self.windows.get(id))
            .filter(|window| {
                window.initialized
                    && window.flags.is_some_and(|flags| flags & excluded == 0)
                    && (window.desktops.is_empty() || window.desktops.contains(&context.desktop))
                    && (window.activities.is_empty()
                        || context
                            .activity
                            .as_ref()
                            .is_some_and(|id| window.activities.contains(id)))
            })
            .filter_map(|window| window.frame)
            .collect()
    }
}

fn current_context(
    deadline: Instant,
    windows_present: bool,
    needs_activity: bool,
) -> Option<DesktopContext> {
    if !windows_present {
        return Some(DesktopContext {
            showing_desktop: false,
            desktop: String::new(),
            activity: None,
        });
    }
    async_io::block_on(future::race(
        async {
            let bus = zbus::Connection::session().await.ok()?;
            let activity = async {
                if !needs_activity {
                    return None;
                }
                let reply = bus
                    .call_method(
                        Some("org.kde.ActivityManager"),
                        "/ActivityManager/Activities",
                        Some("org.kde.ActivityManager.Activities"),
                        "CurrentActivity",
                        &(),
                    )
                    .await
                    .ok()?;
                reply
                    .body()
                    .deserialize::<String>()
                    .ok()
                    .filter(|id| valid_id(id))
            };
            let (showing_desktop, (desktop, activity)) = future::zip(
                kwin_property::<bool>(&bus, "/KWin", KWIN, "showingDesktop"),
                future::zip(
                    kwin_property::<String>(
                        &bus,
                        "/VirtualDesktopManager",
                        "org.kde.KWin.VirtualDesktopManager",
                        "current",
                    ),
                    activity,
                ),
            )
            .await;
            let desktop = desktop.filter(|id| valid_id(id))?;
            Some(DesktopContext {
                showing_desktop: showing_desktop?,
                desktop,
                activity,
            })
        },
        async {
            async_io::Timer::at(deadline).await;
            None
        },
    ))
}

async fn kwin_property<T: TryFrom<zbus::zvariant::OwnedValue>>(
    bus: &zbus::Connection,
    path: &str,
    interface: &str,
    property: &str,
) -> Option<T> {
    // Query the exact property, without constructing a cache that reads all
    // properties and collects user-defined workspace names.
    let reply = bus
        .call_method(
            Some(KWIN),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(interface, property),
        )
        .await
        .ok()?;
    T::try_from(
        reply
            .body()
            .deserialize::<zbus::zvariant::OwnedValue>()
            .ok()?,
    )
    .ok()
}

fn rect(
    x: impl Into<f64>,
    y: impl Into<f64>,
    width: impl Into<f64>,
    height: impl Into<f64>,
) -> Option<Rect<GlobalLogical>> {
    let result = Rect::from_xywh(x.into(), y.into(), width.into(), height.into()).ok()?;
    (!result.is_empty()).then_some(result)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LENGTH
}

impl Dispatch<wl_registry::WlRegistry, ()> for PlasmaState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == management::OrgKdePlasmaWindowManagement::interface().name
            && version >= PROTOCOL_VERSION
            && state.manager.is_none()
        {
            state.manager = Some(registry.bind(name, PROTOCOL_VERSION, queue, ()));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for PlasmaState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.synchronized = true;
    }
}

impl Dispatch<management::OrgKdePlasmaWindowManagement, ()> for PlasmaState {
    fn event(
        state: &mut Self,
        manager: &management::OrgKdePlasmaWindowManagement,
        event: management::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let management::Event::WindowWithUuid { uuid, .. } = event {
            if state.windows.len() >= MAX_WINDOWS || !valid_id(&uuid) {
                state.invalid = true;
            } else {
                state.windows.entry(uuid.clone()).or_insert_with(|| {
                    manager.get_window_by_uuid(uuid.clone(), queue, uuid);
                    Window::default()
                });
            }
        }
    }
}

impl Dispatch<stack::OrgKdePlasmaStackingOrder, ()> for PlasmaState {
    fn event(
        state: &mut Self,
        _: &stack::OrgKdePlasmaStackingOrder,
        event: stack::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            stack::Event::Window { uuid } => {
                if state.stacking.len() >= MAX_WINDOWS || !valid_id(&uuid) {
                    state.invalid = true;
                } else {
                    state.stacking.push(uuid);
                }
            }
            stack::Event::Done => state.stacking_done = true,
        }
    }
}

impl Dispatch<window::OrgKdePlasmaWindow, String> for PlasmaState {
    fn event(
        state: &mut Self,
        _: &window::OrgKdePlasmaWindow,
        event: window::Event,
        id: &String,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(window) = state.windows.get_mut(id) else {
            return;
        };
        match event {
            window::Event::Geometry {
                x,
                y,
                width,
                height,
            } => window.frame = rect(x, y, width, height),
            window::Event::StateChanged { flags } => window.flags = Some(flags),
            window::Event::InitialState => window.initialized = true,
            window::Event::Unmapped => {
                state.windows.remove(id);
            }
            window::Event::VirtualDesktopEntered { id } => {
                state.invalid |= !add_membership(&mut window.desktops, id);
            }
            window::Event::VirtualDesktopLeft { is } => {
                window.desktops.remove(&is);
            }
            window::Event::ActivityEntered { id } => {
                state.invalid |= !add_membership(&mut window.activities, id);
            }
            window::Event::ActivityLeft { id } => {
                window.activities.remove(&id);
            }
            _ => {} // KDE sends names, PIDs and other metadata without being asked.
        }
    }
}

fn add_membership(memberships: &mut HashSet<String>, id: String) -> bool {
    if !valid_id(&id) || memberships.len() >= MAX_MEMBERSHIPS {
        return false;
    }
    memberships.insert(id);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_uses_frontmost_eligible_window_first() {
        let back = rect(-100, 20, 160, 120).unwrap();
        let front = rect(-40, 50, 200, 100).unwrap();
        let entry = |frame, flags, desktop: &str, activity: &str| Window {
            frame: Some(frame),
            flags: Some(flags),
            desktops: HashSet::from([desktop.to_owned()]),
            activities: HashSet::from([activity.to_owned()]),
            initialized: true,
        };
        let state = PlasmaState {
            stacking: [
                "back",
                "front",
                "wrong-desktop",
                "wrong-activity",
                "excluded",
                "minimized",
            ]
            .map(str::to_owned)
            .into(),
            windows: HashMap::from([
                ("back".into(), entry(back, 0, "current", "active")),
                ("front".into(), entry(front, 0, "current", "active")),
                ("wrong-desktop".into(), entry(front, 0, "other", "active")),
                ("wrong-activity".into(), entry(front, 0, "current", "other")),
                (
                    "excluded".into(),
                    entry(
                        front,
                        management::State::ExcludeFromCapture as u32,
                        "current",
                        "active",
                    ),
                ),
                (
                    "minimized".into(),
                    entry(
                        front,
                        management::State::Minimized as u32,
                        "current",
                        "active",
                    ),
                ),
            ]),
            ..PlasmaState::default()
        };
        let mut context = DesktopContext {
            showing_desktop: false,
            desktop: "current".into(),
            activity: Some("active".into()),
        };
        assert_eq!(state.visible_windows(&context), [front, back]);
        context.showing_desktop = true;
        assert!(state.visible_windows(&context).is_empty());
    }
}
