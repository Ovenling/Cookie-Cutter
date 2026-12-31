//! A read-only i3 IPC tree request against the current Sway session.

use super::{
    DesktopSnapshot, MAX_REPLY, MAX_WINDOWS, connect_socket, read_exact_reply, write_request,
};
use cookie_cutter_core::{GlobalLogical, Rect};
use serde::Deserialize;
use std::{
    env,
    path::{Path, PathBuf},
    time::Instant,
};

const MAGIC: &[u8; 6] = b"i3-ipc";
const GET_TREE: u32 = 4;

pub(super) fn socket_path() -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os("SWAYSOCK")?);
    path.is_absolute().then_some(path)
}

pub(super) fn snapshot(path: &Path, deadline: Instant) -> Option<DesktopSnapshot> {
    let mut stream = connect_socket(path)?;
    let mut header = [0; 14];
    header[..6].copy_from_slice(MAGIC);
    header[10..].copy_from_slice(&GET_TREE.to_ne_bytes());
    write_request(&mut stream, &header, deadline)?;
    read_exact_reply(&mut stream, &mut header, deadline)?;
    if &header[..6] != MAGIC || u32::from_ne_bytes(header[10..].try_into().ok()?) != GET_TREE {
        return None;
    }
    let length = u32::from_ne_bytes(header[6..10].try_into().ok()?) as usize;
    if length > MAX_REPLY {
        return None;
    }
    let mut reply = vec![0; length];
    read_exact_reply(&mut stream, &mut reply, deadline)?;
    parse_tree(&reply)
}

#[derive(Deserialize)]
struct Node {
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    rect: Bounds,
    // Only actual views have this field. Sway handles hidden workspaces,
    // inactive tabs, fullscreen and scratchpad visibility for us.
    visible: Option<bool>,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    floating_nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Bounds {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Bounds {
    fn rect(&self) -> Option<Rect<GlobalLogical>> {
        let rect = Rect::from_xywh(
            f64::from(self.x),
            f64::from(self.y),
            f64::from(self.width),
            f64::from(self.height),
        )
        .ok()?;
        (!rect.is_empty()).then_some(rect)
    }
}

fn parse_tree(reply: &[u8]) -> Option<DesktopSnapshot> {
    let root: Node = serde_json::from_slice(reply).ok()?;
    if root.kind != "root" {
        return None;
    }
    let mut outputs = Vec::new();
    let mut tiled = Vec::new();
    let mut floating = Vec::new();
    for node in &root.nodes {
        if node.kind != "output" || node.name.as_deref() == Some("__i3") {
            continue;
        }
        outputs.push((node.name.clone()?, node.rect.rect()?));
        collect_windows(node, false, &mut tiled, &mut floating);
    }
    floating.extend(tiled);
    (!outputs.is_empty() && floating.len() <= MAX_WINDOWS).then_some(DesktopSnapshot {
        outputs,
        windows: floating,
    })
}

fn collect_windows(
    node: &Node,
    is_floating: bool,
    tiled: &mut Vec<Rect<GlobalLogical>>,
    floating: &mut Vec<Rect<GlobalLogical>>,
) {
    if node.visible == Some(true)
        && let Some(bounds) = node.rect.rect()
    {
        if is_floating {
            floating.push(bounds);
        } else {
            tiled.push(bounds);
        }
    }
    // Sway raises a floating container by moving it to the end of the list.
    for child in node.floating_nodes.iter().rev() {
        collect_windows(child, true, tiled, floating);
    }
    for child in &node.nodes {
        collect_windows(child, is_floating, tiled, floating);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tracks_visible_views_and_floating_order_on_negative_outputs() {
        let output_bounds = json!({"x": -800, "y": 0, "width": 800, "height": 600});
        let view = |x, visible| json!({"type": "con", "rect": {"x": x,"y": 20,"width": 300,"height": 200}, "visible": visible});
        let tree = json!({"type": "root", "rect": output_bounds, "nodes": [{
            "type": "output", "name": "DP-1", "rect": output_bounds, "nodes": [{
                "type": "workspace", "rect": output_bounds, "nodes": [view(-770, true), view(-750, false)],
                "floating_nodes": [view(-700, true), view(-650, true)]
            }]
        }]});
        let snapshot = parse_tree(&serde_json::to_vec(&tree).unwrap()).unwrap();
        assert_eq!(
            snapshot.outputs,
            vec![(
                "DP-1".into(),
                Rect::from_xywh(-800., 0., 800., 600.).unwrap()
            )]
        );
        assert_eq!(
            snapshot.windows,
            [-650., -700., -770.].map(|x| Rect::from_xywh(x, 20., 300., 200.).unwrap())
        );
    }
}
