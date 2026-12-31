//! Read-only geometry from Niri, `MangoWC`, and Wayfire.

use super::{
    DesktopSnapshot, MAX_REPLY, MAX_WINDOWS, connect_socket, read_exact_reply, wait_fd,
    write_request,
};
use cookie_cutter_core::{GlobalLogical, Rect};
use rustix::event::PollFlags;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    env,
    io::{self, Read},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Instant,
};

type Bounds = Rect<GlobalLogical>;
type Output = (String, Bounds);

#[derive(Deserialize)]
struct Geometry {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Geometry {
    fn bounds(&self) -> Option<Bounds> {
        let bounds = Rect::from_xywh(self.x, self.y, self.width, self.height).ok()?;
        (!bounds.is_empty()).then_some(bounds)
    }
}

fn socket_path(variable: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os(variable)?);
    path.is_absolute().then_some(path)
}

fn line_request<T: DeserializeOwned>(path: &Path, request: &[u8], deadline: Instant) -> Option<T> {
    let mut stream = connect_socket(path)?;
    write_request(&mut stream, request, deadline)?;
    let mut reply = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        wait_fd(&stream, PollFlags::IN, deadline)?;
        let chunk = match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => &chunk[..n],
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return None,
        };
        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let length = newline.unwrap_or(chunk.len());
        if reply.len() + length > MAX_REPLY {
            return None;
        }
        reply.extend_from_slice(&chunk[..length]);
        if newline.is_some() {
            return serde_json::from_slice(&reply).ok();
        }
    }
}

fn wayfire_request<T: DeserializeOwned>(
    stream: &mut UnixStream,
    request: &[u8],
    deadline: Instant,
) -> Option<T> {
    // Wayfire exchanges native-endian u32 lengths followed by JSON on a Unix socket.
    let length = u32::try_from(request.len()).ok()?.to_ne_bytes();
    write_request(stream, &length, deadline)?;
    write_request(stream, request, deadline)?;
    let mut length = [0; 4];
    read_exact_reply(stream, &mut length, deadline)?;
    let length = usize::try_from(u32::from_ne_bytes(length)).ok()?;
    if length > MAX_REPLY {
        return None;
    }
    let mut reply = vec![0; length];
    read_exact_reply(stream, &mut reply, deadline)?;
    serde_json::from_slice(&reply).ok()
}

#[derive(Deserialize)]
enum NiriReply {
    Outputs(BTreeMap<String, NiriOutput>),
    Workspaces(Vec<NiriWorkspace>),
    Windows(Vec<NiriWindow>),
    OverviewState { is_open: bool },
}

#[derive(Deserialize)]
struct NiriOutput {
    logical: Option<Geometry>,
}

#[derive(Deserialize)]
struct NiriWorkspace {
    id: u64,
    output: Option<String>,
    is_active: bool,
    active_window_id: Option<u64>,
}

#[derive(Deserialize)]
struct NiriWindow {
    id: u64,
    workspace_id: Option<u64>,
    is_floating: bool,
    layout: Option<NiriLayout>,
}

#[derive(Deserialize)]
struct NiriLayout {
    tile_size: (f64, f64),
    tile_pos_in_workspace_view: Option<(f64, f64)>,
}

fn niri_request(path: &Path, request: &[u8], deadline: Instant) -> Option<NiriReply> {
    line_request::<Result<NiriReply, String>>(path, request, deadline)?.ok()
}

pub(super) fn niri(deadline: Instant) -> Option<DesktopSnapshot> {
    let path = socket_path("NIRI_SOCKET")?;
    if matches!(
        niri_request(&path, b"\"OverviewState\"\n", deadline),
        Some(NiriReply::OverviewState { is_open: true })
    ) {
        return None;
    }
    let NiriReply::Outputs(outputs) = niri_request(&path, b"\"Outputs\"\n", deadline)? else {
        return None;
    };
    let NiriReply::Workspaces(workspaces) = niri_request(&path, b"\"Workspaces\"\n", deadline)?
    else {
        return None;
    };
    let NiriReply::Windows(windows) = niri_request(&path, b"\"Windows\"\n", deadline)? else {
        return None;
    };
    niri_snapshot(outputs, &workspaces, &windows, deadline)
}

fn niri_snapshot(
    outputs: BTreeMap<String, NiriOutput>,
    workspaces: &[NiriWorkspace],
    windows: &[NiriWindow],
    deadline: Instant,
) -> Option<DesktopSnapshot> {
    if windows.len() > MAX_WINDOWS || workspaces.len() > MAX_WINDOWS {
        return None;
    }
    let outputs: Vec<Output> = outputs
        .into_iter()
        .filter_map(|(name, output)| Some((name, output.logical?.bounds()?)))
        .collect();
    let mut candidates = Vec::new();
    for (name, output) in &outputs {
        if Instant::now() >= deadline {
            return None;
        }
        let Some(workspace) = workspaces
            .iter()
            .find(|workspace| workspace.is_active && workspace.output.as_ref() == Some(name))
        else {
            continue;
        };
        let windows = windows
            .iter()
            .filter(|window| window.workspace_id == Some(workspace.id));
        // A focused fullscreen tile can hide the floating layer. Older Niri IPC
        // omits its origin, but its tile still fills the entire output.
        let may_hide_floating = windows.clone().any(|window| {
            !window.is_floating
                && Some(window.id) == workspace.active_window_id
                && window.layout.as_ref().is_some_and(|layout| {
                    layout.tile_size.0 >= output.width() - 1.
                        && layout.tile_size.1 >= output.height() - 1.
                })
        });
        candidates.extend(windows.filter_map(|window| {
            if window.is_floating && may_hide_floating {
                return None;
            }
            let layout = window.layout.as_ref()?;
            // A column index alone cannot locate a tile in Niri's scrolling viewport.
            let (x, y) = layout.tile_pos_in_workspace_view?;
            let (width, height) = layout.tile_size;
            let bounds = Geometry {
                x: output.min.x + x,
                y: output.min.y + y,
                width,
                height,
            }
            .bounds()?;
            output_scoped_candidate(&outputs, name, *output, bounds)
        }));
    }
    snapshot(outputs, candidates, deadline)
}

#[derive(Deserialize)]
struct MangoMonitors {
    monitors: Vec<MangoMonitor>,
}

#[derive(Deserialize)]
struct MangoMonitor {
    name: String,
    hide_clients: u32,
    #[serde(flatten)]
    geometry: Geometry,
}

#[derive(Deserialize)]
struct MangoClients {
    clients: Vec<MangoClient>,
}

#[derive(Deserialize)]
struct MangoClient {
    monitor: String,
    is_visible: bool,
    is_minimized: bool,
    is_swallowedby: bool,
    #[serde(flatten)]
    geometry: Geometry,
}

pub(super) fn mango(deadline: Instant) -> Option<DesktopSnapshot> {
    let path = socket_path("MANGO_INSTANCE_SIGNATURE")?;
    let monitors = line_request(&path, b"get all-monitors\n", deadline)?;
    let clients = line_request(&path, b"get all-clients\n", deadline)?;
    mango_snapshot(monitors, &clients, deadline)
}

fn mango_snapshot(
    monitors: MangoMonitors,
    clients: &MangoClients,
    deadline: Instant,
) -> Option<DesktopSnapshot> {
    if clients.clients.len() > MAX_WINDOWS {
        return None;
    }
    let monitors: Vec<_> = monitors
        .monitors
        .into_iter()
        .filter_map(|monitor| Some((monitor.geometry.bounds()?, monitor)))
        .collect();
    let candidates = clients
        .clients
        .iter()
        .filter(|client| client.is_visible && !client.is_minimized && !client.is_swallowedby)
        .filter_map(|client| {
            let (output, monitor) = monitors
                .iter()
                .find(|(_, monitor)| monitor.name == client.monitor)?;
            let bounds = client.geometry.bounds()?;
            (monitor.hide_clients == 0 && bounds.intersects(*output)).then_some(Candidate {
                bounds,
                selectable: true,
            })
        })
        .collect();
    let outputs = monitors
        .into_iter()
        .map(|(bounds, monitor)| (monitor.name, bounds))
        .collect();
    snapshot(outputs, candidates, deadline)
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct WayfireOutput {
    id: i64,
    name: String,
    wset_index: i64,
    geometry: Geometry,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct WayfireView {
    output_id: i64,
    output_name: String,
    wset_index: i64,
    mapped: bool,
    minimized: bool,
    role: String,
    layer: String,
    geometry: Geometry,
}

pub(super) fn wayfire(deadline: Instant) -> Option<DesktopSnapshot> {
    let path = socket_path("WAYFIRE_SOCKET")?;
    let mut stream = connect_socket(&path)?;
    let outputs = wayfire_request(
        &mut stream,
        br#"{"method":"window-rules/list-outputs","data":{}}"#,
        deadline,
    )?;
    let views: Vec<WayfireView> = wayfire_request(
        &mut stream,
        br#"{"method":"window-rules/list-views","data":{}}"#,
        deadline,
    )?;
    wayfire_snapshot(outputs, &views, deadline)
}

fn wayfire_snapshot(
    outputs: Vec<WayfireOutput>,
    views: &[WayfireView],
    deadline: Instant,
) -> Option<DesktopSnapshot> {
    if views.len() > MAX_WINDOWS {
        return None;
    }
    let outputs: Vec<_> = outputs
        .into_iter()
        .filter_map(|output| Some((output.geometry.bounds()?, output)))
        .collect();
    let layout: Vec<Output> = outputs
        .iter()
        .map(|(bounds, output)| (output.name.clone(), *bounds))
        .collect();
    let candidates = views
        .iter()
        .filter(|view| view.mapped && !view.minimized && view.role == "toplevel")
        .filter_map(|view| {
            let (bounds, output) = outputs.iter().find(|(_, output)| {
                output.id == view.output_id
                    && output.name == view.output_name
                    && output.wset_index == view.wset_index
            })?;
            // Wayfire keeps other workspaces outside the current output-local viewport.
            let window = view
                .geometry
                .bounds()?
                .translated(bounds.min.x, bounds.min.y)
                .ok()?;
            let mut candidate = output_scoped_candidate(&layout, &output.name, *bounds, window)?;
            candidate.selectable &= view.layer == "workspace";
            Some(candidate)
        })
        .collect();
    snapshot(layout, candidates, deadline)
}

struct Candidate {
    bounds: Bounds,
    selectable: bool,
}

fn output_scoped_candidate(
    outputs: &[Output],
    name: &str,
    output: Bounds,
    bounds: Bounds,
) -> Option<Candidate> {
    let visible = bounds.intersection(output)?;
    if outputs
        .iter()
        .any(|(other, output)| other != name && bounds.intersects(*output))
    {
        // These workspaces are clipped by the compositor. Do not make an offscreen
        // portion of the window selectable on another output or crop to a fake size.
        return Some(Candidate {
            bounds: visible,
            selectable: false,
        });
    }
    Some(Candidate {
        bounds,
        selectable: true,
    })
}

fn snapshot(
    outputs: Vec<Output>,
    candidates: Vec<Candidate>,
    deadline: Instant,
) -> Option<DesktopSnapshot> {
    if outputs.is_empty() || Instant::now() >= deadline {
        return None;
    }
    // The IPC window lists do not guarantee z-order. Focus order differs from
    // stacking order, so omit both sides of an overlap that cannot be resolved.
    let mut ambiguous = vec![false; candidates.len()];
    for (index, window) in candidates.iter().enumerate() {
        if Instant::now() >= deadline {
            return None;
        }
        for (other_index, other) in candidates.iter().enumerate().skip(index + 1) {
            if window.bounds.intersects(other.bounds) {
                ambiguous[index] = true;
                ambiguous[other_index] = true;
            }
        }
    }
    let windows = candidates
        .into_iter()
        .zip(ambiguous)
        .filter_map(|(window, ambiguous)| {
            (window.selectable && !ambiguous).then_some(window.bounds)
        })
        .collect();
    Some(DesktopSnapshot { outputs, windows })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> Bounds {
        Rect::from_xywh(x, y, width, height).unwrap()
    }

    #[test]
    fn niri_uses_only_explicit_viewport_positions_on_active_workspaces() {
        let outputs = serde_json::from_str(
            r#"{"DP-1":{"logical":{"x":-900,"y":20,"width":900,"height":600}},
                "DP-2":{"logical":{"x":0,"y":20,"width":900,"height":600}},
                "disabled":{"logical":null}}"#,
        )
        .unwrap();
        let workspaces = serde_json::from_str::<Vec<_>>(
            r#"[{"id":1,"output":"DP-1","is_active":true,"active_window_id":1},
                {"id":2,"output":"DP-1","is_active":false},
                {"id":3,"output":"DP-2","is_active":true,"active_window_id":6}]"#,
        )
        .unwrap();
        let windows = serde_json::from_str::<Vec<_>>(
            r#"[{"id":1,"workspace_id":1,"is_floating":true,
                  "layout":{"tile_size":[300.5,200],"tile_pos_in_workspace_view":[52.5,70]}},
                {"id":2,"workspace_id":1,"is_floating":false,
                  "layout":{"tile_size":[300,200],"pos_in_scrolling_layout":[2,1]}},
                {"id":3,"workspace_id":2,"is_floating":true,
                  "layout":{"tile_size":[300,200],"tile_pos_in_workspace_view":[480,400]}},
                {"id":4,"workspace_id":1,"is_floating":false,
                  "layout":{"tile_size":[300,200],"tile_pos_in_workspace_view":[401,40]}},
                {"id":5,"workspace_id":1,"is_floating":true,
                  "layout":{"tile_size":[300,200],"tile_pos_in_workspace_view":[850,30]}},
                {"id":6,"workspace_id":3,"is_floating":false,
                  "layout":{"tile_size":[900,600]}},
                {"id":7,"workspace_id":3,"is_floating":true,
                  "layout":{"tile_size":[300,200],"tile_pos_in_workspace_view":[100,80]}}]"#,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let snapshot = niri_snapshot(outputs, &workspaces, &windows, deadline).unwrap();
        assert_eq!(snapshot.outputs.len(), 2);
        assert_eq!(
            snapshot.windows,
            [
                bounds(-847.5, 90., 300.5, 200.),
                bounds(-499., 60., 300., 200.)
            ]
        );
    }

    #[test]
    fn mango_skips_hidden_and_ambiguous_clients_and_uses_global_geometry() {
        let monitors = serde_json::from_str(
            r#"{"monitors":[
                {"name":"DP-1","x":-800,"y":10,"width":800,"height":600,"hide_clients":0},
                {"name":"DP-2","x":0,"y":10,"width":800,"height":600,"hide_clients":1}
            ]}"#,
        )
        .unwrap();
        let clients = serde_json::from_str(
            r#"{"clients":[
                {"monitor":"DP-1","is_visible":true,"is_minimized":false,"is_swallowedby":false,
                  "x":-790,"y":20,"width":130,"height":100},
                {"monitor":"DP-1","is_visible":true,"is_minimized":false,"is_swallowedby":false,
                  "x":-720,"y":20,"width":150,"height":100},
                {"monitor":"DP-1","is_visible":true,"is_minimized":false,"is_swallowedby":false,
                  "x":-270,"y":390,"width":120,"height":100},
                {"monitor":"DP-1","is_visible":false,"is_minimized":false,"is_swallowedby":false,
                  "x":-290,"y":400,"width":110,"height":100},
                {"monitor":"DP-1","is_visible":true,"is_minimized":true,"is_swallowedby":false,
                  "x":-290,"y":400,"width":110,"height":100},
                {"monitor":"DP-1","is_visible":true,"is_minimized":false,"is_swallowedby":true,
                  "x":-290,"y":400,"width":110,"height":100},
                {"monitor":"DP-2","is_visible":true,"is_minimized":false,"is_swallowedby":false,
                  "x":110,"y":120,"width":150,"height":160}
            ]}"#,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let snapshot = mango_snapshot(monitors, &clients, deadline).unwrap();
        assert_eq!(snapshot.outputs.len(), 2);
        assert_eq!(snapshot.windows, [bounds(-270., 390., 120., 100.)]);
    }

    #[test]
    fn wayfire_translates_output_local_windows_and_filters_workspace_sets() {
        let outputs = serde_json::from_str(
            r#"[{"id":4,"name":"DP-1","wset-index":3,
                 "geometry":{"x":-800,"y":-20,"width":800,"height":600}}]"#,
        )
        .unwrap();
        let views = serde_json::from_str::<Vec<_>>(
            r#"[{"output-id":4,"output-name":"DP-1","wset-index":3,
                  "role":"toplevel","layer":"workspace","mapped":true,"minimized":false,
                  "geometry":{"x":20,"y":30,"width":300,"height":200}},
                {"output-id":4,"output-name":"DP-1","wset-index":4,
                  "role":"toplevel","layer":"workspace","mapped":true,"minimized":false,
                  "geometry":{"x":20,"y":30,"width":300,"height":200}},
                {"output-id":4,"output-name":"DP-1","wset-index":3,
                  "role":"toplevel","layer":"workspace","mapped":true,"minimized":false,
                  "geometry":{"x":820,"y":30,"width":300,"height":200}},
                {"output-id":4,"output-name":"DP-1","wset-index":3,
                  "role":"toplevel","layer":"workspace","mapped":true,"minimized":true,
                  "geometry":{"x":20,"y":30,"width":300,"height":200}},
                {"output-id":4,"output-name":"DP-1","wset-index":3,
                  "role":"desktop-environment","layer":"background","mapped":true,
                  "minimized":false,"geometry":{"x":0,"y":0,"width":800,"height":600}}]"#,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let snapshot = wayfire_snapshot(outputs, &views, deadline).unwrap();
        assert_eq!(snapshot.windows, [bounds(-780., 10., 300., 200.)]);
    }

    #[test]
    fn expired_snapshot_does_not_publish_unverified_stacking() {
        let bounds = bounds(0., 0., 800., 600.);
        let outputs = vec![("DP-1".into(), bounds)];
        let candidate = Candidate {
            bounds,
            selectable: true,
        };
        assert!(snapshot(outputs, vec![candidate], Instant::now()).is_none());
    }
}
