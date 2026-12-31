//! Shared winit host with Direct3D 12 presentation and a software fallback.
use crate::gpu::{Frame, Gpu};
use crate::painter::SoftwarePainter;
use egui::{ViewportCommand, ViewportId};
use egui_winit::State;
use std::{error::Error, num::NonZeroU32, sync::Arc, time::Instant};
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{KeyEvent, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::ModifiersState,
    window::{Window, WindowId, WindowLevel},
};

type Failure = Box<dyn Error>;

pub trait Ui {
    fn draw(&mut self, ctx: &egui::Context, gpu: Option<&mut Gpu>) -> Result<(), Failure>;
    fn image_side(&self) -> u32 {
        0
    }
    fn close_requested(&mut self) -> bool {
        true
    }
    fn input(&mut self, _: &egui::Context, _: &mut egui::RawInput) {}
    /// Allow a shortcut recorder to handle keys egui cannot represent.
    fn record_key(&mut self, _: &KeyEvent, _: ModifiersState) -> bool {
        false
    }
    fn background(&mut self, buf: &mut [u32], _: [usize; 2]) {
        buf.fill(0x232526);
    }
    fn commit(&mut self, _: &egui::Context) -> Result<(), Failure> {
        Ok(())
    }
    fn presented(&mut self) -> Result<(), Failure> {
        Ok(())
    }
    fn display_changed(&self) -> bool {
        false
    }
}

pub fn keysym(key: egui::Key) -> Option<u32> {
    use egui::Key::*;
    let name = match key {
        ArrowDown => "Down",
        ArrowUp => "Up",
        ArrowLeft => "Left",
        ArrowRight => "Right",
        Plus => return Some('+' as u32),
        Minus => "-",
        Equals => "=",
        Comma => ",",
        Period => ".",
        Backtick => "\u{60}",
        OpenBracket => "[",
        CloseBracket => "]",
        Backslash => "\\",
        Slash => "/",
        Semicolon => ";",
        Quote => "'",
        _ => key.name(),
    };
    name.parse::<cookie_cutter_core::shortcuts::KeyChord>()
        .ok()
        .map(|k| k.keysym)
}

struct Desktop {
    input: State,
    modifiers: ModifiersState,
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    gpu: Option<Gpu>,
    window: Arc<Window>,
    painter: SoftwarePainter,
    first: bool,
    profile: bool,
}

enum Wake {
    Repaint(Instant),
    Accessibility(egui_winit::accesskit_winit::Event),
}
impl From<egui_winit::accesskit_winit::Event> for Wake {
    fn from(event: egui_winit::accesskit_winit::Event) -> Self {
        Self::Accessibility(event)
    }
}
struct Host {
    title: String,
    context: egui::Context,
    ui: Box<dyn Ui>,
    bounds: Option<[i32; 4]>,
    desktop: Option<Desktop>,
    proxy: EventLoopProxy<Wake>,
    deadline: Option<Instant>,
    failure: Option<Failure>,
}
impl Host {
    fn open(&mut self, events: &ActiveEventLoop) -> Result<(), Failure> {
        let mut options = Window::default_attributes()
            .with_title(&self.title)
            .with_visible(false);
        if let Some([x, y, w, h]) = self.bounds {
            options = options
                .with_decorations(false)
                .with_resizable(false)
                .with_position(PhysicalPosition::new(x, y))
                .with_inner_size(PhysicalSize::new(w as u32, h as u32))
                .with_window_level(WindowLevel::AlwaysOnTop);
        } else {
            use winit::platform::windows::IconExtWindows;
            options = options
                .with_window_icon(winit::window::Icon::from_resource(1, None).ok())
                .with_inner_size(
                    ovenling_ui::saved_size("Cookie Cutter")
                        .map_or(LogicalSize::new(1160., 684.), |s| {
                            LogicalSize::new(f64::from(s.x), f64::from(s.y))
                        }),
                )
                .with_min_inner_size(LogicalSize::new(720., 520.));
        }
        let window = Arc::new(events.create_window(options)?);
        if let Some([x, y, w, h]) = self.bounds {
            window.set_outer_position(PhysicalPosition::new(x, y));
            let _ = window.request_inner_size(PhysicalSize::new(w as u32, h as u32));
        } else if let Some(m) = window.current_monitor() {
            let extent = m.size();
            let origin = m.position();
            let frame = window.outer_size();
            let inner = window.inner_size();
            let margin = (48. * m.scale_factor()) as u32;
            let width = inner.width.min(
                extent
                    .width
                    .saturating_sub(margin + frame.width - inner.width)
                    .max(1),
            );
            let height = inner.height.min(
                extent
                    .height
                    .saturating_sub(margin + frame.height - inner.height)
                    .max(1),
            );
            let _ = window.request_inner_size(PhysicalSize::new(width, height));
            let size = window.outer_size();
            window.set_outer_position(PhysicalPosition::new(
                origin.x + (extent.width.saturating_sub(size.width) / 2) as i32,
                origin.y + (extent.height.saturating_sub(size.height) / 2) as i32,
            ));
        }
        let gpu = Gpu::open(&self.context, &window, self.ui.image_side());
        let mut input = State::new(
            self.context.clone(),
            ViewportId::ROOT,
            events,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(8192),
        );
        if self.bounds.is_none() {
            input.init_accesskit(events, &window, self.proxy.clone());
        }
        let proxy = self.proxy.clone();
        self.context.set_request_repaint_callback(move |req| {
            if let Some(at) = Instant::now().checked_add(req.delay) {
                let _ = proxy.send_event(Wake::Repaint(at));
            }
        });
        self.context
            .options_mut(|options| options.zoom_with_keyboard = false);
        window.set_visible(true);
        window.focus_window();
        window.request_redraw();
        self.desktop = Some(Desktop {
            modifiers: ModifiersState::empty(),
            input,
            gpu,
            surface: None,
            window,
            painter: SoftwarePainter::default(),
            first: true,
            profile: std::env::var_os("COOKIE_CUTTER_FRAME_PROFILE").is_some(),
        });
        Ok(())
    }

    fn draw(&mut self, events: &ActiveEventLoop) -> Result<(), Failure> {
        let d = self.desktop.as_mut().expect("window");
        let start = d.profile.then(Instant::now);
        if self.ui.display_changed() {
            events.exit();
            return Ok(());
        }
        // Moving a borderless HWND onto a different-DPI monitor can also
        // move its origin. Re-anchor the overlay after the native DPI event.
        if let Some([x, y, w, h]) = self.bounds {
            let origin = PhysicalPosition::new(x, y);
            if d.window.outer_position().is_ok_and(|pos| pos != origin) {
                d.window.set_outer_position(origin);
            }
            let physical = PhysicalSize::new(w as u32, h as u32);
            if d.window.inner_size() != physical && !d.window.is_minimized().unwrap_or(false) {
                let _ = d.window.request_inner_size(physical);
            }
        }
        let size = d.window.inner_size();
        let Some((w, h)) = NonZeroU32::new(size.width).zip(NonZeroU32::new(size.height)) else {
            return Ok(());
        };
        let vp = d
            .input
            .egui_input_mut()
            .viewports
            .entry(ViewportId::ROOT)
            .or_default();
        egui_winit::update_viewport_info(vp, &self.context, &d.window, false);
        let mut input = d.input.take_egui_input(&d.window);
        self.ui.input(&self.context, &mut input);
        let mut result = Ok(());
        let frame = self.context.run(input, |ctx| {
            result = self.ui.draw(ctx, d.gpu.as_mut());
        });
        result?;
        self.ui.commit(&self.context)?;
        d.input
            .handle_platform_output(&d.window, frame.platform_output);
        if let Some(root) = frame.viewport_output.get(&ViewportId::ROOT) {
            for cmd in &root.commands {
                match cmd {
                    ViewportCommand::Close => {
                        events.exit();
                        return Ok(());
                    }
                    ViewportCommand::Title(name) => d.window.set_title(name),
                    ViewportCommand::Minimized(value) => d.window.set_minimized(*value),
                    ViewportCommand::Maximized(value) => d.window.set_maximized(*value),
                    ViewportCommand::StartDrag => {
                        let _ = d.window.drag_window();
                    }
                    _ => {}
                }
            }
        }
        let primitives = self
            .context
            .tessellate(frame.shapes, frame.pixels_per_point);
        let ready = d.profile.then(Instant::now);
        if let Some(gpu) = &mut d.gpu {
            d.painter.remember(&frame.textures_delta)?;
            match gpu.paint(
                w,
                h,
                frame.pixels_per_point,
                &primitives,
                &frame.textures_delta,
            ) {
                Frame::Presented => {}
                Frame::Retry => {
                    d.window.request_redraw();
                    return Ok(());
                }
                Frame::Fallback => {
                    d.gpu = None;
                    d.window.request_redraw();
                    return Ok(());
                }
            }
        } else {
            if d.surface.is_none() {
                let target = softbuffer::Context::new(d.window.clone())?;
                d.surface = Some(softbuffer::Surface::new(&target, d.window.clone())?);
                if std::env::var_os("COOKIE_CUTTER_RENDERER").is_some() {
                    eprintln!("Cookie Cutter renderer: CPU");
                }
            }
            let surface = d.surface.as_mut().unwrap();
            surface.resize(w, h)?;
            let mut buffer = surface.buffer_mut()?;
            let size = [w.get() as usize, h.get() as usize];
            self.ui.background(&mut buffer, size);
            d.painter.paint(
                bytemuck::cast_slice_mut(&mut buffer),
                size,
                frame.pixels_per_point,
                &primitives,
                &frame.textures_delta,
            )?;
            buffer.present()?;
        }
        if let (Some(start), Some(ready)) = (start, ready) {
            let end = Instant::now();
            let renderer = match d.gpu.as_ref() {
                Some(gpu) if gpu.copied => "DX12-copy",
                Some(_) => "DX12",
                None => "CPU",
            };
            eprintln!(
                "FRAME {renderer} {w}x{h} update={:.3} present={:.3} total={:.3} ms",
                (ready - start).as_secs_f64() * 1000.,
                (end - ready).as_secs_f64() * 1000.,
                (end - start).as_secs_f64() * 1000.,
            );
        }
        if d.first {
            self.ui.presented()?;
            d.first = false;
        }
        Ok(())
    }
}
impl ApplicationHandler<Wake> for Host {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.desktop.is_none()
            && let Err(e) = self.open(events)
        {
            self.failure = Some(e);
            events.exit();
        }
    }
    fn window_event(&mut self, events: &ActiveEventLoop, id: WindowId, mut event: WindowEvent) {
        let Some(d) = self.desktop.as_mut().filter(|d| d.window.id() == id) else {
            return;
        };
        if let Some([_, _, w, h]) = self.bounds
            && let WindowEvent::ScaleFactorChanged {
                inner_size_writer, ..
            } = &mut event
        {
            // Winit normally keeps the logical extent, which would resize
            // the virtual-desktop-sized overlay by the monitor DPI ratio.
            let _ = inner_size_writer.request_inner_size(PhysicalSize::new(w as u32, h as u32));
            d.window.request_redraw();
        }
        match event {
            WindowEvent::RedrawRequested => {
                self.deadline = None;
                if let Err(e) = self.draw(events) {
                    self.failure = Some(e);
                    events.exit();
                }
            }
            WindowEvent::Destroyed => events.exit(),
            WindowEvent::CloseRequested => {
                if self.ui.close_requested() {
                    events.exit()
                } else {
                    d.window.request_redraw()
                }
            }
            _ => {
                match &event {
                    WindowEvent::ModifiersChanged(modifiers) => d.modifiers = modifiers.state(),
                    WindowEvent::Focused(false) => d.modifiers = ModifiersState::empty(),
                    WindowEvent::KeyboardInput {
                        event: key,
                        is_synthetic: false,
                        ..
                    } if self.ui.record_key(key, d.modifiers) => {
                        d.window.request_redraw();
                        return;
                    }
                    _ => {}
                }
                if d.input.on_window_event(&d.window, &event).repaint {
                    d.window.request_redraw()
                }
            }
        }
    }
    fn user_event(&mut self, _: &ActiveEventLoop, event: Wake) {
        use egui_winit::accesskit_winit::WindowEvent as A11y;
        match event {
            Wake::Repaint(t) => self.deadline = Some(self.deadline.map_or(t, |at| t.min(at))),
            Wake::Accessibility(event) => {
                let Some(d) = self
                    .desktop
                    .as_mut()
                    .filter(|d| d.window.id() == event.window_id)
                else {
                    return;
                };
                match event.window_event {
                    A11y::InitialTreeRequested => self.context.enable_accesskit(),
                    A11y::ActionRequested(request) => d.input.on_accesskit_action_request(request),
                    A11y::AccessibilityDeactivated => self.context.disable_accesskit(),
                }
                d.window.request_redraw();
            }
        }
    }
    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        events.set_control_flow(ControlFlow::Wait);
        if let (Some(d), Some(t)) = (&self.desktop, self.deadline) {
            if t <= Instant::now() {
                self.deadline = None;
                d.window.request_redraw();
            } else {
                events.set_control_flow(ControlFlow::WaitUntil(t))
            }
        }
    }
}
pub fn run(
    title: &str,
    ctx: egui::Context,
    ui: impl Ui + 'static,
    bounds: Option<[i32; 4]>,
) -> Result<(), Failure> {
    let events = EventLoop::<Wake>::with_user_event().build()?;
    let mut app = Host {
        title: title.into(),
        context: ctx,
        ui: Box::new(ui),
        bounds,
        desktop: None,
        proxy: events.create_proxy(),
        deadline: None,
        failure: None,
    };
    events.run_app(&mut app)?;
    app.failure.map_or(Ok(()), Err)
}
