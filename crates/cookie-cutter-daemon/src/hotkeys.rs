//! Global Capture belongs to the session daemon. Wayland callbacks only wake
//! its owner. The ordinary capture path enforces lock, sleep and busy checks.
use cookie_cutter_core::{Config, EventNotifier};
use ovenling_hotkeys::{Event, Listener};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver},
};

#[derive(Debug, Default)]
pub(crate) struct Hotkeys {
    source: Option<Source>,
    pub(crate) count: usize,
    pub(crate) error: Option<String>,
    // A failed replacement can be retried on explicit reload. In contrast,
    // the compositor must not be asked for a withdrawn key automatically.
    pub(crate) retry_on_reload: bool,
}

#[derive(Debug)]
struct Source {
    listener: Listener,
    pressed: Arc<AtomicBool>,
    failures: Receiver<Event>,
}

impl Source {
    fn start(wake: EventNotifier) -> Result<Self, String> {
        let pressed = Arc::new(AtomicBool::new(false));
        let pending = pressed.clone();
        let (tx, failures) = mpsc::channel();
        let listener = Listener::start(cookie_cutter_ipc::APP_RUNTIME_DIR, move |event| {
            match event {
                Event::Pressed(_) => pending.store(true, Ordering::Release),
                Event::Released(_) => return,
                Event::Revoked(..) | Event::Disconnected(_) => {
                    let _ = tx.send(event);
                }
            }
            wake.notify();
        })?;
        Ok(Self {
            listener,
            pressed,
            failures,
        })
    }
}

impl Hotkeys {
    pub(crate) fn apply(&mut self, config: &Config, wake: &EventNotifier) -> Result<(), String> {
        let bindings = config.capture_hotkeys();
        if bindings.is_empty() {
            *self = Self::default();
            return Ok(());
        }
        let result = if let Some(source) = &mut self.source {
            source.listener.set(&bindings)
        } else {
            Source::start(wake.clone()).and_then(|mut source| {
                source.listener.set(&bindings)?;
                self.source = Some(source);
                Ok(())
            })
        };
        self.error = result.as_ref().err().cloned();
        self.retry_on_reload = result.is_err();
        if result.is_ok() {
            self.count = bindings.len();
        }
        result
    }

    pub(crate) fn take_press(&mut self) -> bool {
        let Some(source) = &self.source else {
            return false;
        };
        for failure in source.failures.try_iter() {
            match failure {
                Event::Revoked(_, reason) => {
                    self.retry_on_reload = false;
                    self.count = self.count.saturating_sub(1);
                    self.error = Some(format!("Capture shortcut revoked: {reason}"));
                }
                Event::Disconnected(reason) => {
                    self.retry_on_reload = true;
                    self.count = 0;
                    self.source = None;
                    self.error = Some(reason);
                    return false;
                }
                _ => unreachable!(),
            }
        }
        source.pressed.swap(false, Ordering::AcqRel) && self.count > 0
    }
}
