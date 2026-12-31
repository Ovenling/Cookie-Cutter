//! Best-effort capture geometry with background pixel-based section detection.
//! No provider requests run on input or render paths.
// Retained for comparison while visual detection is being trialed.
#[cfg(test)]
#[allow(dead_code)]
mod accessibility;
mod gnome;
mod ipc_desktops;
mod plasma;
mod sway;
mod visual;
use crate::{CapturePresentation, PreparedCapture, owner_wake::OwnerWake};
use cookie_cutter_core::{
    EventNotifier, GlobalLogical, ImageMemoryBudget, Rect, config::LimitsConfig,
};
use cookie_cutter_editor_protocol::RegionTarget;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    env,
    io::{self, Read, Write},
    os::fd::AsFd,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
use visual::Sections;

const LOOKUP_TIMEOUT: Duration = Duration::from_millis(75);
const DESKTOP_LOOKUP_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_REPLY: usize = 2 * 1024 * 1024;
const MAX_WINDOWS: usize = 4096;

/// One compositor snapshot in global logical coordinates, frontmost window first.
#[derive(Clone)]
struct DesktopSnapshot {
    outputs: Vec<(String, Rect<GlobalLogical>)>,
    windows: Vec<Rect<GlobalLogical>>,
}

#[derive(Clone)]
enum GeometrySnapshot {
    Hyprland(Snapshot),
    Desktop(DesktopSnapshot),
}

struct WindowGeometry {
    index: usize,
    bounds: Rect<GlobalLogical>,
    hits: Vec<Rect<GlobalLogical>>,
}

impl GeometrySnapshot {
    fn len(&self) -> usize {
        match self {
            Self::Hyprland(snapshot) => snapshot.clients.len(),
            Self::Desktop(snapshot) => snapshot.windows.len(),
        }
    }

    fn windows(&self, presentations: &[CapturePresentation]) -> Vec<WindowGeometry> {
        match self {
            Self::Hyprland(snapshot) => snapshot.windows(presentations),
            Self::Desktop(snapshot) if snapshot.matches(presentations) => snapshot
                .windows
                .iter()
                .enumerate()
                .map(|(index, &bounds)| WindowGeometry {
                    index,
                    bounds,
                    hits: presentations
                        .iter()
                        .filter_map(|p| intersection(bounds, p.logical_rect))
                        .collect(),
                })
                .filter(|window| !window.hits.is_empty())
                .collect(),
            Self::Desktop(_) => Vec::new(),
        }
    }

    fn targets(
        &self,
        presentations: &[CapturePresentation],
        sections: &HashMap<usize, Sections>,
    ) -> Vec<RegionTarget> {
        let mut targets = Vec::new();
        for window in self.windows(presentations) {
            // Keep cross-output crops while hit-testing only intersections with
            // the actual captured displays.
            let Some(bounds) = presentations
                .iter()
                .filter_map(|p| intersection(window.bounds, p.logical_rect))
                .reduce(union_bounds)
            else {
                continue;
            };
            visual::append_targets(
                &mut targets,
                bounds,
                &window.hits,
                sections.get(&window.index),
                true,
            );
        }
        targets
    }
}

impl DesktopSnapshot {
    fn matches(&self, presentations: &[CapturePresentation]) -> bool {
        // The capture and IPC use logical coordinates, which can round by one
        // pixel on fractional outputs. Reject other sessions and layout races.
        self.outputs.len() == presentations.len()
            && presentations.iter().all(|presentation| {
                self.outputs.iter().any(|(name, bounds)| {
                    let captured = presentation.logical_rect;
                    name == &presentation.output_name
                        && (bounds.min.x - captured.min.x).abs() < 1.
                        && (bounds.min.y - captured.min.y).abs() < 1.
                        && (bounds.width() - captured.width()).abs() <= 1.
                        && (bounds.height() - captured.height()).abs() <= 1.
                })
            })
    }
}

/// One capture's background lookup. Results can arrive after the editor opens.
/// Only geometry is retained; polling never waits for the provider.
pub struct WindowLookup {
    windows_enabled: bool,
    sections_enabled: bool,
    receiver: Mutex<Receiver<LookupUpdate>>,
    snapshot: Option<GeometrySnapshot>,
    sections: HashMap<usize, Sections>,
    wake: OwnerWake,
    finished: bool,
    pixels: Option<mpsc::SyncSender<VisualInput>>,
}
impl std::fmt::Debug for WindowLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowLookup")
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}
struct VisualInput {
    capture: Arc<PreparedCapture>,
    memory: ImageMemoryBudget,
}
struct LookupPublisher {
    sender: mpsc::Sender<LookupUpdate>,
    wake: EventNotifier,
}
impl LookupPublisher {
    fn send(&self, update: LookupUpdate) -> Result<(), mpsc::SendError<LookupUpdate>> {
        self.sender.send(update)?;
        self.wake.notify();
        Ok(())
    }
}

enum LookupUpdate {
    SiblingGroup {
        client: usize,
        members: Vec<Rect<GlobalLogical>>,
    },
    Finished,
    Windows(GeometrySnapshot),
    Section {
        client: usize,
        bounds: Rect<GlobalLogical>,
    },
}
impl WindowLookup {
    #[must_use]
    pub fn start(windows: bool, sections: bool) -> Option<Self> {
        Self::start_with_limits(windows, sections, &LimitsConfig::default())
    }
    #[must_use]
    pub fn start_with_limits(windows: bool, sections: bool, limits: &LimitsConfig) -> Option<Self> {
        if !windows && !sections {
            return None;
        }
        let provider = Provider::discover()?;
        Self::start_with_provider(provider, windows, sections, limits.clone())
    }
    #[cfg(test)]
    fn start_at(path: PathBuf, windows: bool, sections: bool) -> Option<Self> {
        Self::start_with_provider(
            Provider::Hyprland(path),
            windows,
            sections,
            LimitsConfig::default(),
        )
    }
    fn start_with_provider(
        provider: Provider,
        windows: bool,
        sections: bool,
        limits: LimitsConfig,
    ) -> Option<Self> {
        if !windows && !sections {
            return None;
        }
        let (sender, rx) = mpsc::channel();
        let mut lookup = Self::from_receiver(rx)?;
        lookup.windows_enabled = windows;
        lookup.sections_enabled = sections;
        let input = if sections {
            let (pixels, input) = mpsc::sync_channel::<VisualInput>(1);
            lookup.pixels = Some(pixels);
            Some(input)
        } else {
            None
        };
        let tx = LookupPublisher {
            sender,
            wake: lookup.wake.notifier(),
        };
        thread::Builder::new()
            .name("cookie-cutter-window-bounds".into())
            .spawn(move || {
                if let Some(snapshot) = provider.snapshot() {
                    // Publish the fallback before waiting for captured pixels.
                    if tx.send(LookupUpdate::Windows(snapshot.clone())).is_ok() {
                        // Waiting for pixels holds no screenshot memory and ends
                        // immediately if capture fails or the editor is cancelled.
                        if let Some(input) = input
                            && let Ok(input) = input.recv()
                        {
                            enrich(
                                &snapshot,
                                &input.capture,
                                &input.memory,
                                &tx,
                                Instant::now()
                                    + Duration::from_millis(u64::from(
                                        limits.easy_section_selection_timeout_ms,
                                    )),
                                &limits,
                            );
                        }
                    }
                }
                let _ = tx.send(LookupUpdate::Finished);
            })
            .ok()?;
        Some(lookup)
    }
    fn from_receiver(receiver: Receiver<LookupUpdate>) -> Option<Self> {
        Some(Self {
            windows_enabled: true,
            sections_enabled: true,
            receiver: Mutex::new(receiver),
            snapshot: None,
            sections: HashMap::new(),
            wake: OwnerWake::new().ok()?,
            finished: false,
            pixels: None,
        })
    }
    /// Hand the background worker an immutable capture without copying its pixels.
    pub(crate) fn provide_pixels(
        &mut self,
        capture: Arc<PreparedCapture>,
        memory: ImageMemoryBudget,
    ) {
        if let Some(sender) = self.pixels.take() {
            let _ = sender.try_send(VisualInput { capture, memory });
        }
    }
    pub(crate) fn wake_source(&self) -> &OwnerWake {
        &self.wake
    }
    pub(crate) const fn is_finished(&self) -> bool {
        self.finished
    }

    /// Return an updated target set only when new geometry is available.
    /// The caller retains this lookup to collect later batches for the same capture.
    pub fn poll_ready(
        &mut self,
        presentations: &[CapturePresentation],
    ) -> Option<Vec<RegionTarget>> {
        let _ = self.wake.drain();
        let mut changed = false;
        let receiver = self
            .receiver
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            match receiver.try_recv() {
                Ok(LookupUpdate::Finished) => self.finished = true,
                Ok(LookupUpdate::Windows(windows)) => {
                    self.snapshot = Some(windows);
                    self.sections.clear();
                    changed = true;
                }
                Ok(LookupUpdate::SiblingGroup { client, members }) => {
                    if self.snapshot.as_ref().is_some_and(|s| client < s.len()) {
                        self.sections
                            .entry(client)
                            .or_default()
                            .sibling_groups
                            .push(members);
                        changed = true;
                    }
                }
                Ok(LookupUpdate::Section { client, bounds }) => {
                    if self.snapshot.as_ref().is_some_and(|s| client < s.len()) {
                        let sections = &mut self.sections.entry(client).or_default().bounds;
                        if !sections.contains(&bounds) {
                            sections.push(bounds);
                            changed = true;
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.finished = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if !changed {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        for sections in self.sections.values_mut() {
            sections
                .bounds
                .sort_by(|a, b| (a.width() * a.height()).total_cmp(&(b.width() * b.height())));
        }
        Some(
            snapshot
                .targets(presentations, &self.sections)
                .into_iter()
                .filter(|target| {
                    if target.section {
                        self.sections_enabled
                    } else {
                        self.windows_enabled
                    }
                })
                .collect(),
        )
    }
}

// The Linux provider and wake mechanism stay outside the pixel detector.
fn enrich(
    snapshot: &GeometrySnapshot,
    capture: &PreparedCapture,
    memory: &ImageMemoryBudget,
    tx: &LookupPublisher,
    deadline: Instant,
    limits: &LimitsConfig,
) {
    let started = Instant::now();
    let mut proposals = 0;
    let windows = snapshot.windows(&capture.presentations);
    let displays: Vec<_> = capture
        .outputs
        .iter()
        .map(|output| (output, output.snapshot.logical_rect))
        .collect();
    visual::analyze(
        windows.iter().map(|w| (w.index, w.bounds)),
        &displays,
        memory,
        deadline,
        limits,
        |client, sections| {
            for members in sections.sibling_groups {
                if Instant::now() >= deadline {
                    return false;
                }
                if tx
                    .send(LookupUpdate::SiblingGroup { client, members })
                    .is_err()
                {
                    return false;
                }
            }
            for bounds in sections.bounds {
                if Instant::now() >= deadline {
                    return false;
                }
                if tx.send(LookupUpdate::Section { client, bounds }).is_err() {
                    return false;
                }
                proposals += 1;
            }
            true
        },
    );
    eprintln!(
        "Cookie Cutter visual regions: sections={proposals} elapsed_ms={:.1}",
        started.elapsed().as_secs_f64() * 1000.
    );
}

enum Provider {
    X11,
    Hyprland(PathBuf),
    Sway(PathBuf),
    Niri,
    Mango,
    Wayfire,
    Gnome,
    Plasma,
}

impl Provider {
    fn discover() -> Option<Self> {
        if ovenling_hotkeys::x11_session() {
            return Some(Self::X11);
        }
        let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        for name in desktop.split(':') {
            match name.to_ascii_lowercase().as_str() {
                "hyprland" => return socket_path().map(Self::Hyprland),
                "sway" => return sway::socket_path().map(Self::Sway),
                "niri" => return Some(Self::Niri),
                "mango" | "mangowc" => return Some(Self::Mango),
                "wayfire" => return Some(Self::Wayfire),
                "gnome" => return Some(Self::Gnome),
                "kde" | "plasma" => return Some(Self::Plasma),
                "labwc" => return None,
                _ => {}
            }
        }
        // Preserve Hyprland support for installations that set only its IPC
        // variables. Other native compositors likewise export unique socket variables.
        socket_path()
            .map(Self::Hyprland)
            .or_else(|| sway::socket_path().map(Self::Sway))
            .or_else(|| env::var_os("NIRI_SOCKET").map(|_| Self::Niri))
            .or_else(|| env::var_os("MANGO_INSTANCE_SIGNATURE").map(|_| Self::Mango))
            .or_else(|| env::var_os("WAYFIRE_SOCKET").map(|_| Self::Wayfire))
    }

    fn snapshot(self) -> Option<GeometrySnapshot> {
        let desktop_deadline = Instant::now() + DESKTOP_LOOKUP_TIMEOUT;
        let desktop = match self {
            Self::X11 => {
                let d = ovenling_x11::Desktop::connect().ok()?;
                let outputs = d
                    .monitors()
                    .ok()?
                    .into_iter()
                    .map(|m| Some((m.name, crate::capture::x11::bounds(m.rect).ok()?)))
                    .collect::<Option<Vec<_>>>()?;
                let windows = d
                    .windows()
                    .ok()?
                    .into_iter()
                    .filter_map(|w| crate::capture::x11::bounds(w.rect).ok())
                    .collect();
                Some(DesktopSnapshot { outputs, windows })
            }
            Self::Hyprland(path) => {
                let deadline = Instant::now() + LOOKUP_TIMEOUT;
                let monitors =
                    serde_json::from_slice(&request(&path, b"j/monitors", deadline)?).ok()?;
                let clients: Vec<Client> =
                    serde_json::from_slice(&request(&path, b"j/clients", deadline)?).ok()?;
                return (clients.len() <= MAX_WINDOWS)
                    .then_some(GeometrySnapshot::Hyprland(Snapshot { monitors, clients }));
            }
            Self::Sway(path) => sway::snapshot(&path, desktop_deadline),
            Self::Niri => ipc_desktops::niri(desktop_deadline),
            Self::Mango => ipc_desktops::mango(desktop_deadline),
            Self::Wayfire => ipc_desktops::wayfire(desktop_deadline),
            Self::Gnome => gnome::snapshot(desktop_deadline),
            Self::Plasma => plasma::snapshot(desktop_deadline),
        }?;
        (desktop.windows.len() <= MAX_WINDOWS).then_some(GeometrySnapshot::Desktop(desktop))
    }
}

fn socket_path() -> Option<PathBuf> {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
    let signature = env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    if !runtime.is_absolute()
        || signature.is_empty()
        || signature.contains('/')
        || signature == "."
        || signature == ".."
    {
        return None;
    }
    let path = runtime.join("hypr").join(signature).join(".socket.sock");
    path.exists().then_some(path)
}

fn request(path: &Path, command: &[u8], deadline: Instant) -> Option<Vec<u8>> {
    let mut stream = connect_socket(path)?;
    write_request(&mut stream, command, deadline)?;
    read_reply(&mut stream, deadline)
}

fn connect_socket(path: &Path) -> Option<UnixStream> {
    // Nonblocking connect also bounds the full-listen-backlog case.
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .ok()?;
    connect(&fd, &SocketAddrUnix::new(path).ok()?).ok()?;
    Some(UnixStream::from(fd))
}

fn write_request(stream: &mut UnixStream, command: &[u8], deadline: Instant) -> Option<()> {
    let mut written = 0;
    while written < command.len() {
        wait_fd(stream, PollFlags::OUT, deadline)?;
        match stream.write(&command[written..]) {
            Ok(0) => return None,
            Ok(n) => written += n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return None,
        }
    }
    Some(())
}

fn read_reply(stream: &mut UnixStream, deadline: Instant) -> Option<Vec<u8>> {
    let mut result = Vec::new();
    let mut bytes = [0; 8192];
    loop {
        wait_fd(stream, PollFlags::IN, deadline)?;
        match stream.read(&mut bytes) {
            Ok(0) => return Some(result),
            Ok(n) if result.len() + n <= MAX_REPLY => result.extend_from_slice(&bytes[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Ok(_) | Err(_) => return None,
        }
    }
}

fn read_exact_reply(
    stream: &mut UnixStream,
    mut result: &mut [u8],
    deadline: Instant,
) -> Option<()> {
    while !result.is_empty() {
        wait_fd(stream, PollFlags::IN, deadline)?;
        match stream.read(result) {
            Ok(0) => return None,
            Ok(n) => result = &mut result[n..],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return None,
        }
    }
    Some(())
}

fn wait_fd<F: AsFd>(fd: &F, flags: PollFlags, deadline: Instant) -> Option<()> {
    let duration = deadline.checked_duration_since(Instant::now())?;
    let timeout = Timespec {
        tv_sec: duration.as_secs().try_into().ok()?,
        tv_nsec: duration.subsec_nanos().into(),
    };
    let mut fds = [PollFd::new(fd, flags)];
    (poll(&mut fds, Some(&timeout)).ok()? > 0).then_some(())
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
enum Workspace {
    // Hyprland 0.57 uses addresses; special and empty workspaces have no id.
    Address { address: String },
    Legacy { id: i64 },
}
impl Workspace {
    fn matches(&self, other: &Self) -> bool {
        let present = match self {
            Self::Address { address } => !address.is_empty(),
            Self::Legacy { id } => *id != 0,
        };
        present && self == other
    }

    fn is_special(&self) -> bool {
        match self {
            Self::Address { address } => address.starts_with("special:"),
            Self::Legacy { id } => *id < 0,
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Monitor {
    #[cfg(test)]
    #[serde(default)]
    id: i64,
    name: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    scale: f64,
    transform: u32,
    active_workspace: Workspace,
    special_workspace: Workspace,
    #[serde(default)]
    disabled: bool,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)] // Mirrors Hyprland IPC fields.
struct Client {
    #[cfg(test)]
    #[serde(default)]
    pid: u32,
    #[cfg(test)]
    #[serde(default)]
    monitor: i64,
    mapped: bool,
    hidden: bool,
    #[serde(default)]
    visible: Option<bool>,
    at: [f64; 2],
    size: [f64; 2],
    workspace: Workspace,
    floating: bool,
    pinned: bool,
    #[serde(default)]
    fullscreen: u8,
    #[serde(default)]
    allowed_over_fullscreen: bool,
    #[serde(default, rename = "focusHistoryID")]
    focus_history_i_d: Option<i64>,
}
#[derive(Clone)]
struct Snapshot {
    monitors: Vec<Monitor>,
    clients: Vec<Client>,
}
impl Snapshot {
    fn visible_clients(&self, presentations: &[CapturePresentation]) -> Vec<(usize, &Client)> {
        let monitors: Vec<_> = presentations
            .iter()
            .filter_map(|output| {
                self.monitors
                    .iter()
                    .find(|m| m.name == output.output_name && m.matches(output.logical_rect))
            })
            .collect();
        let workspace_visible = |workspace: &Workspace| {
            monitors.iter().any(|m| {
                m.active_workspace.matches(workspace) || m.special_workspace.matches(workspace)
            })
        };
        let fullscreen_workspaces: Vec<_> = self
            .clients
            .iter()
            .filter(|c| c.mapped && !c.hidden && c.fullscreen != 0)
            .map(|c| c.workspace.clone())
            .collect();
        let mut clients: Vec<_> = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.mapped
                    && !c.hidden
                    && c.visible != Some(false)
                    && (c.pinned || workspace_visible(&c.workspace))
                    && (!fullscreen_workspaces.contains(&c.workspace)
                        || c.fullscreen != 0
                        || c.pinned
                        || (c.floating && c.allowed_over_fullscreen))
            })
            .collect();
        // Hyprland 0.56 renders the client array back-to-front within each pass:
        // tiled (focused last), floating, fullscreen/allowed-over-fullscreen,
        // special workspace, then pinned. Focus history is not floating z-order.
        clients.sort_by_key(|(index, c)| {
            (
                c.pinned,
                c.workspace.is_special(),
                if c.fullscreen != 0 {
                    2
                } else if c.floating
                    && c.allowed_over_fullscreen
                    && fullscreen_workspaces.contains(&c.workspace)
                {
                    3
                } else {
                    u8::from(c.floating)
                },
                !c.floating && c.focus_history_i_d == Some(0),
                *index,
            )
        });
        clients.into_iter().rev().collect()
    }
    fn windows(&self, presentations: &[CapturePresentation]) -> Vec<WindowGeometry> {
        self.visible_clients(presentations)
            .into_iter()
            .filter_map(|(index, client)| {
                let bounds =
                    Rect::from_xywh(client.at[0], client.at[1], client.size[0], client.size[1])
                        .ok()?;
                let hits: Vec<_> = presentations
                    .iter()
                    .filter_map(|output| {
                        let monitor = self.monitors.iter().find(|monitor| {
                            monitor.name == output.output_name
                                && monitor.matches(output.logical_rect)
                        })?;
                        (client.pinned
                            || client.floating
                            || client.workspace.matches(&monitor.active_workspace)
                            || client.workspace.matches(&monitor.special_workspace))
                        .then(|| intersection(bounds, output.logical_rect))
                        .flatten()
                    })
                    .collect();
                (!hits.is_empty()).then_some(WindowGeometry {
                    index,
                    bounds,
                    hits,
                })
            })
            .collect()
    }

    #[cfg(test)]
    fn targets(self, presentations: &[CapturePresentation]) -> Vec<RegionTarget> {
        GeometrySnapshot::Hyprland(self).targets(presentations, &HashMap::new())
    }
}
impl From<Snapshot> for GeometrySnapshot {
    fn from(snapshot: Snapshot) -> Self {
        Self::Hyprland(snapshot)
    }
}

fn union_bounds(a: Rect<GlobalLogical>, b: Rect<GlobalLogical>) -> Rect<GlobalLogical> {
    Rect {
        min: cookie_cutter_core::Point::new(a.min.x.min(b.min.x), a.min.y.min(b.min.y)),
        max: cookie_cutter_core::Point::new(a.max.x.max(b.max.x), a.max.y.max(b.max.y)),
    }
}

impl Monitor {
    fn matches(&self, rect: Rect<GlobalLogical>) -> bool {
        if self.disabled || !self.scale.is_finite() || self.scale <= 0. || self.transform > 7 {
            return false;
        }
        let (w, h) = if self.transform % 2 == 1 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        // Hyprland rounds fractional logical output extents. Never use geometry
        // from a different compositor/session just because its environment leaked.
        (self.x - rect.min.x).abs() < 1.
            && (self.y - rect.min.y).abs() < 1.
            && (w / self.scale - rect.width()).abs() <= 1.
            && (h / self.scale - rect.height()).abs() <= 1.
    }
}
fn intersection(a: Rect<GlobalLogical>, b: Rect<GlobalLogical>) -> Option<Rect<GlobalLogical>> {
    let rect = Rect {
        min: cookie_cutter_core::Point::new(a.min.x.max(b.min.x), a.min.y.max(b.min.y)),
        max: cookie_cutter_core::Point::new(a.max.x.min(b.max.x), a.max.y.min(b.max.y)),
    };
    (!rect.is_empty()).then_some(rect)
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // Fixture geometry uses exactly representable integer coordinates.
mod tests {
    use super::*;
    use cookie_cutter_core::Point;
    use cookie_cutter_editor_protocol::region_target_at;
    use serde_json::{Value, json};
    use std::os::unix::net::UnixListener;

    fn outputs() -> Vec<CapturePresentation> {
        [(-800., "left"), (0., "right")]
            .into_iter()
            .map(|(x, name)| {
                let rect = Rect::from_xywh(x, -100., 800., 600.).unwrap();
                CapturePresentation {
                    output_name: name.into(),
                    logical_rect: rect,
                    document_rect: Some(rect),
                }
            })
            .collect()
    }
    fn monitors() -> Value {
        json!([
            {"name":"left","x":-800,"y":-100,"width":1200,"height":900,"scale":1.5,"transform":0,"activeWorkspace":{"id":1},"specialWorkspace":{"id":0}},
            {"name":"right","x":0,"y":-100,"width":900,"height":1200,"scale":1.5,"transform":1,"activeWorkspace":{"id":2},"specialWorkspace":{"id":-99}}
        ])
    }
    fn client(x: f64, width: f64, workspace: i64) -> Value {
        json!({"at":[x,0],"size":[width,200],"workspace":{"id":workspace},"mapped":true,"hidden":false,"floating":false,"pinned":false,"focusHistoryID":2})
    }
    fn addressed_monitors() -> Value {
        json!([
            {"name":"left","x":-800,"y":-100,"width":1200,"height":900,"scale":1.5,"transform":0,
                "activeWorkspace":{"address":"1","id":1,"type":"normal","name":"1"},
                "specialWorkspace":{"address":"","type":"","name":""}},
            {"name":"right","x":0,"y":-100,"width":900,"height":1200,"scale":1.5,"transform":1,
                "activeWorkspace":{"address":"2","id":2,"type":"normal","name":"2"},
                "specialWorkspace":{"address":"special:shown","type":"special","name":"special:shown"}}
        ])
    }
    fn addressed_client(x: f64, width: f64, workspace: Value) -> Value {
        let mut value = client(x, width, 1);
        value["workspace"] = workspace;
        value
    }
    fn targets(clients: Vec<Value>) -> Vec<RegionTarget> {
        Snapshot {
            monitors: serde_json::from_value(monitors()).unwrap(),
            clients: serde_json::from_value(Value::Array(clients)).unwrap(),
        }
        .targets(&outputs())
    }
    #[test]
    fn sections_respect_window_stacking_monitor_clipping_and_alt_bypass() {
        let back: Client = serde_json::from_value(client(-700., 900., 1)).unwrap();
        let section = Rect::from_xywh(-680., 20., 800., 100.).unwrap();
        let front: Client = serde_json::from_value(client(-650., 80., 1)).unwrap();
        let snapshot = Snapshot {
            monitors: serde_json::from_value(monitors()).unwrap(),
            clients: vec![back, front],
        };
        let targets = GeometrySnapshot::Hyprland(snapshot).targets(
            &outputs(),
            &HashMap::from([(
                0,
                Sections {
                    bounds: vec![section],
                    ..Sections::default()
                },
            )]),
        );
        let desktops: Vec<_> = outputs().iter().map(|o| o.logical_rect).collect();
        assert_eq!(
            region_target_at(&targets, &desktops, Point::new(-620., 40.)),
            Some(Rect::from_xywh(-650., 0., 80., 200.).unwrap())
        );
        assert_eq!(
            region_target_at(&targets, &desktops, Point::new(-550., 40.)),
            Some(section)
        );
        assert_eq!(
            cookie_cutter_editor_protocol::region_target_at_with_sections(
                &targets,
                &desktops,
                Point::new(-550., 40.),
                false
            ),
            Some(Rect::from_xywh(-700., 0., 900., 200.).unwrap())
        );
        assert_eq!(
            region_target_at(&targets, &desktops, Point::new(700., 40.)),
            Some(desktops[1])
        );
    }

    #[test]
    fn desktop_snapshot_uses_captured_output_layout_and_keeps_window_order() {
        let outputs = outputs();
        let bounds = |x, width| Rect::from_xywh(x, 0., width, 100.).unwrap();
        let front = bounds(-120., 80.);
        let spanning = bounds(-180., 400.);
        let geometry = GeometrySnapshot::Desktop(DesktopSnapshot {
            outputs: outputs
                .iter()
                .map(|p| (p.output_name.clone(), p.logical_rect))
                .collect(),
            windows: vec![front, spanning],
        });
        let targets = geometry.targets(&outputs, &HashMap::new());
        assert_eq!(targets[0].bounds, front);
        assert_eq!(targets[1].bounds, spanning);
        assert_eq!(targets[2].bounds, spanning);
        assert_eq!(targets[2].hit_bounds, bounds(0., 220.));
        assert!(geometry.targets(&outputs[..1], &HashMap::new()).is_empty());
        let mut shifted = outputs;
        shifted[0].logical_rect = bounds(-800., 799.);
        assert!(geometry.targets(&shifted, &HashMap::new()).is_empty());
    }
    #[test]
    fn grouped_sections_keep_individual_and_gap_targets() {
        let (tx, rx) = mpsc::channel();
        let mut lookup = WindowLookup::from_receiver(rx).unwrap();
        let snapshot = Snapshot {
            monitors: serde_json::from_value(monitors()).unwrap(),
            clients: serde_json::from_value(json!([client(-700., 200., 1)])).unwrap(),
        };
        tx.send(LookupUpdate::Windows(snapshot.into())).unwrap();
        let first = Rect::from_xywh(-700., 0., 40., 30.).unwrap();
        let second = Rect::from_xywh(-650., 0., 40., 30.).unwrap();
        let group = Rect::from_xywh(-700., 0., 90., 30.).unwrap();
        tx.send(LookupUpdate::SiblingGroup {
            client: 0,
            members: vec![first, second],
        })
        .unwrap();
        for bounds in [first, second, group] {
            tx.send(LookupUpdate::Section { client: 0, bounds })
                .unwrap();
        }
        let targets = lookup.poll_ready(&outputs()).unwrap();
        assert_eq!(targets[0].sibling_group, Some(group));
        let roundtrip: Vec<RegionTarget> =
            serde_json::from_slice(&serde_json::to_vec(&targets).unwrap()).unwrap();
        for (x, expected) in [(-680., first), (-655., group)] {
            assert_eq!(
                region_target_at(&roundtrip, &[outputs()[0].logical_rect], Point::new(x, 15.),),
                Some(expected)
            );
        }
    }

    #[test]
    fn ready_sections_are_applied_without_waiting_for_lookup_completion() {
        let (tx, rx) = mpsc::channel();
        let snapshot = Snapshot {
            monitors: serde_json::from_value(monitors()).unwrap(),
            clients: serde_json::from_value(json!([client(-700., 200., 1)])).unwrap(),
        };
        tx.send(LookupUpdate::Windows(snapshot.into())).unwrap();
        tx.send(LookupUpdate::Section {
            client: 0,
            bounds: Rect::from_xywh(-700., 0., 50., 100.).unwrap(),
        })
        .unwrap();
        assert_eq!(
            WindowLookup::from_receiver(rx)
                .unwrap()
                .poll_ready(&outputs())
                .unwrap_or_default()
                .len(),
            2
        );
    }
    #[test]
    fn late_sections_wake_the_editor_and_preserve_earlier_targets() {
        let (sender, rx) = mpsc::channel();
        let mut lookup = WindowLookup::from_receiver(rx).unwrap();
        let tx = LookupPublisher {
            sender,
            wake: lookup.wake.notifier(),
        };
        assert!(lookup.poll_ready(&outputs()).is_none());
        tx.send(LookupUpdate::Windows(
            Snapshot {
                monitors: serde_json::from_value(monitors()).unwrap(),
                clients: serde_json::from_value(json!([client(-700., 200., 1)])).unwrap(),
            }
            .into(),
        ))
        .unwrap();
        assert_eq!(lookup.poll_ready(&outputs()).unwrap().len(), 1);
        assert!(!lookup.is_finished());
        assert!(lookup.poll_ready(&outputs()).is_none());
        let bounds = Rect::from_xywh(-700., 0., 50., 100.).unwrap();
        tx.send(LookupUpdate::Section { client: 0, bounds })
            .unwrap();
        let mut descriptors = [PollFd::new(lookup.wake_source(), PollFlags::IN)];
        assert_eq!(
            poll(&mut descriptors, Some(&Timespec::default())).unwrap(),
            1
        );
        let targets = lookup.poll_ready(&outputs()).unwrap();
        assert_eq!(targets.len(), 2);
        assert!(targets[0].section);
        assert_eq!(targets[0].bounds, bounds);
        tx.send(LookupUpdate::Section { client: 0, bounds })
            .unwrap();
        tx.send(LookupUpdate::Finished).unwrap();
        assert!(lookup.poll_ready(&outputs()).is_none());
        assert!(lookup.is_finished());
        drop(lookup);
        assert!(
            tx.send(LookupUpdate::Section { client: 0, bounds })
                .is_err()
        );
    }
    #[test]
    fn filters_hidden_workspaces_and_matches_fractional_rotated_outputs() {
        let mut hidden = client(-750., 700., 1);
        hidden["hidden"] = json!(true);
        let mut unmapped = client(-750., 700., 1);
        unmapped["mapped"] = json!(false);
        let mut transparent = client(-750., 700., 1);
        transparent["visible"] = json!(false);
        let targets = targets(vec![
            client(-700., 200., 1),
            client(50., 200., 2),
            client(-700., 200., 3),
            hidden,
            unmapped,
            transparent,
        ]);
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().any(|t| t.bounds.min.x == -700.));
        let mut wrong: Vec<Monitor> = serde_json::from_value(monitors()).unwrap();
        wrong[0].x = 0.;
        assert!(!wrong[0].matches(outputs()[0].logical_rect));
    }
    #[test]
    fn addressed_workspaces_preserve_visibility_and_special_workspace_stacking() {
        let snapshot = Snapshot {
            monitors: serde_json::from_value(addressed_monitors()).unwrap(),
            clients: serde_json::from_value(json!([
                addressed_client(
                    -700.,
                    200.,
                    json!({"address":"1","id":1,"type":"normal","name":"1"})
                ),
                addressed_client(
                    100.,
                    100.,
                    json!({"address":"special:shown","type":"special","name":"special:shown"})
                ),
                addressed_client(
                    50.,
                    300.,
                    json!({"address":"2","id":2,"type":"normal","name":"2"})
                ),
                addressed_client(
                    -700.,
                    200.,
                    json!({"address":"special:hidden","type":"special","name":"special:hidden"})
                ),
                addressed_client(-700., 200., json!({"address":"","type":"","name":""}))
            ]))
            .unwrap(),
        };
        let targets = snapshot.targets(&outputs());
        assert_eq!(targets.len(), 3);
        let desktops: Vec<_> = outputs().iter().map(|output| output.logical_rect).collect();
        assert_eq!(
            region_target_at(&targets, &desktops, Point::new(-650., 100.)),
            Some(Rect::from_xywh(-700., 0., 200., 200.).unwrap())
        );
        assert_eq!(
            region_target_at(&targets, &desktops, Point::new(150., 100.)),
            Some(Rect::from_xywh(100., 0., 100., 200.).unwrap())
        );
    }
    #[test]
    fn floating_stack_beats_focus_history_and_tiled_and_special_and_pinned_sort_above() {
        let mut lower = client(-700., 400., 1);
        lower["floating"] = json!(true);
        lower["focusHistoryID"] = json!(0);
        let mut upper = client(-650., 300., 1);
        upper["floating"] = json!(true);
        upper["focusHistoryID"] = json!(10);
        let targets = targets(vec![lower, upper, client(-750., 600., 1)]);
        assert_eq!(
            region_target_at(
                &targets,
                &[outputs()[0].logical_rect],
                Point::new(-600., 100.)
            )
            .unwrap()
            .min
            .x,
            -650.
        );
        let mut pinned = client(100., 100., 3);
        pinned["pinned"] = json!(true);
        pinned["floating"] = json!(true);
        let targets = self::targets(vec![pinned, client(50., 300., -99), client(0., 500., 2)]);
        assert_eq!(targets[0].bounds.min.x, 100.);
        assert_eq!(targets[1].bounds.min.x, 50.);
    }
    #[test]
    fn cross_monitor_window_has_shared_crop_bounds_and_clipped_hit_areas() {
        let mut c = client(-100., 400., 1);
        c["floating"] = json!(true);
        let targets = targets(vec![c]);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].bounds, targets[1].bounds);
        assert_eq!(targets[0].hit_bounds.width(), 100.);
        assert_eq!(targets[1].hit_bounds.width(), 300.);
    }
    #[test]
    fn fullscreen_hides_normal_windows_but_keeps_allowed_floating_windows_above() {
        let mut full = client(-700., 500., 1);
        full["fullscreen"] = json!(2);
        let mut allowed = client(-600., 100., 1);
        allowed["floating"] = json!(true);
        allowed["allowedOverFullscreen"] = json!(true);
        let targets = targets(vec![allowed, full, client(-750., 600., 1)]);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].bounds.min.x, -600.);
        assert_eq!(targets[1].bounds.min.x, -700.);
    }

    #[test]
    fn malformed_geometry_is_skipped_and_desktop_is_the_fallback() {
        let mut invalid = client(0., -5., 2);
        invalid["size"] = json!([-5, 200]);
        let targets = targets(vec![invalid]);
        assert!(targets.is_empty());
        let desktop = outputs()[0].logical_rect;
        assert_eq!(
            region_target_at(&targets, &[desktop], Point::new(-700., 0.)),
            Some(desktop)
        );
        assert_eq!(
            region_target_at(&targets, &[desktop], Point::new(900., 0.)),
            None
        );
    }
    fn listener() -> (PathBuf, UnixListener) {
        let path = env::temp_dir().join(format!(
            "cookie-cutter-window-test-{}.sock",
            uuid::Uuid::new_v4()
        ));
        let listener = UnixListener::bind(&path).unwrap();
        (path, listener)
    }
    #[test]
    fn disabled_section_discovery_finishes_without_receiving_pixels() {
        assert!(WindowLookup::start_at(PathBuf::from("/nonexistent"), false, false).is_none());
        let (path, listener) = listener();
        let server = thread::spawn(move || {
            for (command, reply) in [
                ("j/monitors", monitors()),
                ("j/clients", json!([client(-700., 200., 1)])),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = vec![0; command.len()];
                stream.read_exact(&mut bytes).unwrap();
                assert_eq!(bytes, command.as_bytes());
                stream
                    .write_all(&serde_json::to_vec(&reply).unwrap())
                    .unwrap();
            }
        });
        let lookup = WindowLookup::start_at(path.clone(), true, false).unwrap();
        assert!(
            lookup.pixels.is_none(),
            "disabled discovery must not retain capture pixels"
        );
        let receiver = lookup.receiver.lock().unwrap();
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
            LookupUpdate::Windows(_)
        ));
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
            LookupUpdate::Finished
        ));
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn window_and_section_selection_switches_are_independent() {
        for windows in [false, true] {
            for sections in [false, true] {
                let (tx, rx) = mpsc::channel();
                let mut lookup = WindowLookup::from_receiver(rx).unwrap();
                lookup.windows_enabled = windows;
                lookup.sections_enabled = sections;
                tx.send(LookupUpdate::Windows(
                    Snapshot {
                        monitors: serde_json::from_value(monitors()).unwrap(),
                        clients: serde_json::from_value(json!([client(-700., 200., 1)])).unwrap(),
                    }
                    .into(),
                ))
                .unwrap();
                tx.send(LookupUpdate::Section {
                    client: 0,
                    bounds: Rect::from_xywh(-700., 0., 40., 30.).unwrap(),
                })
                .unwrap();
                let targets = lookup.poll_ready(&outputs()).unwrap();
                assert_eq!(targets.iter().any(|target| target.section), sections);
                assert_eq!(targets.iter().any(|target| !target.section), windows);
            }
        }
    }

    #[test]
    fn addressed_socket_query_publishes_windows_before_pixels_then_visual_sections() {
        let (path, listener) = listener();
        let server = thread::spawn(move || {
            for (command, reply) in [
                ("j/monitors", addressed_monitors()),
                (
                    "j/clients",
                    json!([addressed_client(
                        -700.,
                        200.,
                        json!({
                            "address":"1","id":1,"type":"normal","name":"1"
                        })
                    )]),
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut bytes = vec![0; command.len()];
                stream.read_exact(&mut bytes).unwrap();
                assert_eq!(bytes, command.as_bytes());
                let response = serde_json::to_vec(&reply).unwrap();
                for part in response.chunks(7) {
                    stream.write_all(part).unwrap();
                }
            }
        });
        let mut lookup = WindowLookup::start_at(path.clone(), true, true).unwrap();
        let LookupUpdate::Windows(snapshot) = lookup
            .receiver
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
        else {
            panic!("window fallback must be published first")
        };
        assert_eq!(snapshot.targets(&outputs(), &HashMap::new()).len(), 1);
        assert!(lookup.receiver.lock().unwrap().try_recv().is_err());
        let presentation = outputs().remove(0);
        let output = cookie_cutter_core::OutputSnapshot::new(
            "left",
            presentation.logical_rect,
            1200,
            900,
            cookie_cutter_core::OutputTransform::Normal,
            180,
            cookie_cutter_core::ColorDescription::Srgb,
        )
        .unwrap();
        let mut image = cookie_cutter_render::Image::transparent(1200, 900).unwrap();
        for y in 0..900 {
            for x in 0..1200 {
                let value = if x < 300 { 40 } else { 80 };
                image.set_pixel(x, y, [value, value, value, 255]);
            }
        }
        let capture = Arc::new(PreparedCapture {
            backend: cookie_cutter_wayland::CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            presentation_skew: Duration::ZERO,
            outputs: vec![cookie_cutter_render::CapturedOutput::new(output, image).unwrap()],
            presentations: vec![presentation],
            region_targets: Vec::new(),
            region_lookup: None,
            imported_image: None,
            memory_reservation: None,
        });
        lookup.provide_pixels(
            Arc::clone(&capture),
            ImageMemoryBudget::new(2 * 1024 * 1024),
        );
        let mut sections = Vec::new();
        loop {
            match lookup
                .receiver
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
            {
                LookupUpdate::Section { client, bounds } => {
                    assert_eq!(client, 0);
                    sections.push(bounds);
                }
                LookupUpdate::Finished => break,
                LookupUpdate::Windows(_) => panic!("duplicate window snapshot"),
                LookupUpdate::SiblingGroup { .. } => {}
            }
        }
        assert_eq!(
            sections,
            vec![
                Rect::from_xywh(-700., 0., 100., 200.).unwrap(),
                Rect::from_xywh(-600., 0., 100., 200.).unwrap(),
            ]
        );
        // The worker releases its capture reference when analysis completes.
        assert_eq!(Arc::strong_count(&capture), 1);
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn stalled_query_times_out_and_unready_lookup_does_not_wait() {
        let (path, listener) = listener();
        let worker_path = path.clone();
        let query = thread::spawn(move || {
            request(
                &worker_path,
                b"j/clients",
                Instant::now() + Duration::from_millis(20),
            )
        });
        let (_stream, _) = listener.accept().unwrap();
        assert!(query.join().unwrap().is_none());
        let (_tx, rx) = mpsc::channel();
        assert!(
            WindowLookup::from_receiver(rx)
                .unwrap()
                .poll_ready(&outputs())
                .unwrap_or_default()
                .is_empty()
        );
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn oversized_response_is_rejected() {
        let (path, listener) = listener();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut command = [0; 9];
            stream.read_exact(&mut command).unwrap();
            let _ = stream.write_all(&vec![b' '; MAX_REPLY + 1]);
        });
        assert!(request(&path, b"j/clients", Instant::now() + Duration::from_secs(2)).is_none());
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
