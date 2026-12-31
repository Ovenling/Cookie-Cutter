//! Route AT-SPI events to the window thread without polling while idle.
use egui::accesskit::{
    ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate,
};
use std::{
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    sync::mpsc,
};

enum Event {
    Active(bool),
    Action(ActionRequest),
}
#[derive(Clone)]
struct Sender(mpsc::Sender<Event>, std::sync::Arc<UnixStream>);
impl Sender {
    fn send(&self, event: Event) {
        if self.0.send(event).is_ok() {
            // A full non-blocking socket already wakes poll.
            let _ = self.1.as_ref().write(&[1]);
        }
    }
}
impl ActivationHandler for Sender {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.send(Event::Active(true));
        None
    }
}
impl ActionHandler for Sender {
    fn do_action(&mut self, request: ActionRequest) {
        self.send(Event::Action(request));
    }
}
impl DeactivationHandler for Sender {
    fn deactivate_accessibility(&mut self) {
        self.send(Event::Active(false));
    }
}
pub(super) struct Bridge {
    pub(super) wake: UnixStream,
    rx: mpsc::Receiver<Event>,
    adapter: accesskit_unix::Adapter,
    focused: bool,
}
impl Bridge {
    pub(super) fn new() -> io::Result<Self> {
        let (wake, writer) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        let (tx, rx) = mpsc::channel();
        let handler = Sender(tx, std::sync::Arc::new(writer));
        let adapter = accesskit_unix::Adapter::new(handler.clone(), handler.clone(), handler);
        Ok(Self {
            wake,
            rx,
            adapter,
            focused: false,
        })
    }
    pub(super) fn drain(&mut self, app: &mut super::App) {
        let _ = self.wake.read(&mut [0; 256]);
        if self.focused != app.focused {
            self.focused = app.focused;
            self.adapter.update_window_focus_state(self.focused);
        }
        for event in self.rx.try_iter() {
            match event {
                Event::Active(true) => app.context.enable_accesskit(),
                Event::Active(false) => app.context.disable_accesskit(),
                Event::Action(request) => app
                    .events
                    .push(egui::Event::AccessKitActionRequest(request)),
            }
            app.dirty = true;
        }
    }
    pub(super) fn publish(&mut self, output: &mut egui::FullOutput) {
        if let Some(tree) = output.platform_output.accesskit_update.take() {
            self.adapter.update_if_active(|| tree);
        }
    }
}
