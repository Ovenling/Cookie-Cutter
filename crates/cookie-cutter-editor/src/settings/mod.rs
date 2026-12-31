//! Standalone native settings window; no screenshot session or daemon is required.
mod access;
mod chrome;
#[allow(
    clippy::duplicate_mod,
    reason = "Wayland clipboard dispatch is implemented for each window's own App and QueueHandle"
)]
#[path = "../clipboard.rs"]
mod clipboard;
mod dialogs;
mod fields;
mod history;
mod model;
mod outlines;
mod pages;
mod permissions;
mod preview;
mod shortcuts;
mod view;
mod widgets;
mod window;
mod x11;

use crate::{graphics, test_geometry, ui_fonts};
use egui::{Pos2, Rect, Vec2};
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
};
use std::{
    io::{Read, Write},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as InhibitManager,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1 as Inhibitor,
};
wayland_client::delegate_noop!(App: InhibitManager);
wayland_client::delegate_noop!(App: ignore Inhibitor);

use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1 as FractionalManager,
        wp_fractional_scale_v1::WpFractionalScaleV1 as Fractional,
    },
    viewporter::client::{
        wp_viewport::WpViewport as Viewport, wp_viewporter::WpViewporter as Viewporter,
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Wayland {
    connection: Connection,
    queue: wayland_client::EventQueue<App>,
    qh: QueueHandle<App>,
    inhibit: Option<InhibitManager>,
    inhibitors: Vec<Inhibitor>,
    _compositor: CompositorState,
    _shell: XdgShell,
}

struct Globals {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    window: Window,
    shm: smithay_client_toolkit::shm::Shm,
}

struct App {
    wl: Option<Globals>,
    activation: Option<ActivationState>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    shortcut_keymap: Option<xkbcommon::xkb::Keymap>,
    shortcut_layout: u32,
    shortcut_base: Option<Keysym>,
    pointer: Option<smithay_client_toolkit::seat::pointer::ThemedPointer<()>>,
    pointer_seat: Option<wl_seat::WlSeat>,
    cursor_surface: Option<wl_surface::WlSurface>,
    clipboard: clipboard::Clipboard,
    context: egui::Context,
    view: view::View,
    events: Vec<egui::Event>,
    modifiers: egui::Modifiers,
    focused: bool,
    size: [u32; 2],
    scale: f32,
    viewport: Option<Viewport>,
    _fractional: Option<Fractional>,
    configured: bool,
    dirty: bool,
    pending_frame: bool,
    redraw_at: Option<Instant>,
    repeat_info: RepeatInfo,
    repeat: Option<(KeyEvent, Instant)>,
    exit: bool,
}

pub(super) fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--help" | "-h") => {
            println!(
                "cookie-cutter-settings\n\nConfigure Cookie Cutter in a native desktop window."
            );
            return;
        }
        Some("--version") => {
            println!("Cookie Cutter Settings {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some(_) => {
            eprintln!("Usage: cookie-cutter-settings [--help | --version]");
            std::process::exit(2);
        }
        None => {}
    }
    if let Err(error) = run() {
        eprintln!("cookie-cutter-settings: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut app = App {
        wl: None,
        activation: None,
        keyboard: None,
        shortcut_keymap: None,
        shortcut_layout: 0,
        shortcut_base: None,
        pointer: None,
        pointer_seat: None,
        cursor_surface: None,
        clipboard: clipboard::Clipboard::default(),
        context: ui_fonts::settings_context(),
        view: view::View::new(),
        events: Vec::new(),
        modifiers: Default::default(),
        focused: false,
        size: ovenling_ui::saved_size("Cookie Cutter").map_or([1160, 684], |s| {
            [s.x.max(720.) as u32, s.y.max(520.) as u32]
        }),
        scale: 1.,
        viewport: None,
        _fractional: None,
        configured: false,
        dirty: true,
        pending_frame: false,
        redraw_at: None,
        repeat_info: RepeatInfo::Disable,
        repeat: None,
        exit: false,
    };
    let (mut wayland, mut x11, mut graphics) = if ovenling_hotkeys::x11_session() {
        let host = x11::Host::new(&mut app)?;
        (None, Some(host), graphics::Graphics::x11(1)?)
    } else {
        let connection = Connection::connect_to_env()?;
        let (globals, queue) = registry_queue_init::<App>(&connection)?;
        let qh = queue.handle();
        let compositor = CompositorState::bind(&globals, &qh)?;
        let shell = XdgShell::bind(&globals, &qh)?;
        let surface = compositor.create_surface(&qh);
        let window = shell.create_window(surface.clone(), WindowDecorations::RequestServer, &qh);
        window.set_title("Cookie Cutter Settings");
        window.set_app_id("ing.ovenl.cookie_cutter.settings");
        window.set_min_size(Some((720, 520)));
        let viewporter: Option<Viewporter> = globals.bind(&qh, 1..=1, ()).ok();
        let fractional: Option<FractionalManager> = globals.bind(&qh, 1..=1, ()).ok();
        app.viewport = viewporter
            .as_ref()
            .map(|v| v.get_viewport(&surface, &qh, ()));
        if app.viewport.is_some() {
            app._fractional = fractional
                .as_ref()
                .map(|m| m.get_fractional_scale(&surface, &qh, ()));
        }
        app.cursor_surface = Some(compositor.create_surface(&qh));
        app.clipboard = clipboard::Clipboard::new(&globals, &qh);
        let seats = SeatState::new(&globals, &qh);
        for seat in seats.seats() {
            app.clipboard.seat(&qh, &seat);
        }
        app.activation = ActivationState::bind(&globals, &qh).ok();
        if let (Some(activation), Ok(token)) =
            (&app.activation, std::env::var("XDG_ACTIVATION_TOKEN"))
        {
            activation.activate::<App>(window.wl_surface(), token);
        }
        window.commit();
        app.wl = Some(Globals {
            window,
            seats,
            registry: RegistryState::new(&globals),
            outputs: OutputState::new(&globals, &qh),
            shm: smithay_client_toolkit::shm::Shm::bind(&globals, &qh)?,
        });
        let gpu = graphics::Graphics::new(&connection, 1)?;
        let inhibit = globals.bind(&qh, 1..=1, ()).ok();
        (
            Some(Wayland {
                connection,
                queue,
                qh,
                inhibit,
                inhibitors: Vec::new(),
                _compositor: compositor,
                _shell: shell,
            }),
            None,
            gpu,
        )
    };
    let mut painter = graphics.painter()?;
    let mut native: Option<graphics::Window> = None;
    let mut website: Option<crate::qr_open::OpenLink> = None;
    let mut access = access::Bridge::new()?;
    let started = Instant::now();
    let result = (|| -> Result<()> {
        while !app.exit {
            if let Some(wl) = &mut wayland {
                wl.queue.dispatch_pending(&mut app)?;
            }
            if let Some(x) = &mut x11 {
                x.dispatch(&mut app)?;
            }
            access.drain(&mut app);
            if let Some(result) = website.as_mut().and_then(crate::qr_open::OpenLink::poll) {
                website = None;
                if let Err(error) = result {
                    ovenling_ui::toast(
                        &app.context,
                        &format!("Could not open the website. {error}"),
                        ovenling_ui::Severity::Error,
                    );
                    app.dirty = true;
                }
            }
            if app.view.poll() {
                app.dirty = true;
            }
            if let Some((_, text)) = app.clipboard.pump() {
                app.events.push(egui::Event::Paste(text));
                app.dirty = true;
            }
            if let Some((event, at)) = &app.repeat
                && *at <= Instant::now()
                && let RepeatInfo::Repeat { rate, .. } = app.repeat_info
            {
                let event = event.clone();
                app.repeat = Some((
                    event.clone(),
                    Instant::now() + Duration::from_secs_f64(1. / f64::from(rate.get().min(1000))),
                ));
                app.key(event, true, true);
            }
            if app.configured
                && !app.pending_frame
                && (app.dirty || app.redraw_at.is_some_and(|at| at <= Instant::now()))
            {
                let pixels = x11.as_ref().map_or_else(
                    || {
                        app.size
                            .map(|v| (v as f32 * app.scale).round().max(1.) as u32)
                    },
                    |x| x.pixels,
                );
                if let Some(wl) = &app.wl {
                    let surface = wl.window.wl_surface();
                    if let Some(viewport) = &app.viewport {
                        viewport.set_destination(app.size[0] as i32, app.size[1] as i32);
                        surface.set_buffer_scale(1);
                    } else {
                        surface.set_buffer_scale(app.scale as i32);
                    }
                    if let Some(native) = &native {
                        native.resize(pixels[0], pixels[1])?;
                    } else {
                        native = Some(graphics.window(surface, pixels[0], pixels[1])?);
                    }
                } else if let Some(x) = &x11
                    && native.is_none()
                {
                    native = Some(graphics.x11_window(x.id)?);
                }
                graphics.current(native.as_ref().unwrap())?;
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        Pos2::ZERO,
                        Vec2::new(app.size[0] as f32, app.size[1] as f32),
                    )),
                    time: Some(started.elapsed().as_secs_f64()),
                    events: std::mem::take(&mut app.events),
                    modifiers: app.modifiers,
                    focused: app.focused,
                    ..Default::default()
                };
                input
                    .viewports
                    .entry(egui::ViewportId::ROOT)
                    .or_default()
                    .native_pixels_per_point = Some(app.scale);
                if let Some(x) = &x11 {
                    x.geometry(&mut input, app.scale);
                }
                let mut output = app.context.run(input, |ctx| {
                    test_geometry::begin_pass(ctx);
                    app.view.show(ctx);
                });
                access.publish(&mut output);
                let recording = app.focused && app.view.recording_global_shortcut();
                if let (Some(wl), Some(globals)) = (&mut wayland, &app.wl) {
                    if recording {
                        if wl.inhibitors.is_empty()
                            && let Some(manager) = &wl.inhibit
                        {
                            for seat in globals.seats.seats() {
                                wl.inhibitors.push(manager.inhibit_shortcuts(
                                    globals.window.wl_surface(),
                                    &seat,
                                    &wl.qh,
                                    (),
                                ));
                            }
                        }
                    } else {
                        for inhibitor in wl.inhibitors.drain(..) {
                            inhibitor.destroy();
                        }
                    }
                }
                if let Some(x) = &mut x11 {
                    x.recording(recording)?;
                    x.cursor(output.platform_output.cursor_icon)?;
                }
                test_geometry::report(&app.context, "settings");
                for command in &output.platform_output.commands {
                    match command {
                        egui::OutputCommand::CopyText(text) => {
                            if let Some(wl) = &wayland {
                                app.clipboard.store(&wl.qh, text.clone());
                            } else {
                                app.clipboard.store_x11(text);
                            }
                        }
                        egui::OutputCommand::OpenUrl(link)
                            if website.is_none()
                                && link.url == "https://ovenl.ing/cookie-cutter" =>
                        {
                            website = Some(crate::qr_open::OpenLink::new(link.url.clone()));
                        }
                        _ => {}
                    }
                }
                if let (Some(wl), Some(pointer)) = (&wayland, &app.pointer) {
                    use smithay_client_toolkit::seat::pointer::CursorIcon;
                    let icon = match output.platform_output.cursor_icon {
                        egui::CursorIcon::Text => CursorIcon::Text,
                        egui::CursorIcon::PointingHand => CursorIcon::Pointer,
                        _ => CursorIcon::Default,
                    };
                    let _ = pointer.set_cursor(&wl.connection, icon);
                }
                let shapes = app
                    .context
                    .tessellate(output.shapes, output.pixels_per_point);
                painter.clear(pixels, [35. / 255., 37. / 255., 38. / 255., 1.]);
                painter.paint_and_update_textures(
                    pixels,
                    output.pixels_per_point,
                    &shapes,
                    &output.textures_delta,
                );
                graphics.flush_draw();
                if let (Some(wl), Some(globals)) = (&wayland, &app.wl) {
                    let surface = globals.window.wl_surface();
                    surface.frame(&wl.qh, FrameCallbackData(surface.clone()));
                    app.pending_frame = true;
                }
                graphics.swap(native.as_ref().unwrap())?;
                app.dirty = false;
                app.redraw_at = output
                    .viewport_output
                    .values()
                    .map(|v| v.repaint_delay)
                    .min()
                    .and_then(|d| Instant::now().checked_add(d));
            }
            app.exit |= app.view.exit;
            if app.exit {
                break;
            }
            if let Some(wl) = &wayland {
                wl.connection.flush()?;
            }
            if let Some(x) = &mut x11
                && x.pending()?
            {
                continue;
            }
            let guard = wayland.as_ref().and_then(|wl| wl.queue.prepare_read());
            if guard.is_some() || x11.is_some() {
                let mut deadline = app.redraw_at.filter(|_| !app.pending_frame);
                if let Some((_, at)) = &app.repeat {
                    deadline = Some(deadline.map_or(*at, |d| d.min(*at)));
                }
                if app.clipboard.pending() || app.view.busy() || website.is_some() {
                    let at = Instant::now() + Duration::from_millis(20);
                    deadline = Some(deadline.map_or(at, |d| d.min(at)));
                }
                let timeout = deadline
                    .map(|at| {
                        rustix::event::Timespec::try_from(
                            at.saturating_duration_since(Instant::now()),
                        )
                    })
                    .transpose()?;
                use std::os::fd::AsFd;
                let fd = match &guard {
                    Some(g) => g.connection_fd(),
                    None => x11.as_ref().unwrap().display.as_fd(),
                };
                let mut fds = [
                    rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN),
                    rustix::event::PollFd::new(&access.wake, rustix::event::PollFlags::IN),
                ];
                match rustix::event::poll(&mut fds, timeout.as_ref()) {
                    Ok(_) if !fds[0].revents().is_empty() => {
                        if let Some(guard) = guard {
                            guard.read()?;
                        }
                    }
                    Ok(_) | Err(rustix::io::Errno::INTR) => drop(guard),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    })();
    if let Some(native) = &native {
        let _ = graphics.current(native);
    }
    painter.destroy();
    result
}
