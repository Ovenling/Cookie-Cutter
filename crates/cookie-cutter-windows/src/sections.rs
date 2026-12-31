//! The Windows capture is one immutable virtual desktop. Give the shared
//! detector a separate sampling area for each real monitor, excluding gaps.
use crate::Bounds;
use cookie_cutter_core::{Config, ImageMemoryBudget, ImageMemoryReservation, config::LimitsConfig};
use cookie_cutter_editor_protocol::RegionTarget;
use cookie_cutter_render::CapturedOutput;
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

#[path = "../../cookie-cutter-daemon/src/window_targets/visual/mod.rs"]
mod visual;
use visual::Sections;

struct Window {
    bounds: Bounds,
    hits: Vec<Bounds>,
    sections: Sections,
}

pub struct Targets {
    windows: Vec<Window>,
    include_windows: bool,
    updates: Option<Receiver<(usize, Sections)>>,
    current: Vec<RegionTarget>,
}

impl Targets {
    pub fn new(bounds: Vec<Bounds>, monitors: &[Bounds], config: &Config) -> Self {
        let windows = bounds
            .into_iter()
            .filter_map(|rect| {
                let hits: Vec<_> = monitors
                    .iter()
                    .filter_map(|m| rect.intersection(*m))
                    .collect();
                let bounds = hits.iter().copied().reduce(Bounds::union_bounds)?;
                Some(Window {
                    bounds,
                    hits,
                    sections: Sections::default(),
                })
            })
            .collect();
        let mut targets = Self {
            windows,
            include_windows: config.capture.easy_window_selection,
            updates: None,
            current: Vec::new(),
        };
        targets.rebuild(monitors);
        targets
    }

    pub fn current(&self) -> &[RegionTarget] {
        &self.current
    }

    fn rebuild(&mut self, monitors: &[Bounds]) {
        self.current.clear();
        for window in &self.windows {
            visual::append_targets(
                &mut self.current,
                window.bounds,
                &window.hits,
                Some(&window.sections),
                self.include_windows,
            );
        }
        // The shared hover code sees a single canvas. Supply the same
        // monitor fallback used by the controller for clicks and Alt.
        if monitors.len() > 1 {
            self.current
                .extend(monitors.iter().map(|&bounds| RegionTarget {
                    bounds,
                    hit_bounds: bounds,
                    section: false,
                    sibling_group: None,
                }));
        }
    }

    /// Start only after the first frame. Failure to create the optional
    /// worker leaves the initial window targets usable.
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        capture: &Arc<CapturedOutput>,
        monitors: &[Bounds],
        budget: &ImageMemoryBudget,
        lease: &ImageMemoryReservation,
        limits: &LimitsConfig,
    ) {
        if self.windows.is_empty() {
            return;
        }
        let windows: Vec<_> = self
            .windows
            .iter()
            .take(limits.maximum_easy_section_selection_windows)
            .map(|w| w.bounds)
            .enumerate()
            .collect();
        let frame = Arc::clone(capture);
        let lease = lease.clone();
        let monitors = monitors.to_vec();
        let budget = budget.clone();
        let limits = limits.clone();
        let ctx = ctx.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("cookie-cutter-sections".into())
            .spawn(move || {
                // Retain the original allocation's accounting for as long as the
                // worker can read the frame. Only geometry crosses the channel.
                let _lease = lease;
                let deadline = Instant::now()
                    + Duration::from_millis(limits.easy_section_selection_timeout_ms.into());
                let displays: Vec<_> = monitors
                    .into_iter()
                    .map(|bounds| (frame.as_ref(), bounds))
                    .collect();
                visual::analyze(
                    windows,
                    &displays,
                    &budget,
                    deadline,
                    &limits,
                    |index, batch| {
                        if tx.send((index, batch)).is_err() {
                            return false;
                        }
                        ctx.request_repaint();
                        true
                    },
                );
            });
        if worker.is_ok() {
            self.updates = Some(rx);
        }
    }

    /// Drain complete batches without waiting for the remaining windows.
    pub fn update(&mut self, monitors: &[Bounds]) -> bool {
        let Some(rx) = self.updates.as_ref() else {
            return false;
        };
        let mut changed = false;
        loop {
            match rx.try_recv() {
                Ok((index, batch)) => {
                    let sections = &mut self.windows[index].sections;
                    sections.bounds.extend(batch.bounds);
                    sections.sibling_groups.extend(batch.sibling_groups);
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.updates = None;
                    break;
                }
            }
        }
        if changed {
            self.rebuild(monitors);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::Point;
    use cookie_cutter_editor_protocol::region_target_at_with_sections;

    fn rect(x: f64, width: f64) -> Bounds {
        Bounds::from_xywh(x, 0., width, 480.).unwrap()
    }

    #[test]
    fn incremental_sections_preserve_alt_monitor_clipping_and_front_to_back_order() {
        let monitors = [rect(-640., 640.), rect(40., 640.)];
        let front = rect(-120., 280.);
        let back = rect(-700., 1500.);
        let mut targets = Targets::new(vec![front, back], &monitors, &Config::default());
        let point = Point::new(-60., 150.);
        let hit = |targets: &Targets, sections| {
            region_target_at_with_sections(targets.current(), &monitors, point, sections)
        };
        assert_eq!(hit(&targets, true), Some(front));
        let (tx, rx) = mpsc::channel();
        targets.updates = Some(rx);
        assert!(!targets.update(&monitors));
        // An earlier result from a back window can never cover the front one.
        tx.send((
            1,
            Sections {
                bounds: vec![rect(-130., 100.)],
                ..Default::default()
            },
        ))
        .unwrap();
        assert!(targets.update(&monitors));
        assert_eq!(hit(&targets, true), Some(front));
        let pane = rect(-120., 120.);
        tx.send((
            0,
            Sections {
                bounds: vec![pane],
                ..Default::default()
            },
        ))
        .unwrap();
        drop(tx);
        assert!(targets.update(&monitors));
        assert_eq!(hit(&targets, true), Some(pane));
        assert_eq!(hit(&targets, false), Some(front));
        assert!(targets.updates.is_none());
        assert!(
            !targets
                .current()
                .iter()
                .any(|t| t.hit_bounds.contains(Point::new(12., 150.)))
        );
    }

    #[test]
    fn sections_only_falls_back_to_the_actual_monitor_when_bypassed() {
        let mut config = Config::default();
        config.capture.easy_window_selection = false;
        let monitors = [rect(-640., 640.), rect(0., 640.)];
        let mut targets = Targets::new(vec![rect(-500., 400.)], &monitors, &config);
        let (tx, rx) = mpsc::channel();
        targets.updates = Some(rx);
        let pane = rect(-500., 150.);
        tx.send((
            0,
            Sections {
                bounds: vec![pane],
                ..Default::default()
            },
        ))
        .unwrap();
        assert!(targets.update(&monitors));
        let pos = Point::new(-400., 100.);
        let desktop = [rect(-640., 1280.)];
        assert_eq!(
            region_target_at_with_sections(targets.current(), &desktop, pos, true),
            Some(pane)
        );
        assert_eq!(
            region_target_at_with_sections(targets.current(), &desktop, pos, false),
            Some(monitors[0])
        );
    }
}
