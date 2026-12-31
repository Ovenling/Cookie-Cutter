//! Compact control strips and image/text/action rows inferred from alignment.
use super::BoxPixels;
use std::time::Instant;

pub(super) fn siblings(
    items: &[BoxPixels],
    sx: f64,
    sy: f64,
    deadline: Instant,
) -> Vec<Vec<BoxPixels>> {
    let mut items = items.to_vec();
    items.sort_by_key(|b| b.x);
    let mut rows: Vec<(BoxPixels, BoxPixels, Vec<BoxPixels>)> = Vec::new();
    for item in items {
        if Instant::now() >= deadline {
            break;
        }
        let best = rows
            .iter_mut()
            .filter(|(_, last, _)| {
                item.x >= last.x + last.w
                    && f64::from(item.x - last.x - last.w) * sx <= (f64::from(last.h) * sy).max(12.)
                    && f64::from(item.y.abs_diff(last.y)) * sy <= 4.
                    && item.h.max(last.h) * 2 <= item.h.min(last.h) * 3
            })
            .min_by_key(|(_, last, _)| item.x - last.x - last.w);
        if let Some((bounds, last, count)) = best {
            *bounds = union(*bounds, item);
            *last = item;
            count.push(item);
        } else {
            rows.push((item, item, vec![item]));
        }
    }
    rows.into_iter()
        .filter_map(|(_, _, members)| (members.len() >= 2).then_some(members))
        .collect()
}

pub(super) fn profiles(
    media: &[BoxPixels],
    text: &[BoxPixels],
    controls: &[BoxPixels],
    sx: f64,
    sy: f64,
    deadline: Instant,
) -> Vec<BoxPixels> {
    let mut result = Vec::new();
    for image in media {
        if Instant::now() >= deadline {
            break;
        }
        let width = f64::from(image.w) * sx;
        let height = f64::from(image.h) * sy;
        if !(64. ..=200.).contains(&height) || !(0.75..=1.33).contains(&(width / height)) {
            continue;
        }
        let mut bounds = *image;
        let mut found = false;
        let mut texts: Vec<_> = text
            .iter()
            .filter(|t| {
                t.x >= image.x + image.w
                    && t.y >= image.y
                    && t.y + t.h <= image.y + image.h
                    && f64::from(t.x - image.x - image.w) * sx <= width * 2.
            })
            .copied()
            .collect();
        texts.sort_by_key(|t| t.x);
        for item in texts {
            let candidate = union(bounds, item);
            if !media.iter().any(|m| m != image && overlaps(candidate, *m)) {
                bounds = candidate;
                found = true;
            }
        }
        if !found {
            continue;
        }
        for item in controls {
            if item.x >= bounds.x + bounds.w
                && item.y >= image.y
                && item.y + item.h <= image.y + image.h
                && f64::from(item.x - bounds.x - bounds.w) * sx <= 64.
            {
                let candidate = union(bounds, *item);
                if !media.iter().any(|m| m != image && overlaps(candidate, *m)) {
                    bounds = candidate;
                }
            }
        }
        result.push(bounds);
    }
    result
}
pub(super) fn union(a: BoxPixels, b: BoxPixels) -> BoxPixels {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    BoxPixels {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}
fn overlaps(a: BoxPixels, b: BoxPixels) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}
