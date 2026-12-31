//! Scratch for wide pixelation rows. Entries never survive an effect render.
use egui::Color32;

const MAXIMUM_CACHE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
struct Entry {
    x: i64,
    color: Color32,
}

pub(super) struct RowCache {
    entries: Vec<Entry>,
    limit: usize,
    row: Option<i64>,
    cursor: usize,
    last: Option<Entry>,
}

impl RowCache {
    pub(super) fn for_effect(size: [u32; 2], projected_block: f64) -> Option<Self> {
        // The existing stack cache is sufficient for narrow rows. A block no
        // taller than one pixel cannot reuse an average across image scanlines.
        if size[1] < 2 || !projected_block.is_finite() || projected_block <= 1. {
            return None;
        }
        let estimated_columns = (f64::from(size[0]) / projected_block).ceil() as usize + 1;
        if estimated_columns <= 128 {
            return None;
        }
        let pixels = usize::try_from(u64::from(size[0]) * u64::from(size[1])).ok()?;
        let pixel_bytes = pixels.checked_mul(size_of::<Color32>())?;
        // This scratch is also bounded by the no-halo copy we no longer make,
        // so the existing conservative effect scratch reservation still covers it.
        let limit = estimated_columns
            .min(size[0] as usize)
            .min(MAXIMUM_CACHE_BYTES.min(pixel_bytes) / size_of::<Entry>());
        if limit == 0 {
            return None;
        }
        let mut entries = Vec::new();
        entries.try_reserve_exact(limit).ok()?;
        Some(Self {
            entries,
            limit,
            row: None,
            cursor: 0,
            last: None,
        })
    }

    pub(super) fn begin_scanline(&mut self) {
        self.cursor = 0;
        self.last = None;
    }

    pub(super) fn color(&mut self, x: i64, y: i64, calculate: impl FnOnce() -> Color32) -> Color32 {
        if self.row != Some(y) {
            self.entries.clear();
            self.row = Some(y);
            self.cursor = 0;
            self.last = None;
        }
        if let Some(last) = self.last.filter(|entry| entry.x == x) {
            return last.color;
        }
        let color = if let Some(entry) = self.entries.get(self.cursor).filter(|entry| entry.x == x)
        {
            entry.color
        } else {
            let color = calculate();
            let entry = Entry { x, color };
            if self.cursor < self.entries.len() {
                self.entries[self.cursor] = entry;
            } else if self.cursor < self.limit {
                self.entries.push(entry);
            }
            color
        };
        self.cursor += 1;
        self.last = Some(Entry { x, color });
        color
    }

    #[cfg(test)]
    pub(super) fn capacity_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Entry>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_is_bounded_and_leaves_fitting_or_single_pixel_blocks_on_the_stack_path() {
        for (size, block) in [
            ([3840, 2160], 64.),
            ([3840, 2160], 1.),
            ([512, 256], 12.),
            ([16384, 1], 2.),
        ] {
            assert!(RowCache::for_effect(size, block).is_none());
        }
        for size in [[3840, 2160], [20000, 2], [u32::MAX, 2]] {
            let cache = RowCache::for_effect(size, 2.).unwrap();
            assert!(cache.capacity_bytes() <= MAXIMUM_CACHE_BYTES);
            assert!(cache.capacity_bytes() as u64 <= u64::from(size[0]) * u64::from(size[1]) * 4);
        }
    }

    #[test]
    fn actual_keys_row_changes_and_uncached_overflow_preserve_each_color() {
        let mut cache = RowCache::for_effect([20000, 2], 2.).unwrap();
        let retained = cache.limit;
        let color = |x: i64, y: i64| Color32::from_rgb(x as u8, (x >> 8) as u8, y as u8);
        let mut calls = 0;
        for _ in 0..2 {
            cache.begin_scanline();
            for x in 0..8192 {
                for _ in 0..3 {
                    assert_eq!(
                        cache.color(x, -3, || {
                            calls += 1;
                            color(x, -3)
                        }),
                        color(x, -3)
                    );
                }
            }
        }
        assert_eq!(calls, 8192 * 2 - retained);
        cache.begin_scanline();
        assert_eq!(cache.color(7, -3, || color(7, -3)), color(7, -3));
        cache.begin_scanline();
        assert_eq!(cache.color(7, 4, || color(7, 4)), color(7, 4));
    }
}
