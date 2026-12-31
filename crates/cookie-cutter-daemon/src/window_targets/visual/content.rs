//! Background-relative components, text grouping, and image/text card proposals.
//! These are crop suggestions, not semantic recognition or OCR.
use super::{BoxPixels, Grid, color_distance};
use cookie_cutter_core::{ImageMemoryBudget, protected_mapping_allocation_bytes};
use cookie_cutter_render::Image;
use std::time::Instant;

const MAX_COMPONENTS: usize = 8192;
const MAX_SURFACES: usize = 8;
const MAX_TARGETS: usize = 2048;

#[derive(Default)]
pub(super) struct Content {
    pub sibling_groups: Vec<Vec<BoxPixels>>,
    pub media: Vec<BoxPixels>,
    pub avatars: Vec<BoxPixels>,
    pub text: Vec<BoxPixels>,
    pub cards: Vec<BoxPixels>,
    pub surfaces: Vec<BoxPixels>,
}
impl Content {
    pub fn boxes(self) -> impl Iterator<Item = BoxPixels> {
        self.media
            .into_iter()
            .chain(self.avatars)
            .chain(self.text)
            .chain(self.cards)
            .chain(self.surfaces)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct CaptionOwner {
    image: usize,
    below: bool,
}

#[derive(Clone, Copy)]
struct Component {
    bounds: BoxPixels,
    count: u32,
}

impl Grid {
    pub(super) fn content(&self, memory: &ImageMemoryBudget, deadline: Instant) -> Content {
        let mut result = Content::default();
        if Instant::now() >= deadline {
            return result;
        }
        let w = self.image.width();
        let h = self.image.height();
        // One byte of flags and one u32 flood-fill queue slot per sampled pixel.
        // Both buffers use the same protected/wiped storage as screenshots.
        let mask_width = w.div_ceil(4);
        let Some(bytes) = protected_mapping_allocation_bytes(
            u64::from(mask_width) * u64::from(h) * 4,
        )
        .and_then(|a| {
            protected_mapping_allocation_bytes(u64::from(w) * u64::from(h) * 4).map(|b| a + b)
        }) else {
            return result;
        };
        let Ok(_reservation) = memory.try_reserve(bytes + 32768 * 4) else {
            return result;
        };
        let (Ok(mut mask), Ok(mut queue)) =
            (Image::transparent(mask_width, h), Image::transparent(w, h))
        else {
            return result;
        };
        let root = BoxPixels { x: 0, y: 0, w, h };
        let mut pending = vec![root];
        let mut visited = Vec::new();
        let mut controls = Vec::new();
        let mut inline_parts = Vec::new();
        let sx = self.bounds.width() / f64::from(w);
        let sy = self.bounds.height() / f64::from(h);
        while let Some(area) = pending.pop() {
            if Instant::now() >= deadline || visited.len() >= MAX_SURFACES {
                break;
            }
            visited.push(area);
            let Some(components) = self.components(area, &mut mask, &mut queue, deadline) else {
                break;
            };
            let mut glyphs = Vec::new();
            for component in &components {
                if Instant::now() >= deadline {
                    break;
                }
                let b = component.bounds;
                let width = f64::from(b.w) * sx;
                let height = f64::from(b.h) * sy;
                let density = f64::from(component.count) / f64::from(b.w * b.h);
                // Keep short connected runs (including timestamps and emoji)
                // available to an established message, even when they cannot
                // independently qualify as a text-block suggestion.
                if width <= 400.
                    && (2. ..=48.).contains(&height)
                    && component.count >= 2
                    && inline_parts.len() < MAX_COMPONENTS
                {
                    inline_parts.push(b);
                }
                if (16. ..=400.).contains(&width)
                    && (10. ..=48.).contains(&height)
                    && density >= 0.65
                    && width >= height * 1.15
                    && self.flat_control(b)
                {
                    if controls.len() < MAX_TARGETS && !controls.contains(&b) {
                        controls.push(b);
                        result.surfaces.push(b);
                    }
                    if visited.len() + pending.len() < MAX_SURFACES
                        && !visited.contains(&b)
                        && !pending.contains(&b)
                    {
                        pending.push(b);
                    }
                } else if width >= 64. && height >= 48. && density >= 0.40 {
                    if b.w >= area.w.saturating_sub(2) || b.h >= area.h.saturating_sub(2) {
                        continue;
                    }
                    if self.is_picture(b, deadline) {
                        if result.media.len() < MAX_TARGETS {
                            result.media.push(b);
                        }
                    } else if density >= 0.65 && !visited.contains(&b) && !pending.contains(&b) {
                        // A flat card can have a different background from the page.
                        // Re-estimate its own background to expose text inside it.
                        if result.surfaces.len() < MAX_TARGETS {
                            result.surfaces.push(b);
                        }
                        if visited.len() + pending.len() < MAX_SURFACES {
                            pending.push(b);
                        }
                    }
                } else if (18. ..=64.).contains(&width)
                    && (18. ..=64.).contains(&height)
                    && (0.65..=1.55).contains(&(width / height))
                    && density >= 0.30
                    && self.is_picture(b, deadline)
                {
                    if result.avatars.len() < MAX_TARGETS {
                        result.avatars.push(b);
                    }
                } else if width >= 32. && (18. ..48.).contains(&height) && density >= 0.65 {
                    if result.surfaces.len() < MAX_TARGETS {
                        result.surfaces.push(b);
                    }
                    if visited.len() + pending.len() < MAX_SURFACES
                        && !visited.contains(&b)
                        && !pending.contains(&b)
                    {
                        pending.push(b);
                    }
                } else if width <= 250. && height <= 48. {
                    // Single sampled pixels can be disconnected descenders or
                    // dots. Keep them for bounds recovery, not as text seeds.
                    glyphs.push(b);
                }
            }
            glyphs.retain(|g| {
                !result
                    .media
                    .iter()
                    .chain(&result.avatars)
                    .any(|m| m.contains(*g))
            });
            // Keep each image's caption column separate before grouping glyphs.
            // An avatar/menu in the next column must not bridge neighboring titles.
            let mut columns: Vec<(Option<CaptionOwner>, Vec<BoxPixels>)> = Vec::new();
            for glyph in glyphs {
                if Instant::now() >= deadline {
                    break;
                }
                let owner = caption_owner(glyph, &result.media, sx, sy);
                if let Some((_, glyphs)) = columns.iter_mut().find(|(key, _)| *key == owner) {
                    glyphs.push(glyph);
                } else {
                    columns.push((owner, vec![glyph]));
                }
            }
            for (_, glyphs) in columns {
                result.text.extend(group_text(glyphs, sx, sy, deadline));
            }
            result.text.truncate(MAX_TARGETS);
        }
        // Connected components inside images can be detached by background-colored
        // pixels. Never expose such fragments as page text.
        result
            .text
            .retain(|t| !result.media.iter().any(|m| m.overlap_fraction(*t) > 0.5));
        result
            .avatars
            .retain(|a| !result.media.iter().any(|m| m.overlap_fraction(*a) > 0.5));
        // Associate each small image with the nearest title to its right, but
        // only within the same thumbnail's caption. Keep the image itself as a
        // smaller target, while text hover includes its own avatar.
        for avatar in &result.avatars {
            if Instant::now() >= deadline {
                break;
            }
            let Some(owner) = caption_owner(*avatar, &result.media, sx, sy) else {
                continue;
            };
            let text = result
                .text
                .iter_mut()
                .filter(|t| {
                    let overlap = avatar
                        .bottom()
                        .min(t.bottom())
                        .saturating_sub(avatar.y.max(t.y));
                    caption_owner(**t, &result.media, sx, sy) == Some(owner)
                        && t.x >= avatar.right()
                        && f64::from(t.x - avatar.right()) * sx <= 24.
                        && overlap * 2 >= avatar.h.min(t.h)
                })
                .min_by_key(|t| t.x - avatar.right());
            if let Some(text) = text {
                *text = text.union(*avatar);
            }
        }
        inline_parts.retain(|part| !result.media.iter().any(|m| m.overlap_fraction(*part) > 0.5));
        inline_parts.sort_by_key(|part| part.x);
        // Chat/list rows have an avatar beside several text lines. Keep their
        // content together without extending to the pane edge or next message.
        for avatar in &result.avatars {
            if Instant::now() >= deadline {
                break;
            }
            let mut row = *avatar;
            let next = result
                .avatars
                .iter()
                .filter(|a| a.y > avatar.y && a.x.abs_diff(avatar.x) <= 4)
                .map(|a| a.y)
                .min()
                .unwrap_or(h);
            let mut texts: Vec<_> = result
                .text
                .iter()
                .filter(|t| {
                    t.x >= avatar.right()
                        && f64::from(t.x - avatar.right()) * sx <= 32.
                        && t.y + 2 >= avatar.y
                        && t.bottom() <= next
                })
                .copied()
                .collect();
            texts.sort_by_key(|t| t.y);
            let mut matched = false;
            for text in texts {
                if f64::from(text.y.saturating_sub(row.bottom())) * sy > 16. {
                    break;
                }
                row = row.union(text);
                matched = true;
            }
            // Coarse sampling can merge the first word of a header with a
            // reply above it, leaving no text block aligned with the avatar.
            // Nearby glyphs within the avatar's own band still establish the
            // message; the inline pass below fills out the remaining words.
            for part in &inline_parts {
                if Instant::now() >= deadline {
                    break;
                }
                if part.x >= avatar.right()
                    && f64::from(part.x - avatar.right()) * sx <= 32.
                    && part.y + 2 >= avatar.y
                    && part.bottom() <= avatar.bottom() + 2
                {
                    row = row.union(*part);
                    matched = true;
                }
            }
            if matched && result.cards.len() < MAX_TARGETS {
                // Text recognition may split a mixed-script header, badge,
                // timestamp or link into several pieces. Grow across nearby
                // inline pieces inside the established text band. A peer-sized
                // avatar starts another message column; a small emoji does not.
                let right_limit = result
                    .avatars
                    .iter()
                    .filter(|other| {
                        other.x >= avatar.right()
                            && other.h * 4 >= avatar.h * 3
                            && other.y < row.bottom()
                            && other.bottom() > row.y
                    })
                    .map(|other| other.x)
                    .min()
                    .unwrap_or(w);
                let inline_top = row.y;
                let inline_bottom = row.bottom();
                for part in &inline_parts {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if part.x >= avatar.right()
                        && part.right() <= right_limit
                        && part.y + 2 >= inline_top
                        && part.bottom() <= inline_bottom + 2
                        && f64::from(part.x.saturating_sub(row.right())) * sx <= 24.
                    {
                        row = row.union(*part);
                    }
                }
                let mut attached_media = false;
                for media in &result.media {
                    if media.x >= avatar.right()
                        && f64::from(media.x - avatar.right()) * sx <= 32.
                        && media.y >= row.y
                        && media.bottom() <= next
                        && f64::from(media.y.saturating_sub(row.bottom())) * sy <= 16.
                    {
                        row = row.union(*media);
                        attached_media = true;
                    }
                }
                // A caption after an attachment belongs to the same message.
                // Stop at the next avatar and require the same text column,
                // rather than extending across the empty pane to other UI.
                let mut captions: Vec<_> = result
                    .text
                    .iter()
                    .filter(|text| {
                        attached_media
                            && text.x >= avatar.right()
                            && f64::from(text.x - avatar.right()) * sx <= 32.
                            && text.y >= row.bottom()
                            && text.bottom() <= next
                            && text.right() <= right_limit
                    })
                    .copied()
                    .collect();
                captions.sort_by_key(|text| text.y);
                for caption in captions {
                    if f64::from(caption.y.saturating_sub(row.bottom())) * sy > 24. {
                        break;
                    }
                    row = row.union(caption);
                }
                let x = row.x.saturating_sub(1);
                let y = row.y.saturating_sub(1);
                row = BoxPixels {
                    x,
                    y,
                    w: (row.right() + 1).min(w) - x,
                    h: (row.bottom() + 1).min(h) - y,
                };
                result.cards.push(row);
            }
        }
        for text in &mut result.text {
            let x = text.x.saturating_sub(1);
            let y = text.y.saturating_sub(1);
            let right = (text.right() + 1).min(w);
            let bottom = (text.bottom() + 1).min(h);
            *text = BoxPixels {
                x,
                y,
                w: right - x,
                h: bottom - y,
            };
        }
        result.text.sort_by_key(|t| (t.y, t.x));
        for (index, media) in result.media.iter().enumerate() {
            if Instant::now() >= deadline {
                break;
            }
            let mut card = *media;
            for text in &result.text {
                let Some(CaptionOwner {
                    image: owner,
                    below,
                }) = caption_owner(*text, &result.media, sx, sy)
                else {
                    continue;
                };
                let starts_next_row = below
                    && result.avatars.iter().any(|a| {
                        a.y >= media.bottom()
                            && a.y <= text.y + 2
                            && a.right() < media.x
                            && f64::from(media.x - a.right()) * sx <= 32.
                    });
                if owner != index || starts_next_row {
                    continue;
                }
                // Captions can be indented by an avatar. Follow successive nearby
                // title/metadata blocks, not just text aligned with the image edge.
                let nearby = if below {
                    f64::from(text.y.saturating_sub(card.bottom())) * sy <= 24.
                } else {
                    f64::from(text.x.saturating_sub(media.right())) * sx <= 32.
                };
                if nearby {
                    let union = card.union(*text);
                    if !result
                        .media
                        .iter()
                        .any(|other| other != media && union.overlap_fraction(*other) > 0.)
                    {
                        card = union;
                    }
                }
            }
            if card != *media {
                result.cards.push(card);
            }
        }
        result.sibling_groups = super::rows::siblings(&controls, sx, sy, deadline);
        result
            .sibling_groups
            .extend(super::rows::siblings(&result.media, sx, sy, deadline));
        for members in &result.sibling_groups {
            if let Some(bounds) = members.iter().copied().reduce(super::rows::union) {
                result.cards.push(bounds);
            }
        }
        result.cards.extend(super::rows::profiles(
            &result.media,
            &result.text,
            &controls,
            sx,
            sy,
            deadline,
        ));
        result.cards.truncate(MAX_TARGETS);
        result
    }

    fn flat_control(&self, bounds: BoxPixels) -> bool {
        let background = self
            .image
            .pixel(bounds.x + bounds.w / 2, bounds.y + 1)
            .unwrap_or([0; 4]);
        let mut same = 0;
        let mut total = 0;
        for y in (bounds.y..bounds.bottom()).step_by(2) {
            for x in (bounds.x..bounds.right()).step_by(2) {
                let p = self.image.pixel(x, y).unwrap_or([0; 4]);
                same += u32::from(p[3] >= 250 && color_distance(p, background) <= 8);
                total += 1;
            }
        }
        same * 5 >= total * 3
    }

    pub(super) fn background(&self, area: BoxPixels, deadline: Instant) -> Option<[u8; 4]> {
        let mut counts = vec![0_u32; 32768];
        let key = |p: [u8; 4]| {
            (usize::from(p[0] >> 3) << 10) | (usize::from(p[1] >> 3) << 5) | usize::from(p[2] >> 3)
        };
        for y in area.y..area.bottom() {
            if Instant::now() >= deadline {
                return None;
            }
            for x in area.x..area.right() {
                let p = self.image.pixel(x, y)?;
                if p[3] >= 250 {
                    counts[key(p)] += 1;
                }
            }
        }
        let (dominant, &count) = counts.iter().enumerate().max_by_key(|(_, n)| *n)?;
        // Without a substantial common background, segmentation is too ambiguous.
        if count < area.w * area.h / 20 {
            return None;
        }
        for y in area.y..area.bottom() {
            if Instant::now() >= deadline {
                return None;
            }
            for x in area.x..area.right() {
                let p = self.image.pixel(x, y)?;
                if p[3] >= 250 && key(p) == dominant {
                    return Some(p);
                }
            }
        }
        None
    }

    fn components(
        &self,
        area: BoxPixels,
        mask: &mut Image,
        queue: &mut Image,
        deadline: Instant,
    ) -> Option<Vec<Component>> {
        let Some(background) = self.background(area, deadline) else {
            return Some(Vec::new());
        };
        let w = self.image.width();
        let flags = mask.as_rgba_mut();
        let queue = queue.as_rgba_mut();
        flags.fill(0);
        for y in area.y..area.bottom() {
            if Instant::now() >= deadline {
                return None;
            }
            for x in area.x..area.right() {
                let p = self.image.pixel(x, y)?;
                flags[(y * w + x) as usize] =
                    u8::from(p[3] >= 250 && color_distance(p, background) >= 10);
            }
        }
        let mut result = Vec::new();
        for y in area.y..area.bottom() {
            if Instant::now() >= deadline {
                return None;
            }
            for x in area.x..area.right() {
                let index = y * w + x;
                if flags[index as usize] == 0 {
                    continue;
                }
                flags[index as usize] = 0;
                queue[..4].copy_from_slice(&index.to_ne_bytes());
                let (mut head, mut tail) = (0_usize, 1_usize);
                let mut bounds = BoxPixels { x, y, w: 1, h: 1 };
                while head < tail {
                    if head % 4096 == 0 && Instant::now() >= deadline {
                        return None;
                    }
                    let at = u32::from_ne_bytes(queue[head * 4..head * 4 + 4].try_into().ok()?);
                    head += 1;
                    let (px, py) = (at % w, at / w);
                    bounds = bounds.union(BoxPixels {
                        x: px,
                        y: py,
                        w: 1,
                        h: 1,
                    });
                    for ny in py.saturating_sub(1).max(area.y)..=(py + 1).min(area.bottom() - 1) {
                        for nx in px.saturating_sub(1).max(area.x)..=(px + 1).min(area.right() - 1)
                        {
                            let next = ny * w + nx;
                            if flags[next as usize] != 0 {
                                flags[next as usize] = 0;
                                queue[tail * 4..tail * 4 + 4].copy_from_slice(&next.to_ne_bytes());
                                tail += 1;
                            }
                        }
                    }
                }
                if result.len() >= MAX_COMPONENTS {
                    return Some(result);
                }
                result.push(Component {
                    bounds,
                    count: tail as u32,
                });
            }
        }
        Some(result)
    }

    fn is_picture(&self, b: BoxPixels, deadline: Instant) -> bool {
        let (mut colorful, mut edges, mut count) = (0_u32, 0_u32, 0_u32);
        for y in (b.y + 1..b.bottom()).step_by(2) {
            if Instant::now() >= deadline {
                return false;
            }
            for x in (b.x + 1..b.right()).step_by(2) {
                let p = self.image.pixel(x, y).unwrap_or([0; 4]);
                let range = p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap();
                colorful += u32::from(range > 35);
                edges += u32::from(
                    color_distance(p, self.image.pixel(x - 1, y).unwrap_or(p)) > 20
                        || color_distance(p, self.image.pixel(x, y - 1).unwrap_or(p)) > 20,
                );
                count += 1;
            }
        }
        colorful * 12 > count || edges * 7 > count
    }
}

/// Assign caption glyphs and blocks using the image columns, before text merging.
/// Keep text below an image separate from text to its right.
fn caption_owner(bounds: BoxPixels, media: &[BoxPixels], sx: f64, sy: f64) -> Option<CaptionOwner> {
    media
        .iter()
        .enumerate()
        .filter_map(|(index, image)| {
            let below = bounds.y >= image.bottom()
                && f64::from(bounds.bottom() - image.bottom()) * sy
                    <= (f64::from(image.h) * sy * 0.75).clamp(64., 160.)
                && bounds.x >= image.x.saturating_sub(2)
                && bounds.right() <= image.right() + 2;
            let right = bounds.x >= image.right()
                && bounds.y >= image.y.saturating_sub(2)
                && bounds.bottom() <= image.bottom() + 2;
            if !below && !right {
                return None;
            }
            // A second image between this one and the caption owns that column.
            let corridor = image.union(bounds);
            if media.iter().enumerate().any(|(other_index, other)| {
                other_index != index && corridor.overlap_fraction(*other) > 0.
            }) {
                return None;
            }
            let distance = if below {
                f64::from(bounds.y - image.bottom()) * sy
            } else {
                f64::from(bounds.x - image.right()) * sx
            };
            Some((index, below, distance))
        })
        .min_by(|a, b| a.2.total_cmp(&b.2))
        .map(|(image, below, _)| CaptionOwner { image, below })
}

fn group_text(mut glyphs: Vec<BoxPixels>, sx: f64, sy: f64, deadline: Instant) -> Vec<BoxPixels> {
    let fragments: Vec<_> = glyphs
        .iter()
        .copied()
        .filter(|b| f64::from(b.w) * sx <= 8. && f64::from(b.h) * sy <= 8.)
        .collect();
    glyphs.retain(|b| b.w * b.h >= 2 && f64::from(b.h) * sy >= 2.);
    // Join glyphs into lines before joining aligned lines into text blocks. This
    // preserves whitespace between adjacent cards instead of spanning columns.
    glyphs.sort_by_key(|b| (b.x, b.y));
    let mut lines: Vec<(BoxPixels, usize)> = Vec::new();
    for glyph in glyphs {
        if Instant::now() >= deadline {
            break;
        }
        let best = lines
            .iter_mut()
            .filter(|(line, _)| {
                let overlap = line
                    .bottom()
                    .min(glyph.bottom())
                    .saturating_sub(line.y.max(glyph.y));
                overlap * 2 >= line.h.min(glyph.h)
                    && line.h.max(glyph.h) <= line.h.min(glyph.h).max(2) * 3
                    && f64::from(glyph.x.saturating_sub(line.right())) * sx
                        <= (f64::from(line.h) * sy * 1.5).max(12.)
                    && f64::from(line.union(glyph).h) * sy <= 48.
            })
            .min_by_key(|(line, _)| line.right().abs_diff(glyph.x));
        if let Some((line, count)) = best {
            *line = line.union(glyph);
            *count += 1;
        } else {
            lines.push((glyph, 1));
        }
    }
    // A later glyph can bridge two runs that were initially on different
    // baselines (for example an accent or a thin sampled letter). The greedy
    // glyph pass grows only one run; reconcile the resulting line fragments.
    let mut merged: Vec<(BoxPixels, usize)> = Vec::new();
    for (mut line, mut count) in lines {
        if Instant::now() >= deadline {
            break;
        }
        let mut index = 0;
        while index < merged.len() {
            if Instant::now() >= deadline {
                break;
            }
            let other = merged[index].0;
            let overlap = line
                .bottom()
                .min(other.bottom())
                .saturating_sub(line.y.max(other.y));
            let gap = line
                .x
                .saturating_sub(other.right())
                .max(other.x.saturating_sub(line.right()));
            if overlap * 2 >= line.h.min(other.h)
                && line.h.max(other.h) <= line.h.min(other.h).max(2) * 3
                && f64::from(gap) * sx <= (f64::from(line.h.min(other.h)) * sy * 1.5).max(12.)
                && f64::from(line.union(other).h) * sy <= 48.
            {
                let (other, other_count) = merged.remove(index);
                line = line.union(other);
                count += other_count;
                index = 0;
            } else {
                index += 1;
            }
        }
        merged.push((line, count));
    }
    // Filter only after joining: short fragments can complete a longer label.
    let mut lines: Vec<_> = merged
        .into_iter()
        .filter_map(|(b, count)| {
            (count >= 2 && f64::from(b.w) * sx >= 24. && b.w > b.h * 2).then_some(b)
        })
        .collect();
    // Sampling can detach a thin tail or dot from its letter. Restore these
    // marks only around an established line, before forming paragraph/card
    // bounds. Use the original line so noise cannot grow a chain into the next
    // row, and do not let isolated pixels create text suggestions themselves.
    let mut recovered = Vec::new();
    for line in &lines {
        let original = *line;
        let mut complete = original;
        for part in &fragments {
            if Instant::now() >= deadline {
                break;
            }
            let gap = part
                .y
                .saturating_sub(original.bottom())
                .max(original.y.saturating_sub(part.bottom()));
            if part.x >= original.x
                && part.right() <= original.right()
                && (part.y >= original.bottom() || part.bottom() <= original.y)
                && f64::from(gap) <= (4. / sy).ceil().max(1.)
                && part.h <= original.h.div_ceil(2)
                && part.w <= original.h
            {
                complete = complete.union(*part);
            }
        }
        if complete != original {
            recovered.push((original, complete));
        }
    }
    lines.sort_by_key(|b| (b.y, b.x));
    let mut blocks: Vec<(BoxPixels, u32, Vec<BoxPixels>)> = Vec::new();
    for line in lines {
        if Instant::now() >= deadline {
            break;
        }
        if let Some((block, last_height, rows)) =
            blocks.iter_mut().rev().find(|(b, last_height, _)| {
                line.h.max(*last_height) <= line.h.min(*last_height) * 2
                    && line.y >= b.bottom()
                    && f64::from(line.y - b.bottom()) * sy
                        <= (f64::from((*last_height).min(line.h)) * sy * 1.2).max(10.)
                    && f64::from(line.x.abs_diff(b.x)) * sx <= 32.
                    && f64::from(b.union(line).h) * sy <= 200.
            })
        {
            *block = block.union(line);
            *last_height = line.h;
            rows.push(line);
        } else {
            blocks.push((line, line.h, vec![line]));
        }
    }
    // Numeric tables and command output contain spaces wider than ordinary word
    // gaps. Require repeated row alignment before joining neighboring columns;
    // a single nearby label or a distant pane must not bridge unrelated text.
    // Limit these unions to compact groups, preserving tall editor columns.
    let mut i = 0;
    while i < blocks.len() && Instant::now() < deadline {
        let mut j = i + 1;
        while j < blocks.len() && Instant::now() < deadline {
            if blocks[i].0.contains(blocks[j].0)
                || (f64::from(blocks[i].0.union(blocks[j].0).h) * sy <= 96.
                    && aligned_text_columns(&blocks[i].2, &blocks[j].2, sx, sy, deadline))
            {
                let (bounds, _, rows) = blocks.remove(j);
                blocks[i].0 = blocks[i].0.union(bounds);
                blocks[i].2.extend(rows);
                // The combined column can now connect to an earlier candidate.
                j = i + 1;
            } else {
                j += 1;
            }
        }
        i += 1;
    }
    blocks
        .into_iter()
        .map(|(mut block, _, _)| {
            // Keep baseline/line-height grouping independent of tiny marks;
            // recovering a dot must not split an existing paragraph.
            let original = block;
            for (line, complete) in &recovered {
                if Instant::now() >= deadline {
                    break;
                }
                if original.contains(*line) {
                    block = block.union(*complete);
                }
            }
            block
        })
        .collect()
}

fn aligned_text_columns(
    a: &[BoxPixels],
    b: &[BoxPixels],
    sx: f64,
    sy: f64,
    deadline: Instant,
) -> bool {
    let mut first_row: Option<BoxPixels> = None;
    for left in a {
        for right in b {
            if Instant::now() >= deadline {
                return false;
            }
            let height = left.h.min(right.h);
            let gap = left
                .x
                .saturating_sub(right.right())
                .max(right.x.saturating_sub(left.right()));
            if left.y.abs_diff(right.y) > (3. / sy).ceil() as u32
                || left.bottom().abs_diff(right.bottom()) > (4. / sy).ceil() as u32
                || f64::from(gap) * sx > (f64::from(height) * sy * 8.).min(96.)
            {
                continue;
            }
            if let Some(first) = first_row {
                let row_distance = left.y.abs_diff(first.y);
                if row_distance >= height
                    && f64::from(row_distance) * sy <= f64::from(height) * sy * 3.
                {
                    return true;
                }
            } else {
                first_row = Some(*left);
            }
        }
    }
    false
}

impl BoxPixels {
    pub(super) fn right(self) -> u32 {
        self.x + self.w
    }
    pub(super) fn bottom(self) -> u32 {
        self.y + self.h
    }
    pub(super) fn union(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }
    fn contains(self, other: Self) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.right() >= other.right()
            && self.bottom() >= other.bottom()
    }
    pub(super) fn overlap_fraction(self, other: Self) -> f64 {
        let w = self
            .right()
            .min(other.right())
            .saturating_sub(self.x.max(other.x));
        let h = self
            .bottom()
            .min(other.bottom())
            .saturating_sub(self.y.max(other.y));
        f64::from(w * h) / f64::from(other.w * other.h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn column_grouping_requires_two_nearby_aligned_rows() {
        let rows = |x, y| {
            [
                BoxPixels {
                    x,
                    y,
                    w: 100,
                    h: 10,
                },
                BoxPixels {
                    x,
                    y: y + 18,
                    w: 100,
                    h: 10,
                },
            ]
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        let left = rows(0, 0);
        let right = rows(164, 0);
        assert!(aligned_text_columns(&left, &right, 1., 1., deadline));
        assert!(!aligned_text_columns(&left[..1], &right, 1., 1., deadline));
        assert!(!aligned_text_columns(
            &left,
            &rows(164, 8),
            1.,
            1.,
            deadline
        ));
        assert!(!aligned_text_columns(
            &left,
            &rows(240, 0),
            1.,
            1.,
            deadline
        ));
        assert!(!aligned_text_columns(&left, &right, 1., 1., Instant::now()));
    }

    #[test]
    fn recovering_a_dot_keeps_existing_paragraph_lines_together() {
        let mut boxes = Vec::new();
        for i in 0..8 {
            for (y, h) in [(10, 3), (15, 2)] {
                boxes.push(BoxPixels {
                    x: 10 + i * 4,
                    y,
                    w: 2,
                    h,
                });
            }
        }
        boxes.push(BoxPixels {
            x: 14,
            y: 8,
            w: 1,
            h: 1,
        });
        let text = group_text(
            boxes,
            4.,
            4.,
            Instant::now() + std::time::Duration::from_secs(1),
        );
        assert_eq!(
            text,
            vec![BoxPixels {
                x: 10,
                y: 8,
                w: 30,
                h: 9
            }]
        );
    }

    #[test]
    fn detached_descenders_and_dots_extend_text_without_chaining_into_noise() {
        let mut boxes: Vec<_> = (0..8)
            .map(|i| BoxPixels {
                x: 10 + i * 4,
                y: 10,
                w: 2,
                h: 3,
            })
            .collect();
        // Single-pixel tails below the baseline and a dot above an i.
        boxes.extend([
            BoxPixels {
                x: 14,
                y: 14,
                w: 1,
                h: 1,
            },
            BoxPixels {
                x: 22,
                y: 14,
                w: 1,
                h: 1,
            },
            BoxPixels {
                x: 30,
                y: 8,
                w: 1,
                h: 1,
            },
            // Not part of this line: beyond its x bounds or another gap away.
            BoxPixels {
                x: 50,
                y: 14,
                w: 1,
                h: 1,
            },
            BoxPixels {
                x: 22,
                y: 16,
                w: 1,
                h: 1,
            },
        ]);
        let text = group_text(
            boxes,
            4.,
            4.,
            Instant::now() + std::time::Duration::from_secs(1),
        );
        assert_eq!(
            text,
            vec![BoxPixels {
                x: 10,
                y: 8,
                w: 30,
                h: 7
            }]
        );
    }

    #[test]
    fn late_bridging_glyph_reunites_sampled_title_fragments() {
        let boxes = vec![
            BoxPixels {
                x: 0,
                y: 2,
                w: 38,
                h: 7,
            },
            BoxPixels {
                x: 40,
                y: 2,
                w: 38,
                h: 7,
            },
            BoxPixels {
                x: 80,
                y: 0,
                w: 12,
                h: 3,
            },
            BoxPixels {
                x: 94,
                y: 0,
                w: 12,
                h: 3,
            },
            BoxPixels {
                x: 108,
                y: 0,
                w: 20,
                h: 9,
            },
        ];
        let text = group_text(
            boxes,
            1.,
            1.,
            Instant::now() + std::time::Duration::from_secs(1),
        );
        assert_eq!(
            text,
            vec![BoxPixels {
                x: 0,
                y: 0,
                w: 128,
                h: 9
            }]
        );
    }

    #[test]
    fn short_terminal_fragment_is_kept_when_joining_a_label() {
        let text = group_text(
            vec![
                BoxPixels {
                    x: 0,
                    y: 2,
                    w: 30,
                    h: 7,
                },
                BoxPixels {
                    x: 32,
                    y: 2,
                    w: 30,
                    h: 7,
                },
                BoxPixels {
                    x: 64,
                    y: 0,
                    w: 3,
                    h: 3,
                },
                BoxPixels {
                    x: 69,
                    y: 0,
                    w: 3,
                    h: 9,
                },
            ],
            1.,
            1.,
            Instant::now() + std::time::Duration::from_secs(1),
        );
        assert_eq!(
            text,
            vec![BoxPixels {
                x: 0,
                y: 0,
                w: 72,
                h: 9
            }]
        );
    }

    #[test]
    fn compact_two_word_labels_survive_connected_glyphs() {
        let boxes = vec![
            BoxPixels {
                x: 27,
                y: 17,
                w: 9,
                h: 7,
            },
            BoxPixels {
                x: 38,
                y: 17,
                w: 20,
                h: 7,
            },
        ];
        let text = group_text(
            boxes,
            1.5,
            1.5,
            Instant::now() + std::time::Duration::from_secs(1),
        );
        assert_eq!(
            text,
            vec![BoxPixels {
                x: 27,
                y: 17,
                w: 31,
                h: 7
            }]
        );
    }
}
