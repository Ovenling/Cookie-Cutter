//! Geometry from the optional GNOME Shell extension, authenticated to Shell's bus connection.
use std::{collections::HashSet, time::Instant};

use cookie_cutter_core::{GlobalLogical, Rect};
use zbus::{Connection, names::OwnedUniqueName};

use super::{DesktopSnapshot, MAX_REPLY, MAX_WINDOWS};

const DESTINATION: &str = "org.gnome.Shell";
const INTERFACE: &str = "ing.ovenl.CookieCutter.WindowTargets1";
const OBJECT: &str = "/ing/ovenl/CookieCutter/WindowTargets";
const MAX_OUTPUTS: usize = 64;
const MAX_CONNECTOR_LEN: usize = 256;

type Geometry = (i32, i32, i32, i32);
type OutputGeometry = (String, i32, i32, i32, i32);

pub(super) fn snapshot(deadline: Instant) -> Option<DesktopSnapshot> {
    if Instant::now() >= deadline {
        return None;
    }
    async_io::block_on(futures_lite::future::race(query(), async {
        async_io::Timer::at(deadline).await;
        None
    }))
}

async fn query() -> Option<DesktopSnapshot> {
    let bus = Connection::session().await.ok()?;
    let owner: OwnedUniqueName = bus
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(DESTINATION,),
        )
        .await
        .ok()?
        .body()
        .deserialize()
        .ok()?;
    // Address the unique owner. If Shell exits during the request, no replacement
    // owner or separately registered extension name can supply the reply.
    let reply = bus
        .call_method(
            Some(owner.as_str()),
            OBJECT,
            Some(INTERFACE),
            "GetSnapshot",
            &(),
        )
        .await
        .ok()?;
    if reply.header().sender()?.as_str() != owner.as_str() {
        return None;
    }
    let body = reply.body();
    if body.data().len() > MAX_REPLY {
        return None;
    }
    let (outputs, windows): (Vec<OutputGeometry>, Vec<Geometry>) = body.deserialize().ok()?;
    normalize(outputs, windows)
}

fn normalize(outputs: Vec<OutputGeometry>, windows: Vec<Geometry>) -> Option<DesktopSnapshot> {
    if outputs.is_empty() || outputs.len() > MAX_OUTPUTS || windows.len() > MAX_WINDOWS {
        return None;
    }
    let mut names = HashSet::new();
    for (name, ..) in &outputs {
        if name.is_empty() || name.len() > MAX_CONNECTOR_LEN || !names.insert(name) {
            return None;
        }
    }
    let outputs = outputs
        .into_iter()
        .map(|(name, x, y, width, height)| Some((name, logical_rect((x, y, width, height))?)))
        .collect::<Option<Vec<_>>>()?;
    let windows = windows
        .into_iter()
        .map(logical_rect)
        .collect::<Option<Vec<_>>>()?;
    Some(DesktopSnapshot { outputs, windows })
}

fn logical_rect((x, y, width, height): Geometry) -> Option<Rect<GlobalLogical>> {
    if width <= 0 || height <= 0 {
        return None;
    }
    Rect::from_xywh(x.into(), y.into(), width.into(), height.into()).ok()
}
