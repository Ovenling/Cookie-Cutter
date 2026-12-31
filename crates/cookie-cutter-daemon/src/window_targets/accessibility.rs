//! Optional AT-SPI metadata only: never request names, text, values, or focus changes.
use super::{Client, LookupPublisher, LookupUpdate, Snapshot, intersection};
use cookie_cutter_core::{GlobalLogical, Rect};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    collections::{HashSet, VecDeque},
    pin::Pin,
    task::Poll,
    time::{Duration, Instant},
};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, Type},
};

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const NULL: &str = "/org/a11y/atspi/null";
const MAX_APPS: usize = 32;
const MAX_FRAMES: usize = 32;
const MAX_ACTIVE_APPS: usize = 4;
const MAX_NODES: usize = 1024;
// Deep web layouts can nest meaningful content below many toolkit/HTML wrappers.
const MAX_DEPTH: usize = 64;
const MAX_IN_FLIGHT: usize = 8;
const CALL_TIMEOUT: Duration = Duration::from_millis(5);
type Object = (String, OwnedObjectPath);
type Extents = (i32, i32, i32, i32);

async fn bounded<T>(future: impl Future<Output = T>, deadline: Instant) -> Option<T> {
    futures_lite::future::race(async { Some(future.await) }, async {
        async_io::Timer::at(deadline).await;
        None
    })
    .await
}

async fn next_ready<F: Future>(pending: &mut Vec<Pin<Box<F>>>) -> F::Output {
    let (index, output) = std::future::poll_fn(|cx| {
        for (index, future) in pending.iter_mut().enumerate() {
            if let Poll::Ready(output) = future.as_mut().poll(cx) {
                return Poll::Ready((index, output));
            }
        }
        Poll::Pending
    })
    .await;
    drop(pending.swap_remove(index));
    output
}
async fn collect_concurrently<F: Future>(jobs: impl IntoIterator<Item = F>, limit: usize) {
    let mut jobs = jobs.into_iter();
    let mut pending = Vec::new();
    loop {
        while pending.len() < limit {
            let Some(job) = jobs.next() else { break };
            pending.push(Box::pin(job));
        }
        if pending.is_empty() {
            break;
        }
        next_ready(&mut pending).await;
    }
}

async fn call<R: DeserializeOwned + Type>(
    bus: &Connection,
    object: &Object,
    interface: &str,
    method: &str,
    body: &(impl Serialize + Type),
) -> Option<R> {
    bounded(
        async {
            bus.call_method(
                Some(object.0.as_str()),
                object.1.as_str(),
                Some(interface),
                method,
                body,
            )
            .await
            .ok()?
            .body()
            .deserialize()
            .ok()
        },
        Instant::now() + CALL_TIMEOUT,
    )
    .await
    .flatten()
}

fn object(bus: &str, path: &str) -> Option<Object> {
    Some((bus.into(), OwnedObjectPath::try_from(path).ok()?))
}
async fn children(bus: &Connection, node: &Object) -> Vec<Object> {
    call::<Vec<Object>>(bus, node, ACCESSIBLE, "GetChildren", &())
        .await
        .unwrap_or_default()
}
async fn role(bus: &Connection, node: &Object) -> Option<String> {
    call(bus, node, ACCESSIBLE, "GetRoleName", &()).await
}
async fn extents(bus: &Connection, node: &Object) -> Option<Extents> {
    call(bus, node, COMPONENT, "GetExtents", &1_u32).await
}
fn visible(states: &[u32]) -> bool {
    // AT-SPI states: DEFUNCT=6, ICONIFIED=15, SHOWING=25, VISIBLE=30.
    available(states) && states[0] & (1 << 25) != 0
}
fn available(states: &[u32]) -> bool {
    states
        .first()
        .is_some_and(|s| s & (1 << 30) != 0 && s & ((1 << 6) | (1 << 15)) == 0)
}
async fn showing(bus: &Connection, node: &Object) -> bool {
    call::<Vec<u32>>(bus, node, ACCESSIBLE, "GetState", &())
        .await
        .is_some_and(|s| visible(&s))
}

/// The entire operation (including connection setup) shares the compositor lookup deadline.
/// Publish each discovered section immediately, preserving partial results on timeout.
pub(super) async fn enrich(snapshot: &Snapshot, tx: &LookupPublisher, deadline: Instant) {
    if !snapshot
        .clients
        .iter()
        .any(|c| c.pid != 0 && c.mapped && !c.hidden)
    {
        return;
    }
    let _ = bounded(collect(snapshot, tx), deadline).await;
}
async fn collect(snapshot: &Snapshot, tx: &LookupPublisher) -> Option<()> {
    let session = Connection::session().await.ok()?;
    let address: String = call(
        &session,
        &object("org.a11y.Bus", "/org/a11y/bus")?,
        "org.a11y.Bus",
        "GetAddress",
        &(),
    )
    .await?;
    let bus = zbus::connection::Builder::address(address.as_str())
        .ok()?
        .build()
        .await
        .ok()?;
    let registry = object("org.a11y.atspi.Registry", ROOT)?;
    let roots = children(&bus, &registry).await;
    if roots.len() > MAX_APPS {
        return None;
    }
    // A deep or slow application's tree must not consume the entire shared
    // deadline before later applications can publish any sections.
    collect_concurrently(
        roots
            .into_iter()
            .map(|root| collect_application(&bus, snapshot, tx, root)),
        MAX_ACTIVE_APPS,
    )
    .await;
    Some(())
}
async fn collect_application(
    bus: &Connection,
    snapshot: &Snapshot,
    tx: &LookupPublisher,
    root: Object,
) -> Option<()> {
    let dbus = object("org.freedesktop.DBus", "/org/freedesktop/DBus")?;
    let pid = call::<u32>(
        bus,
        &dbus,
        "org.freedesktop.DBus",
        "GetConnectionUnixProcessID",
        &root.0,
    )
    .await?;
    if !snapshot
        .clients
        .iter()
        .any(|c| c.pid == pid && c.mapped && !c.hidden)
    {
        return None;
    }
    let nodes = children(bus, &root).await;
    if nodes.len() > MAX_FRAMES {
        return None;
    }
    let mut frames = Vec::new();
    for node in nodes {
        if !role(bus, &node).await.is_some_and(|role| frame_role(&role))
            || !showing(bus, &node).await
        {
            continue;
        }
        if let Some(rect) = extents(bus, &node).await {
            frames.push((node, rect));
        }
    }
    let rectangles: Vec<_> = frames.iter().map(|(_, r)| *r).collect();
    for (frame_index, (frame, rect)) in frames.iter().enumerate() {
        let Some((client_index, scale)) = match_frame(snapshot, pid, &rectangles, frame_index)
        else {
            continue;
        };
        let bounds = Rect::from_xywh(0., 0., f64::from(rect.2), f64::from(rect.3)).ok()?;
        let client = &snapshot.clients[client_index];
        sections(&BusTree(bus), frame, bounds, |section| {
            for bounds in map_sections(client, scale, &[section]) {
                if tx
                    .send(LookupUpdate::Section {
                        client: client_index,
                        bounds,
                    })
                    .is_err()
                {
                    return false;
                }
            }
            true
        })
        .await;
    }
    Some(())
}
fn frame_role(role: &str) -> bool {
    // Telegram's custom Qt top-level widget is a Filler. Only direct application
    // children qualify, and PID plus unique full-window geometry must still match.
    matches!(role, "frame" | "window" | "dialog" | "filler" | "panel")
}

/// Refuse ambiguous same-process windows. Accept toolkit logical coordinates or the
/// window's monitor scale, never an arbitrary ratio that might fit a different window.
fn match_frame(
    snapshot: &Snapshot,
    pid: u32,
    frames: &[Extents],
    index: usize,
) -> Option<(usize, f64)> {
    let matches: Vec<_> = frames
        .iter()
        .enumerate()
        .flat_map(|(frame, rect)| {
            snapshot
                .clients
                .iter()
                .enumerate()
                .filter_map(move |(i, c)| {
                    if c.pid != pid || pid == 0 {
                        return None;
                    }
                    let monitor_scale = snapshot
                        .monitors
                        .iter()
                        .find(|m| m.id == c.monitor)
                        .map_or(1., |m| m.scale);
                    frame_scale(c, *rect, monitor_scale).map(|scale| (frame, i, scale))
                })
        })
        .collect();
    let mut candidates = matches.iter().filter(|(f, _, _)| *f == index);
    let &(_, client, scale) = candidates.next()?;
    if candidates.next().is_some() || matches.iter().filter(|(_, c, _)| *c == client).count() != 1 {
        return None;
    }
    Some((client, scale))
}
fn frame_scale(client: &Client, (x, y, w, h): Extents, monitor_scale: f64) -> Option<f64> {
    if x != 0 || y != 0 || w <= 0 || h <= 0 {
        return None;
    }
    [1., monitor_scale].into_iter().find(|s| {
        s.is_finite()
            && *s > 0.
            && (f64::from(w) / s - client.size[0]).abs() <= 1.
            && (f64::from(h) / s - client.size[1]).abs() <= 1.
    })
}
fn selectable(role: &str) -> bool {
    matches!(
        role,
        "tool bar"
            | "panel"
            | "scroll pane"
            | "split pane"
            | "page tab list"
            | "document web"
            | "landmark"
            | "tree"
            | "statusbar"
            | "menu bar"
            | "paragraph"
            | "heading"
            | "image"
            | "link"
            | "button"
            | "push button"
            | "toggle button"
            | "check box"
            | "radio button"
            | "entry"
            | "combo box"
            | "list"
            | "list item"
            | "table"
            | "table cell"
            | "cell"
            | "button menu"
            | "form"
            | "article"
            | "text"
            | "static"
            | "label"
            | "caption"
    )
}
fn candidate(role: &str, rect: Rect<GlobalLogical>, window: Rect<GlobalLogical>) -> bool {
    if rect.width() < 4. || rect.height() < 4. {
        return false;
    }
    if selectable(role) {
        return true;
    }
    // Generic HTML/Qt containers also wrap icons and text. Keep substantial areas or
    // bars spanning most of the window, instead of selecting every small wrapper.
    matches!(role, "section" | "embedded" | "filler" | "grouping")
        && ((rect.width() >= 96. && rect.height() >= 64.)
            || (rect.width() >= window.width() * 0.8 && rect.height() >= 24.)
            || (rect.height() >= window.height() * 0.8 && rect.width() >= 24.))
}
fn descend(role: &str) -> bool {
    // Selectable containers can still contain smaller components (for example,
    // a paragraph or heading containing links). Text contents are never read.
    selectable(role)
        || matches!(
            role,
            "frame"
                | "window"
                | "dialog"
                | "panel"
                | "scroll pane"
                | "split pane"
                | "layered pane"
                | "root pane"
                | "filler"
                | "section"
                | "internal frame"
                | "document web"
                | "embedded"
                | "landmark"
                | "list"
                | "list item"
                | "table"
                | "table row"
                | "table cell"
                | "form"
                | "article"
                | "link"
                | "grouping"
        )
}
fn layout_container(role: &str) -> bool {
    matches!(role, "section" | "filler" | "grouping")
}
#[derive(Clone)]
struct Metadata {
    role: String,
    showing: bool,
    extents: Option<Extents>,
}
trait Tree {
    fn metadata(&self, node: &Object) -> impl Future<Output = Option<Metadata>>;
    fn children(&self, node: &Object) -> impl Future<Output = Vec<Object>>;
}
struct BusTree<'a>(&'a Connection);
impl Tree for BusTree<'_> {
    async fn metadata(&self, node: &Object) -> Option<Metadata> {
        let (role, states) = futures_lite::future::zip(
            role(self.0, node),
            call::<Vec<u32>>(self.0, node, ACCESSIBLE, "GetState", &()),
        )
        .await;
        let role = role?;
        if !selectable(&role) && !descend(&role) {
            return None;
        }
        let states = states?;
        if !available(&states) {
            return None;
        }
        let showing = visible(&states);
        // Gecko can expose visible children through layout-only sections whose
        // own extents are (-1,-1,-1,-1) and whose SHOWING flag is unset.
        if !showing && !layout_container(&role) {
            return None;
        }
        let extents = extents(self.0, node).await;
        Some(Metadata {
            role,
            showing,
            extents,
        })
    }
    async fn children(&self, node: &Object) -> Vec<Object> {
        children(self.0, node).await
    }
}
type Visit = (Object, usize, Rect<GlobalLogical>);
struct Branch {
    candidate: Option<Rect<GlobalLogical>>,
    children: Vec<Visit>,
}
async fn inspect(
    tree: &impl Tree,
    (node, depth, parent): Visit,
    bounds: Rect<GlobalLogical>,
) -> Option<Branch> {
    let metadata = tree.metadata(&node).await?;
    let role = metadata.role;
    let boxless =
        layout_container(&role) && metadata.extents.is_none_or(|(_, _, w, h)| w <= 0 || h <= 0);
    if !metadata.showing && !boxless {
        return None;
    }
    let has_bounds = metadata.extents.is_some() && !boxless;
    let clip = if boxless {
        parent
    } else if let Some((x, y, w, h)) = metadata.extents {
        let rect = Rect::from_xywh(f64::from(x), f64::from(y), f64::from(w), f64::from(h)).ok()?;
        intersection(rect, parent)?
    } else {
        // A structural node without Component may contain usable components.
        parent
    };
    let candidate =
        (has_bounds && candidate(&role, clip, bounds) && clip != bounds).then_some(clip);
    let children = if depth < MAX_DEPTH && descend(&role) {
        tree.children(&node)
            .await
            .into_iter()
            .take(MAX_NODES)
            .map(|child| (child, depth + 1, clip))
            .collect()
    } else {
        Vec::new()
    };
    Some(Branch {
        candidate,
        children,
    })
}
async fn sections(
    tree: &impl Tree,
    frame: &Object,
    bounds: Rect<GlobalLogical>,
    mut publish: impl FnMut(Rect<GlobalLogical>) -> bool,
) -> Vec<Rect<GlobalLogical>> {
    let mut queue = VecDeque::from([(frame.clone(), 0, bounds)]);
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    let mut result = Vec::new();
    loop {
        while pending.len() < MAX_IN_FLIGHT && seen.len() < MAX_NODES {
            let Some(visit) = queue.pop_front() else {
                break;
            };
            if visit.0.1.as_str() == NULL || !seen.insert(visit.0.clone()) {
                continue;
            }
            pending.push(Box::pin(inspect(tree, visit, bounds)));
        }
        if pending.is_empty() {
            break;
        }
        // Poll independent branches together so a slow sibling does not block
        // deeper descendants. Dropping this future cancels all outstanding calls.
        let branch = next_ready(&mut pending).await;
        let Some(branch) = branch else { continue };
        if let Some(clip) = branch.candidate
            && !result.contains(&clip)
        {
            result.push(clip);
            if !publish(clip) {
                break;
            }
        }
        // The queue and total inspected nodes are bounded independently: queued
        // siblings must not use up all space for their own descendants.
        let room = MAX_NODES.saturating_sub(queue.len());
        queue.extend(branch.children.into_iter().take(room));
    }
    // Prefer the smallest enclosing exposed element; text contents are never queried.
    result.sort_by(|a, b| (a.width() * a.height()).total_cmp(&(b.width() * b.height())));
    result
}
fn map_sections(
    client: &Client,
    scale: f64,
    sections: &[Rect<GlobalLogical>],
) -> Vec<Rect<GlobalLogical>> {
    let Ok(window) = Rect::from_xywh(client.at[0], client.at[1], client.size[0], client.size[1])
    else {
        return Vec::new();
    };
    sections
        .iter()
        .filter_map(|r| {
            let rect = Rect::from_xywh(
                client.at[0] + r.min.x / scale,
                client.at[1] + r.min.y / scale,
                r.width() / scale,
                r.height() / scale,
            )
            .ok()?;
            intersection(rect, window).filter(|r| *r != window)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;
    use futures_lite::future::block_on;
    use std::collections::HashMap;
    fn snapshot() -> Snapshot {
        Snapshot {
            monitors: serde_json::from_value(serde_json::json!([{
                "id": 1, "name":"left", "x":-800, "y":-100, "width":1200,
                "height":900, "scale":1.5, "transform":0,
                "activeWorkspace":{"id":1}, "specialWorkspace":{"id":0}
            }]))
            .unwrap(),
            clients: serde_json::from_value(serde_json::json!([{
                "pid":42, "monitor":1, "at":[-700,-50], "size":[400,300],
                "mapped":true, "hidden":false, "floating":false,
                "pinned":false, "workspace":{"id":1}
            }]))
            .unwrap(),
        }
    }
    #[test]
    fn matches_pid_and_logical_or_monitor_scaled_geometry_only() {
        let s = snapshot();
        assert_eq!(match_frame(&s, 42, &[(0, 0, 400, 300)], 0), Some((0, 1.)));
        assert_eq!(match_frame(&s, 42, &[(0, 0, 600, 450)], 0), Some((0, 1.5)));
        assert_eq!(match_frame(&s, 99, &[(0, 0, 400, 300)], 0), None);
        assert_eq!(match_frame(&s, 42, &[(0, 0, 800, 600)], 0), None);
        assert_eq!(match_frame(&s, 42, &[(10, 0, 400, 300)], 0), None);
        assert_eq!(match_frame(&s, 42, &[(0, 0, 0, 0)], 0), None);
    }
    #[test]
    fn refuses_ambiguous_windows_and_frames_even_on_hidden_workspaces() {
        let mut s = snapshot();
        assert_eq!(
            match_frame(&s, 42, &[(0, 0, 400, 300), (0, 0, 400, 300)], 0),
            None
        );
        let mut second = s.clients[0].clone();
        second.workspace = serde_json::from_value(serde_json::json!({"id": 99})).unwrap();
        s.clients.push(second);
        assert_eq!(match_frame(&s, 42, &[(0, 0, 400, 300)], 0), None);
    }
    #[test]
    fn maps_fractional_sections_to_negative_desktop_and_clips_to_window() {
        let s = snapshot();
        let local = Rect::from_xywh(-30., 60., 180., 900.).unwrap();
        assert_eq!(
            map_sections(&s.clients[0], 1.5, &[local]),
            vec![Rect::from_xywh(-700., -10., 100., 260.).unwrap()]
        );
    }
    #[test]
    fn ignores_hidden_iconified_and_defunct_nodes() {
        let flags = (1 << 25) | (1 << 30);
        assert!(visible(&[flags, 0]));
        for state in [0, 1 << 25, 1 << 30, flags | (1 << 6), flags | (1 << 15)] {
            assert!(!visible(&[state]));
        }
        assert!(!visible(&[]));
    }
    struct FakeTree(HashMap<Object, (Metadata, Vec<Object>)>);
    impl Tree for FakeTree {
        async fn metadata(&self, node: &Object) -> Option<Metadata> {
            self.0.get(node).map(|n| n.0.clone())
        }
        async fn children(&self, node: &Object) -> Vec<Object> {
            self.0.get(node).map_or_else(Vec::new, |n| n.1.clone())
        }
    }
    fn node(id: &str) -> Object {
        object(":1.99", &format!("/test/{id}")).unwrap()
    }
    #[test]
    fn traverses_text_geometry_clips_scroll_content_and_skips_hidden_nodes_and_cycles() {
        let mut tree = FakeTree(HashMap::new());
        for (id, role, rect, showing, children) in [
            (
                "root",
                "frame",
                Some((0, 0, 400, 300)),
                true,
                vec!["scroll", "hidden", "text", "structure", "root"],
            ),
            (
                "scroll",
                "scroll pane",
                Some((100, 40, 300, 260)),
                true,
                vec!["panel"],
            ),
            ("panel", "panel", Some((80, -20, 200, 200)), true, vec![]),
            ("hidden", "panel", Some((0, 0, 80, 80)), false, vec![]),
            ("text", "text", Some((0, 0, 100, 100)), true, vec!["nested"]),
            ("nested", "panel", Some((0, 0, 50, 50)), true, vec![]),
            ("structure", "panel", None, true, vec!["toolbar"]),
            ("toolbar", "tool bar", Some((0, 0, 400, 40)), true, vec![]),
        ] {
            tree.0.insert(
                node(id),
                (
                    Metadata {
                        role: role.into(),
                        showing,
                        extents: rect,
                    },
                    children.into_iter().map(node).collect(),
                ),
            );
        }
        let result = block_on(sections(
            &tree,
            &node("root"),
            Rect::from_xywh(0., 0., 400., 300.).unwrap(),
            |_| true,
        ));
        assert_eq!(
            result,
            vec![
                Rect::from_xywh(0., 0., 50., 50.).unwrap(),
                Rect::from_xywh(0., 0., 100., 100.).unwrap(),
                Rect::from_xywh(0., 0., 400., 40.).unwrap(),
                Rect::from_xywh(100., 40., 180., 140.).unwrap(),
                Rect::from_xywh(100., 40., 300., 260.).unwrap()
            ]
        );
    }
    #[test]
    fn telegram_filler_window_and_panels_keep_strict_geometry_matching() {
        assert!(frame_role("filler"));
        assert!(!frame_role("push button"));
        let snapshot = snapshot();
        assert_eq!(
            match_frame(&snapshot, 42, &[(0, 0, 400, 300)], 0),
            Some((0, 1.))
        );
        assert_eq!(match_frame(&snapshot, 7, &[(0, 0, 400, 300)], 0), None);
        assert_eq!(match_frame(&snapshot, 42, &[(10, 0, 400, 300)], 0), None);
        assert_eq!(match_frame(&snapshot, 42, &[(0, 0, 200, 300)], 0), None);
        let mut tree = FakeTree(HashMap::new());
        for (id, role, rect, showing, children) in [
            (
                "window",
                "filler",
                (0, 0, 400, 300),
                true,
                vec!["sidebar", "content", "hidden", "icon"],
            ),
            ("sidebar", "filler", (0, 0, 120, 300), true, vec![]),
            ("content", "filler", (120, 0, 280, 300), true, vec!["cell"]),
            ("cell", "cell", (120, 260, 280, 80), true, vec![]),
            ("hidden", "filler", (0, 0, 100, 100), false, vec![]),
            ("icon", "filler", (10, 10, 20, 20), true, vec![]),
        ] {
            tree.0.insert(
                node(id),
                (
                    Metadata {
                        role: role.into(),
                        showing,
                        extents: Some(rect),
                    },
                    children.into_iter().map(node).collect(),
                ),
            );
        }
        let result = block_on(sections(
            &tree,
            &node("window"),
            Rect::from_xywh(0., 0., 400., 300.).unwrap(),
            |_| true,
        ));
        assert_eq!(result.len(), 3);
        assert!(result.contains(&Rect::from_xywh(0., 0., 120., 300.).unwrap()));
        assert!(result.contains(&Rect::from_xywh(120., 0., 280., 300.).unwrap()));
        assert!(result.contains(&Rect::from_xywh(120., 260., 280., 40.).unwrap()));
    }
    #[test]
    fn a_stalled_application_does_not_block_later_applications() {
        use std::cell::Cell;
        let completed = Cell::new(0);
        let jobs = (0..10).map(|i| {
            let completed = &completed;
            async move {
                if i == 0 {
                    std::future::pending::<()>().await;
                }
                completed.set(completed.get() + 1);
            }
        });
        assert!(
            block_on(bounded(
                collect_concurrently(jobs, MAX_ACTIVE_APPS),
                Instant::now() + Duration::from_millis(2)
            ))
            .is_none()
        );
        assert_eq!(completed.get(), 9);
    }
    #[test]
    fn gecko_boxless_sections_do_not_hide_visible_page_elements() {
        let mut tree = FakeTree(HashMap::new());
        for (id, role, showing, extents, children) in [
            (
                "root",
                "document web",
                true,
                (0, 0, 400, 300),
                vec!["layout", "inactive"],
            ),
            ("layout", "section", false, (-1, -1, -1, -1), vec!["zero"]),
            (
                "zero",
                "section",
                false,
                (0, 0, 0, 0),
                vec!["paragraph", "image", "list", "hidden"],
            ),
            ("paragraph", "paragraph", true, (20, 20, 90, 14), vec![]),
            ("image", "image", true, (20, 50, 120, 90), vec![]),
            ("list", "list", true, (200, 10, 200, 290), vec!["link"]),
            ("link", "link", true, (210, 20, 60, 14), vec![]),
            ("hidden", "section", false, (0, 0, 100, 100), vec!["bad"]),
            (
                "inactive",
                "document web",
                false,
                (-1, -1, -1, -1),
                vec!["bad"],
            ),
            ("bad", "image", true, (0, 0, 10, 10), vec![]),
        ] {
            tree.0.insert(
                node(id),
                (
                    Metadata {
                        role: role.into(),
                        showing,
                        extents: Some(extents),
                    },
                    children.into_iter().map(node).collect(),
                ),
            );
        }
        let result = block_on(sections(
            &tree,
            &node("root"),
            Rect::from_xywh(0., 0., 400., 300.).unwrap(),
            |_| true,
        ));
        assert_eq!(result.len(), 4);
        assert!(result.contains(&Rect::from_xywh(20., 20., 90., 14.).unwrap()));
        assert!(result.contains(&Rect::from_xywh(210., 20., 60., 14.).unwrap()));
        assert!(!result.contains(&Rect::from_xywh(0., 0., 10., 10.).unwrap()));
        assert!(!available(&[(1 << 30) | (1 << 6)]));
        assert!(!available(&[(1 << 30) | (1 << 15)]));
    }
    #[test]
    fn reaches_electron_sections_behind_deep_web_and_embedded_wrappers() {
        let mut tree = FakeTree(HashMap::new());
        // VS Code's observed ancestry: native panels, web document, embedded UI,
        // then repeated HTML sections before the sidebar/editor at depth 18+.
        for depth in 0..26 {
            let role = match depth {
                0 => "frame",
                1..=6 => "panel",
                7 => "document web",
                9 => "embedded",
                _ => "section",
            };
            let children = if depth == 25 {
                vec![
                    node("sidebar"),
                    node("editor"),
                    node("icon"),
                    node("status"),
                ]
            } else {
                vec![node(&format!("wrapper{}", depth + 1))]
            };
            tree.0.insert(
                node(&format!("wrapper{depth}")),
                (
                    Metadata {
                        role: role.into(),
                        showing: true,
                        extents: Some((0, 0, 1129, 1388)),
                    },
                    children,
                ),
            );
        }
        for (id, role, extents) in [
            ("sidebar", "section", (48, 70, 282, 1296)),
            ("editor", "landmark", (330, 35, 517, 1331)),
            ("icon", "section", (48, 70, 22, 22)),
            ("status", "statusbar", (0, 1366, 1129, 22)),
        ] {
            tree.0.insert(
                node(id),
                (
                    Metadata {
                        role: role.into(),
                        showing: true,
                        extents: Some(extents),
                    },
                    vec![],
                ),
            );
        }
        let mut published = Vec::new();
        let result = block_on(sections(
            &tree,
            &node("wrapper0"),
            Rect::from_xywh(0., 0., 1129., 1388.).unwrap(),
            |r| {
                published.push(r);
                true
            },
        ));
        assert_eq!(result.len(), 3);
        assert_eq!(published.len(), 3);
        assert!(result.contains(&Rect::from_xywh(48., 70., 282., 1296.).unwrap()));
        assert!(result.contains(&Rect::from_xywh(330., 35., 517., 1331.).unwrap()));
        assert!(result.contains(&Rect::from_xywh(0., 1366., 1129., 22.).unwrap()));
    }
    #[test]
    fn reaches_nested_inline_elements_below_deep_page_wrappers() {
        let mut tree = FakeTree(HashMap::new());
        for depth in 0..40 {
            tree.0.insert(
                node(&format!("wrapper{depth}")),
                (
                    Metadata {
                        role: "section".into(),
                        showing: true,
                        extents: Some((0, 0, 400, 300)),
                    },
                    vec![if depth == 39 {
                        node("paragraph")
                    } else {
                        node(&format!("wrapper{}", depth + 1))
                    }],
                ),
            );
        }
        for (id, role, rect, children) in [
            ("paragraph", "paragraph", (10, 20, 300, 100), vec!["link"]),
            ("link", "link", (20, 30, 100, 20), vec!["label"]),
            ("label", "static", (20, 30, 60, 20), vec![]),
        ] {
            assert!(descend(role));
            tree.0.insert(
                node(id),
                (
                    Metadata {
                        role: role.into(),
                        showing: true,
                        extents: Some(rect),
                    },
                    children.into_iter().map(node).collect(),
                ),
            );
        }
        let result = block_on(sections(
            &tree,
            &node("wrapper0"),
            Rect::from_xywh(0., 0., 400., 300.).unwrap(),
            |_| true,
        ));
        assert_eq!(result.len(), 3);
        assert_eq!(result[0], Rect::from_xywh(20., 30., 60., 20.).unwrap());
    }
    struct StallingTree(FakeTree);
    impl Tree for StallingTree {
        async fn metadata(&self, object: &Object) -> Option<Metadata> {
            if *object == node("stall") {
                std::future::pending().await
            } else {
                self.0.metadata(object).await
            }
        }
        async fn children(&self, object: &Object) -> Vec<Object> {
            self.0.children(object).await
        }
    }
    #[test]
    fn publishes_deeper_sections_even_when_an_earlier_sibling_stalls() {
        let metadata = |role: &str, extents| Metadata {
            role: role.into(),
            showing: true,
            extents: Some(extents),
        };
        let tree = StallingTree(FakeTree(HashMap::from([
            (
                node("root"),
                (
                    metadata("frame", (0, 0, 400, 300)),
                    vec![node("stall"), node("wrapper")],
                ),
            ),
            (
                node("wrapper"),
                (metadata("section", (0, 0, 400, 300)), vec![node("sidebar")]),
            ),
            (
                node("sidebar"),
                (metadata("section", (0, 0, 100, 300)), vec![]),
            ),
        ])));
        let mut published = Vec::new();
        let result = block_on(bounded(
            sections(
                &tree,
                &node("root"),
                Rect::from_xywh(0., 0., 400., 300.).unwrap(),
                |r| {
                    published.push(r);
                    true
                },
            ),
            Instant::now() + Duration::from_millis(2),
        ));
        assert!(result.is_none());
        assert_eq!(
            published,
            vec![Rect::from_xywh(0., 0., 100., 300.).unwrap()]
        );
    }
    #[test]
    fn traversal_keeps_node_and_depth_limits_and_stops_when_receiver_closes() {
        let metadata = |extents| Metadata {
            role: "section".into(),
            showing: true,
            extents: Some(extents),
        };
        let mut tree = FakeTree(HashMap::new());
        for depth in 0..MAX_DEPTH + 8 {
            tree.0.insert(
                node(&format!("deep{depth}")),
                (
                    metadata((0, 0, i32::try_from(MAX_NODES + 200).unwrap(), 300)),
                    vec![node(&format!("deep{}", depth + 1))],
                ),
            );
        }
        tree.0.insert(
            node(&format!("deep{}", MAX_DEPTH + 8)),
            (metadata((0, 0, 100, 300)), vec![]),
        );
        let bounds = Rect::from_xywh(
            0.,
            0.,
            f64::from(u32::try_from(MAX_NODES + 200).unwrap()),
            300.,
        )
        .unwrap();
        assert!(
            !block_on(sections(&tree, &node("deep0"), bounds, |_| true))
                .contains(&Rect::from_xywh(0., 0., 100., 300.).unwrap())
        );
        tree.0.insert(
            node("wide"),
            (
                metadata((0, 0, i32::try_from(MAX_NODES + 200).unwrap(), 300)),
                (0..MAX_NODES + 10)
                    .map(|i| node(&format!("child{i}")))
                    .collect(),
            ),
        );
        for i in 0..MAX_NODES + 10 {
            let x = i32::try_from(i).unwrap();
            tree.0.insert(
                node(&format!("child{i}")),
                (metadata((x, 0, 100, 300)), vec![]),
            );
        }
        let result = block_on(sections(&tree, &node("wide"), bounds, |_| true));
        assert_eq!(result.len(), MAX_NODES - 1);
        let result = block_on(sections(&tree, &node("wide"), bounds, |_| false));
        assert_eq!(result.len(), 1);
    }
    #[test]
    fn limits_concurrent_queries_and_drops_them_at_the_deadline() {
        use std::cell::Cell;
        struct Active<'a>(&'a Cell<usize>);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 1);
            }
        }
        struct BusyTree {
            active: Cell<usize>,
            peak: Cell<usize>,
        }
        impl Tree for BusyTree {
            async fn metadata(&self, object: &Object) -> Option<Metadata> {
                if *object == node("root") {
                    return Some(Metadata {
                        role: "frame".into(),
                        showing: true,
                        extents: Some((0, 0, 400, 300)),
                    });
                }
                self.active.set(self.active.get() + 1);
                self.peak.set(self.peak.get().max(self.active.get()));
                let _active = Active(&self.active);
                std::future::pending().await
            }
            async fn children(&self, _: &Object) -> Vec<Object> {
                (0..32).map(|i| node(&format!("child{i}"))).collect()
            }
        }
        let tree = BusyTree {
            active: Cell::new(0),
            peak: Cell::new(0),
        };
        assert!(
            block_on(bounded(
                sections(
                    &tree,
                    &node("root"),
                    Rect::from_xywh(0., 0., 400., 300.).unwrap(),
                    |_| true
                ),
                Instant::now() + Duration::from_millis(2)
            ))
            .is_none()
        );
        assert_eq!(tree.peak.get(), MAX_IN_FLIGHT);
        assert_eq!(tree.active.get(), 0);
    }
    #[test]
    fn stalled_accessibility_future_is_cancelled_by_deadline() {
        assert!(
            block_on(bounded(
                std::future::pending::<()>(),
                Instant::now() + Duration::from_millis(2)
            ))
            .is_none()
        );
        assert_eq!(
            block_on(bounded(
                async { 42 },
                Instant::now() + Duration::from_secs(1)
            )),
            Some(42)
        );
    }
}
