//! On-demand egui presentation. The daemon retains editing and action ownership.
mod alignment;
mod brush_cursor;
mod clipboard;
mod content;
mod damage;
mod export;
mod graphics;
mod handlers;
mod icons;
mod outline;
mod padding;
mod qr;
mod qr_open;
mod region_hover;
mod ribbon;
mod rotation_cursor;
mod save_dialog;
mod scale;
mod settings;
mod shell;
mod shortcuts;
mod software;
mod test_geometry;
mod tool_parameters;
mod ui;
mod ui_fonts;
mod x11;

use cookie_cutter_editor_protocol::{
    CanvasOutput, CanvasState, CanvasStrokeSegment, EditorBootstrap, EditorCommand, EditorControl,
    input::{Input, SessionReader, SourceFrame},
};
use egui::{Color32, Pos2, Rect, Vec2};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::window::{Window as XdgWindow, WindowConfigure, WindowHandler},
    },
};
use software::FrameDamage;
use std::{
    cell::RefCell,
    io::{Read, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    sync::mpsc,
    time::Instant,
};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Canvas {
    editor: cookie_cutter_core::config::EditorConfig,
    layer: shell::Surface,
    name: String,
    placement: CanvasOutput,
    region_targets: Vec<cookie_cutter_editor_protocol::RegionTarget>,
    hover_animation: Rc<RefCell<region_hover::Animation>>,
    padding_animation: Rc<RefCell<padding::Animation>>,
    captured_outputs: Rc<[cookie_cutter_core::Rect<cookie_cutter_core::GlobalLogical>]>,
    shared_region_hover: Option<cookie_cutter_core::Rect<cookie_cutter_core::GlobalLogical>>,
    size: [u32; 2],
    scale: f32,
    configured: bool,
    first_callback: bool,
    pending_frame: bool,
    window: Option<graphics::Window>,
    painter: Option<egui_glow::Painter>,
    history: software::History,
    context: egui::Context,
    texture: Option<egui::TextureId>,
    source: Option<SourceFrame>,
    events: Vec<egui::Event>,
    forwarded_motion: usize,
    dirty: bool,
    repaint_at: Option<Instant>,
    toolbar: ui::Toolbar,
    canvas_buttons: [bool; 3],
    content: content::Content,
    content_revision: u64,
    viewport: Option<scale::Viewport>,
    fractional: Option<scale::Fractional>,
    outgoing: Vec<EditorCommand>,
    pending_keys: Vec<EditorCommand>,
    copied_text: Option<String>,
    hovered: bool,
    cursor_icon: egui::CursorIcon,
    source_memory: Option<cookie_cutter_core::ImageMemoryReservation>,
    window_memory: Option<cookie_cutter_core::ImageMemoryReservation>,
}

struct Wayland {
    connection: Connection,
    queue: wayland_client::EventQueue<App>,
    qh: QueueHandle<App>,
    compositor: CompositorState,
    shell: shell::Shell,
}
struct Globals {
    shm: smithay_client_toolkit::shm::Shm,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
}
struct App {
    wl: Option<Globals>,
    canvases: Vec<Canvas>,
    qr: Rc<RefCell<qr::State>>,
    qr_revision: u64,
    hover_animation: Rc<RefCell<region_hover::Animation>>,
    padding_animation: Rc<RefCell<padding::Animation>>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<smithay_client_toolkit::seat::pointer::ThemedPointer<()>>,
    cursor_surface: Option<wl_surface::WlSurface>,
    cursor_icon: Option<egui::CursorIcon>,
    focused: Option<usize>,
    pending_copy_key: Option<(Vec<u32>, usize, EditorCommand)>,
    temporary_select: Option<(u32, usize, cookie_cutter_core::ToolKind, Instant)>,
    repeat: Option<(KeyEvent, Instant)>,
    repeat_info: smithay_client_toolkit::seat::keyboard::RepeatInfo,
    modifiers: egui::Modifiers,
    exit: bool,
    started: Instant,
    ready: bool,
    initialized: bool,
    dialog_active: bool,
    scene: Option<CanvasState>,
    strokes: Vec<CanvasStrokeSegment>,
    viewporter: Option<scale::Viewporter>,
    fractional_manager: Option<scale::FractionalManager>,
    clipboard: clipboard::Clipboard,
    memory: cookie_cutter_core::ImageMemoryBudget,
}

fn emit(command: &EditorCommand) -> Result<()> {
    let mut output = std::io::stdout().lock();
    serde_json::to_writer(&mut output, command)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

// SAFETY: this private library uniquely defines these two C entry points.
// No Rust values or pointers cross the launcher boundary.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn cookie_cutter_settings() {
    settings::main();
}

#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn cookie_cutter_editor() {
    if let Err(error) = run() {
        eprintln!("Cookie Cutter egui editor: {error}");
        std::process::exit(1);
    }
}

impl App {
    fn new(started: Instant) -> Self {
        Self {
            wl: None,
            canvases: Vec::new(),
            qr: Rc::default(),
            qr_revision: 0,
            hover_animation: Rc::default(),
            padding_animation: Rc::default(),
            keyboard: None,
            pointer: None,
            cursor_surface: None,
            cursor_icon: None,
            focused: None,
            pending_copy_key: None,
            temporary_select: None,
            repeat: None,
            repeat_info: smithay_client_toolkit::seat::keyboard::RepeatInfo::Disable,
            modifiers: Default::default(),
            exit: false,
            started,
            ready: false,
            initialized: false,
            dialog_active: false,
            scene: None,
            strokes: Vec::new(),
            viewporter: None,
            fractional_manager: None,
            clipboard: clipboard::Clipboard::default(),
            memory: cookie_cutter_core::ImageMemoryBudget::new(0),
        }
    }
}

fn prepare_wayland(
    connection: Connection,
    started: Instant,
) -> Result<impl FnOnce(&mut App) -> Wayland + Send> {
    let mut app = App::new(started);
    let (globals, mut queue) = registry_queue_init::<App>(&connection)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let shell = shell::Shell::bind(&globals, &qh)?;
    app.cursor_surface = Some(compositor.create_surface(&qh));
    app.viewporter = globals.bind(&qh, 1..=1, ()).ok();
    app.fractional_manager = globals.bind(&qh, 1..=1, ()).ok();
    app.clipboard = clipboard::Clipboard::new(&globals, &qh);
    let seats = SeatState::new(&globals, &qh);
    // SeatState binds existing globals without calling new_seat on App.
    for seat in seats.seats() {
        app.clipboard.seat(&qh, &seat);
    }
    app.wl = Some(Globals {
        seats,
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        shm: smithay_client_toolkit::shm::Shm::bind(&globals, &qh)?,
    });
    queue.roundtrip(&mut app)?;
    // The first round trip binds input devices. Dispatch their keymaps
    // and repeat settings before transferring the queue to the UI thread.
    queue.roundtrip(&mut app)?;
    if app.exit {
        return Err("Wayland output or input disappeared during startup".into());
    }
    // No window exists yet. Only the protocol state crosses threads.
    Ok(move |target: &mut App| {
        target.wl = app.wl;
        target.keyboard = app.keyboard;
        target.pointer = app.pointer;
        target.cursor_surface = app.cursor_surface;
        target.repeat_info = app.repeat_info;
        target.modifiers = app.modifiers;
        target.viewporter = app.viewporter;
        target.fractional_manager = app.fractional_manager;
        target.clipboard = app.clipboard;
        Wayland {
            connection,
            queue,
            qh,
            compositor,
            shell,
        }
    })
}

fn run() -> Result<()> {
    let started = Instant::now();
    let (send, receive) = mpsc::sync_channel(1);
    let (mut wake_rx, mut wake_tx) = UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    // The bounded channel backpressures the reader; at most one decoded update
    // is queued. EOF and invalid input wake the Wayland thread immediately.
    std::thread::Builder::new()
        .name("cookie-cutter-editor-input".into())
        .spawn(move || {
            let mut reader = SessionReader::new(std::io::stdin());
            loop {
                let next = reader.read();
                let stop = !matches!(next, Ok(Some(_)));
                if send.send(next).is_err() || wake_tx.write_all(&[1]).is_err() || stop {
                    break;
                }
            }
        })?;
    let mut app = App::new(started);
    let graphics_started = Instant::now();
    let (mut wayland, mut x11, mut graphics) = if ovenling_hotkeys::x11_session() {
        let host = x11::Host::new()?;
        app.clipboard = clipboard::Clipboard::x11();
        let gpu = graphics::Graphics::x11(host.monitors.len())?;
        (None, Some(host), gpu)
    } else {
        let connection = Connection::connect_to_env()?;
        // Let EGL finish display negotiation before the editor dispatches
        // registry events. Context creation can overlap seat and output setup.
        let mut setup = None;
        let gpu = graphics::Graphics::for_editor(&connection, || {
            let connection = connection.clone();
            setup = std::thread::Builder::new()
                .name("cookie-cutter-wayland-setup".into())
                .spawn(move || prepare_wayland(connection, started).map_err(|e| e.to_string()))
                .ok();
        })?;
        let install = match setup {
            Some(worker) => worker.join().map_err(|_| "Wayland setup failed")??,
            None => prepare_wayland(connection, started)?,
        };
        (Some(install(&mut app)), None, gpu)
    };
    eprintln!(
        "Cookie Cutter egui graphics prepared elapsed_ms={:.1} duration_ms={:.1} renderer={:?}",
        started.elapsed().as_secs_f64() * 1000.0,
        graphics_started.elapsed().as_secs_f64() * 1000.0,
        graphics.renderer(),
    );
    let mut clipboard_request = None;
    let result = (|| -> Result<()> {
        let Some(Input::Control(EditorControl::BeginSession { bootstrap })) = receive.recv()??
        else {
            return Err("missing editor bootstrap".into());
        };
        app.memory = cookie_cutter_core::ImageMemoryBudget::new(bootstrap.maximum_frame_bytes);
        app.hover_animation
            .borrow_mut()
            .set_duration_ms(bootstrap.editor.target_transition_ms);
        app.hover_animation
            .borrow_mut()
            .set_easing(bootstrap.editor.target_transition_easing);
        create_canvases(&mut app, &bootstrap, wayland.as_ref(), x11.as_ref())?;
        'editor: while !app.exit {
            if let Some(wl) = &mut wayland {
                wl.queue.dispatch_pending(&mut app)?;
            }
            if let Some(x) = &mut x11 {
                x.dispatch(&mut app)?;
            }
            let qh = wayland.as_ref().map(|wl| &wl.qh);
            app.pump_repeat();
            if app.initialized && !app.dialog_active {
                for canvas in &mut app.canvases {
                    canvas.forward_stroke_motion(app.modifiers)?;
                }
            }
            if let Some((index, text)) = app.clipboard.pump()
                && let Some(canvas) = app.canvases.get_mut(index)
            {
                canvas.events.push(egui::Event::Paste(text));
                canvas.dirty = true;
            }
            while let Ok(next) = receive.try_recv() {
                match next? {
                    None => {
                        app.exit = true;
                        break;
                    }
                    Some(Input::ClipboardPng { request_id, bytes }) => {
                        if let Some(qh) = qh
                            && app.clipboard.store_png(qh, bytes)
                        {
                            clipboard_request = Some(request_id);
                            break 'editor;
                        } else {
                            emit(&EditorCommand::ClipboardFailed { request_id })?;
                        }
                    }
                    Some(Input::Control(EditorControl::RenderExport { request })) => {
                        let result = if app.initialized {
                            export::render(&mut app.canvases, &graphics, &request)
                        } else {
                            Err("editor not ready".into())
                        };
                        // Even a rejected export may have prepared tiles at another
                        // scale. Redraw the preview with its own native scale on retry.
                        for canvas in &mut app.canvases {
                            canvas.history = Default::default();
                            canvas.dirty = true;
                        }
                        match result {
                            Ok(pixels) => export::write(&request, &pixels)?,
                            Err(error) => emit(&EditorCommand::ExportFailed {
                                request_id: request.request_id,
                                reason: error.to_string(),
                            })?,
                        }
                    }
                    Some(input) => app.control(input)?,
                }
            }
            if app.exit {
                break;
            }
            if !app.initialized
                && let Some(scene) = app.scene.as_ref()
                && app.canvases.iter().all(|c| {
                    c.configured && (c.placement.document_rect.is_none() || c.source.is_some())
                })
            {
                let gpu = &mut graphics;
                for canvas in &mut app.canvases {
                    let size = canvas.pixel_size();
                    canvas.window_memory = Some(
                        app.memory
                            .try_reserve(u64::from(size[0]) * u64::from(size[1]) * 8)?,
                    );
                    if canvas.window.is_none() {
                        canvas.window = Some(match &canvas.layer {
                            shell::Surface::X11(surface) => gpu.x11_window(surface.id)?,
                            _ => gpu.window(canvas.layer.wl_surface(), size[0], size[1])?,
                        });
                    }
                    gpu.current(canvas.window.as_ref().unwrap())?;
                    canvas.painter = Some(gpu.painter()?);
                    if let Some(source) = &canvas.source {
                        let texture = gpu.upload(
                            source.width,
                            source.height,
                            source.pixels.as_ref(),
                            source.known_opaque,
                        )?;
                        canvas.texture = Some(
                            canvas
                                .painter
                                .as_mut()
                                .unwrap()
                                .register_native_texture(texture),
                        );
                    }
                    canvas.paint(gpu, qh, started, app.modifiers, scene, &app.strokes)?;
                }
                // No output is mapped until every screenshot and toolbar is drawn.
                if let Some(x) = &mut x11 {
                    x.show(&mut app)?;
                }
                for canvas in &app.canvases {
                    gpu.swap(canvas.window.as_ref().unwrap())?;
                }
                app.initialized = true;
                if let Some(x) = &mut x11 {
                    x.ready(&mut app)?;
                }
                eprintln!(
                    "Cookie Cutter egui submitted elapsed_ms={:.1}",
                    started.elapsed().as_secs_f64() * 1000.0
                );
            } else if app.initialized {
                if app.service_qr() {
                    // Keep the overlays yielded while handing off to the browser.
                    break;
                }
                let now = Instant::now();
                let scene = app.scene.as_ref().unwrap();
                content::prepare_parallel_blurs(
                    app.canvases
                        .iter_mut()
                        .filter(|c| {
                            c.configured
                                && !c.pending_frame
                                && (c.dirty || c.repaint_at.is_some_and(|at| at <= now))
                        })
                        .filter_map(|c| {
                            let source = c.source.as_ref()?;
                            let document = c.placement.document_rect?;
                            if graphics.supports_blur()
                                && content::gpu_blur_radius(&scene.objects, source, document)
                                    .is_some()
                            {
                                return None;
                            }
                            Some((
                                content::BlurTarget {
                                    content: &mut c.content,
                                    source,
                                    document,
                                    scale: f64::from(source.width) / document.width(),
                                },
                                &c.context,
                            ))
                        }),
                    &scene.objects,
                )?;
                // A Wayland grab stays on the starting monitor. Present the
                // stroke tip first even when it has crossed onto another output.
                let first = if graphics.software
                    || app.canvases.iter().any(|c| c.content.settle_at.is_some())
                {
                    app.canvases
                        .iter()
                        .find_map(Canvas::shape_drag_position)
                        .or_else(|| {
                            scene
                                .objects
                                .last()
                                .filter(|o| o.visible && scene.selected_objects.is_empty())
                                .and_then(content::stroke_tip)
                        })
                        .and_then(|tip| {
                            app.canvases.iter().position(|c| {
                                c.placement.document_rect.is_some_and(|r| r.contains(tip))
                            })
                        })
                        .or_else(|| app.canvases.iter().position(|c| c.hovered))
                        .unwrap_or(0)
                } else {
                    0
                };
                let (before, after) = app.canvases.split_at_mut(first);
                for canvas in after.iter_mut().chain(before) {
                    if canvas.configured
                        && !canvas.pending_frame
                        && (canvas.dirty || canvas.repaint_at.is_some_and(|at| at <= now))
                    {
                        let gpu = &graphics;
                        let damage =
                            canvas.paint(gpu, qh, started, app.modifiers, scene, &app.strokes)?;
                        match damage {
                            FrameDamage::Unchanged => {}
                            FrameDamage::Partial(rects) => {
                                gpu.swap_damage(canvas.window.as_ref().unwrap(), &rects)?
                            }
                            FrameDamage::Full => gpu.swap(canvas.window.as_ref().unwrap())?,
                        }
                    }
                }
            }
            // A native chooser is an ordinary window, below overlay surfaces.
            // Yield every monitor together, and restore the frozen editor on cancel.
            let dialog_active =
                app.canvases.iter().any(|c| c.toolbar.has_dialog()) || app.qr.borrow().opening();
            if dialog_active != app.dialog_active {
                app.dialog_active = dialog_active;
                app.pending_copy_key = None;
                app.repeat = None;
                for canvas in &mut app.canvases {
                    if canvas.layer.yield_for_dialog(dialog_active) {
                        canvas.history = Default::default();
                        canvas.configured = false;
                        // A compositor may stop callbacks on a yielded window.
                        // A fresh fullscreen configure permits the next frame.
                        canvas.pending_frame = false;
                    }
                    canvas.dirty = true;
                }
                if let Some(wl) = &wayland {
                    wl.connection.flush()?;
                }
                if let Some(x) = &mut x11 {
                    if dialog_active {
                        x.hide(&app)?;
                    } else {
                        x.show(&mut app)?;
                    }
                }
            }
            if app.qr.borrow().revision != app.qr_revision {
                app.qr_revision = app.qr.borrow().revision;
                for canvas in &mut app.canvases {
                    canvas.dirty = true;
                }
            }
            for canvas in &mut app.canvases {
                if canvas.toolbar.poll_dialog(&mut canvas.outgoing) {
                    canvas.dirty = true;
                }
                if canvas.hovered && app.cursor_icon != Some(canvas.cursor_icon) {
                    if let (Some(wl), Some(pointer)) = (&wayland, &app.pointer) {
                        handlers::set_cursor(pointer, &wl.connection, canvas.cursor_icon);
                    }
                    if let Some(x) = &mut x11 {
                        x.cursor(canvas.cursor_icon)?;
                    }
                    app.cursor_icon = Some(canvas.cursor_icon);
                }
                if let Some(text) = canvas.copied_text.take() {
                    if let Some(qh) = qh {
                        app.clipboard.store(qh, text);
                    } else {
                        app.clipboard.store_x11(&text);
                    }
                }
            }
            // Only the hovered canvas's completed layout can change the target.
            // A newly entered output may still be awaiting its frame callback;
            // its stale pointer state must not hide the shared animation.
            if !app.canvases.iter().any(|c| c.hovered) {
                app.hover_animation
                    .borrow_mut()
                    .update(None, started.elapsed().as_secs_f64());
            }
            let hover = app.hover_animation.borrow().destination();
            for canvas in &mut app.canvases {
                if canvas.shared_region_hover != hover {
                    canvas.shared_region_hover = hover;
                    if !canvas.hovered {
                        canvas.dirty = true;
                    }
                }
            }
            let outgoing: Vec<_> = app
                .canvases
                .iter_mut()
                .flat_map(|c| std::mem::take(&mut c.outgoing))
                .collect();
            for mut command in outgoing {
                if let Some(canvas) = app.canvases.first() {
                    canvas.toolbar.validate_tool_command(&mut command);
                }
                if let EditorCommand::SetExportPadding { pixels } = &command {
                    app.padding_animation
                        .borrow_mut()
                        .update(*pixels, started.elapsed().as_secs_f64());
                }
                for canvas in &mut app.canvases {
                    match &command {
                        EditorCommand::ActivateTool { tool }
                        | EditorCommand::RestoreTool { tool } => {
                            canvas.toolbar.tool = *tool;
                            canvas.dirty = true;
                        }
                        EditorCommand::SelectProfile {
                            index,
                            tool_defaults,
                        } => {
                            canvas.toolbar.apply_profile(*index, tool_defaults);
                            canvas.dirty = true;
                        }
                        EditorCommand::UpdateToolDefaults { tool_defaults }
                        | EditorCommand::UpdateSelectedObjectDefaults { tool_defaults, .. } => {
                            canvas.toolbar.defaults = *tool_defaults.clone();
                            canvas.dirty = true;
                        }
                        EditorCommand::SetExportPadding { pixels } => {
                            canvas.toolbar.export_padding_pixels = *pixels;
                            canvas.dirty = true;
                        }
                        _ => {}
                    }
                }
                emit(&command)?;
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
                let delay = app
                    .canvases
                    .iter()
                    .filter(|c| c.configured && !c.pending_frame)
                    .filter_map(|c| c.repaint_at)
                    .min()
                    .map(|at| at.saturating_duration_since(Instant::now()));
                let delay = if app.clipboard.pending()
                    || app.dialog_active
                    || app.qr.borrow().pending()
                    || x11.as_ref().is_some_and(|x| x.retry())
                    || app
                        .canvases
                        .iter()
                        .any(|c| c.dirty && c.configured && !c.pending_frame && app.initialized)
                {
                    Some(
                        delay
                            .unwrap_or(std::time::Duration::MAX)
                            .min(std::time::Duration::from_millis(10)),
                    )
                } else {
                    delay
                };
                let delay = app
                    .repeat
                    .as_ref()
                    .map(|(_, at)| at.saturating_duration_since(Instant::now()))
                    .into_iter()
                    .chain(delay)
                    .min();
                let timeout = delay.map(rustix::event::Timespec::try_from).transpose()?;
                use std::os::fd::AsFd;
                let fd = match &guard {
                    Some(guard) => guard.connection_fd(),
                    None => x11.as_ref().unwrap().display.as_fd(),
                };
                let mut fds = [
                    rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN),
                    rustix::event::PollFd::new(&wake_rx, rustix::event::PollFlags::IN),
                ];
                match rustix::event::poll(&mut fds, timeout.as_ref()) {
                    Ok(_) => {
                        let wayland = !fds[0].revents().is_empty();
                        let input = !fds[1].revents().is_empty();
                        if wayland && let Some(guard) = guard {
                            guard.read()?;
                        } else {
                            drop(guard);
                        }
                        if input {
                            while wake_rx.read(&mut [0; 64]).is_ok_and(|n| n > 0) {}
                        }
                    }
                    Err(rustix::io::Errno::INTR) => drop(guard),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    })();
    release_canvases(&mut app, &graphics);
    if let Some(wl) = &wayland {
        let _ = wl.connection.flush();
    }
    app.focused = None;
    app.repeat = None;
    app.pending_copy_key = None;
    app.temporary_select = None;
    app.dialog_active = false;
    app.modifiers = egui::Modifiers::default();
    app.canvases.clear();
    app.scene = None;
    app.strokes.clear();
    // Cancels QR workers and releases their frame leases before clipboard-only mode.
    if clipboard_request.is_some() && !app.qr.borrow_mut().retire_frames() {
        return Err("QR worker did not release capture frames".into());
    }
    app.qr = Rc::default();
    drop(graphics);
    result?;
    if let Some(request_id) = clipboard_request {
        let Wayland {
            connection,
            mut queue,
            ..
        } = wayland.ok_or("Missing clipboard backend")?;
        connection.flush()?;
        emit(&EditorCommand::ClipboardClaimed { request_id })?;
        while !app.exit {
            queue.dispatch_pending(&mut app)?;
            app.clipboard.pump();
            while let Ok(next) = receive.try_recv() {
                if next?.is_none() {
                    app.exit = true;
                }
            }
            if app.exit {
                break;
            }
            connection.flush()?;
            if let Some(guard) = queue.prepare_read() {
                let timeout = app.clipboard.pending().then_some(rustix::event::Timespec {
                    tv_sec: 0,
                    tv_nsec: 10_000_000,
                });
                let fd = guard.connection_fd();
                let mut fds = [
                    rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN),
                    rustix::event::PollFd::new(&wake_rx, rustix::event::PollFlags::IN),
                ];
                match rustix::event::poll(&mut fds, timeout.as_ref()) {
                    Ok(_) => {
                        let wayland = !fds[0].revents().is_empty();
                        let input = !fds[1].revents().is_empty();
                        if wayland {
                            guard.read()?;
                        } else {
                            drop(guard);
                        }
                        if input {
                            while wake_rx.read(&mut [0; 64]).is_ok_and(|n| n > 0) {}
                        }
                    }
                    Err(rustix::io::Errno::INTR) => drop(guard),
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    drop(app);
    emit(&EditorCommand::Closed)
}

fn release_canvases(app: &mut App, graphics: &graphics::Graphics) {
    let gpu = graphics;
    for c in &mut app.canvases {
        if let Some(window) = c.window.take() {
            if gpu.current(&window).is_ok()
                && let Some(mut painter) = c.painter.take()
            {
                painter.destroy();
            }
            gpu.destroy_window(window);
        }
        match &c.layer {
            shell::Surface::X11(surface) => {
                let _ = surface.hide();
            }
            layer => {
                layer.wl_surface().attach(None, 0, 0);
                layer.commit();
            }
        }
    }
}

fn create_canvases(
    app: &mut App,
    bootstrap: &EditorBootstrap,
    wl: Option<&Wayland>,
    x11: Option<&x11::Host>,
) -> Result<()> {
    let captured_outputs: Rc<[_]> = bootstrap
        .canvas_outputs
        .iter()
        .filter_map(|output| output.document_rect)
        .collect();
    for placement in &bootstrap.canvas_outputs {
        let size = [
            placement.logical_rect.width().round() as u32,
            placement.logical_rect.height().round() as u32,
        ];
        let (layer, viewport, fractional, scale, configured) = if let Some(x) = x11 {
            (
                shell::Surface::X11(x.canvas(placement)?),
                None,
                None,
                1.0,
                true,
            )
        } else {
            let Wayland {
                shell,
                compositor,
                qh,
                ..
            } = wl.ok_or("missing display")?;
            let outputs = &app.wl.as_ref().unwrap().outputs;
            let (output, info) = outputs
                .outputs()
                .find_map(|output| {
                    let info = outputs.info(&output)?;
                    (info.name.as_deref() == Some(&placement.output_name)).then_some((output, info))
                })
                .ok_or("capture output disappeared before presentation")?;
            let layer = shell.canvas(compositor, qh, &output);
            let viewport = app.viewporter.as_ref().map(|manager| {
                let viewport = manager.get_viewport(layer.wl_surface(), qh, ());
                viewport.set_destination(size[0] as i32, size[1] as i32);
                viewport
            });
            let fractional =
                viewport
                    .as_ref()
                    .and(app.fractional_manager.as_ref())
                    .map(|manager| {
                        manager.get_fractional_scale(layer.wl_surface(), qh, app.canvases.len())
                    });
            layer.wl_surface().set_buffer_scale(if viewport.is_some() {
                1
            } else {
                info.scale_factor.max(1)
            });
            layer.commit();
            (
                layer,
                viewport,
                fractional,
                info.scale_factor.max(1) as f32,
                false,
            )
        };
        let context = crate::ui_fonts::context();
        context.style_mut(|style| style.animation_time = 0.0);
        let toolbar = ui::Toolbar::with_qr(bootstrap, app.qr.clone());
        app.canvases.push(Canvas {
            editor: bootstrap.editor.clone(),
            layer,
            name: placement.output_name.clone(),
            placement: placement.clone(),
            region_targets: bootstrap.region_targets.clone(),
            hover_animation: Rc::clone(&app.hover_animation),
            padding_animation: Rc::clone(&app.padding_animation),
            captured_outputs: Rc::clone(&captured_outputs),
            shared_region_hover: None,
            size,
            scale,
            configured,
            first_callback: false,
            pending_frame: false,
            window: None,
            painter: None,
            history: Default::default(),
            context,
            texture: None,
            source: None,
            events: Vec::new(),
            forwarded_motion: 0,
            dirty: true,
            repaint_at: None,
            toolbar,
            canvas_buttons: [false; 3],
            content: content::Content::new(app.memory.clone()),
            content_revision: 0,
            viewport,
            fractional,
            outgoing: Vec::new(),
            pending_keys: Vec::new(),
            copied_text: None,
            hovered: false,
            cursor_icon: egui::CursorIcon::Default,
            source_memory: None,
            window_memory: None,
        });
    }
    Ok(())
}

impl App {
    fn service_qr(&mut self) -> bool {
        if self.scene.is_none() {
            return false;
        }
        // OpenLink starts only after the previous loop has lowered all overlays.
        if self.qr.borrow().opening() && !self.dialog_active {
            return false;
        }
        let opened = self.qr.borrow_mut().service(
            || {
                self.canvases
                    .iter()
                    .filter_map(|canvas| {
                        Some(
                            qr::Frame::snapshot(
                                canvas.source.as_ref()?,
                                canvas.placement.document_rect?,
                                canvas.source_memory.as_ref()?,
                            )
                            .map_err(|_| "Could not read captured pixels.".into()),
                        )
                    })
                    .collect()
            },
            self.memory.clone(),
        );
        if self.qr.borrow().revision != self.qr_revision {
            self.qr_revision = self.qr.borrow().revision;
            for canvas in &mut self.canvases {
                canvas.dirty = true;
            }
        }
        opened
    }

    fn control(&mut self, input: Input) -> Result<()> {
        let mut damage = damage::Damage::All;
        if matches!(
            &input,
            Input::Control(EditorControl::CanvasState { .. } | EditorControl::CanvasDelta { .. })
        ) {
            for canvas in &mut self.canvases {
                if canvas.content.settle_at.is_some() {
                    canvas.content.settle_stroke();
                    canvas.dirty = true;
                }
            }
        }
        match input {
            Input::Frame(source) => {
                let canvas = self
                    .canvases
                    .iter_mut()
                    .find(|c| c.name == source.output_name)
                    .ok_or("frame names missing output")?;
                canvas.source_memory = Some(
                    self.memory
                        .try_reserve(source.pixels.as_ref().len() as u64 * 2)?,
                );
                canvas.source = Some(source);
                canvas.content_revision = canvas.content_revision.wrapping_add(1);
                canvas.dirty = true;
                damage = damage::Damage::Bounds(Vec::new());
            }
            Input::Control(EditorControl::RegionTargets { targets }) => {
                for canvas in &mut self.canvases {
                    canvas.region_targets.clone_from(&targets);
                }
            }
            Input::Control(EditorControl::CanvasState { state }) => {
                if self
                    .scene
                    .as_ref()
                    .is_none_or(|previous| previous.objects != state.objects)
                {
                    for canvas in &mut self.canvases {
                        canvas.content_revision = canvas.content_revision.wrapping_add(1);
                    }
                }
                self.scene = Some(*state);
                self.strokes.clear();
            }
            Input::Control(EditorControl::CanvasDelta { delta }) => {
                let scene = self
                    .scene
                    .as_mut()
                    .ok_or("scene delta before initial scene")?;
                damage = damage::Damage::delta(scene, &delta, &self.strokes);
                if delta.apply_to(scene)? {
                    for canvas in &mut self.canvases {
                        if damage.affects(canvas.placement.document_rect, canvas.size) {
                            canvas.content_revision = canvas.content_revision.wrapping_add(1);
                        }
                    }
                }
                self.strokes.clear();
            }
            Input::Control(EditorControl::StrokeTail { update }) => {
                let scene = self.scene.as_mut().ok_or("stroke before initial scene")?;
                if self.strokes.is_empty() {
                    damage = damage::Damage::tail(scene, &update);
                }
                update.apply_to(scene)?;
                self.strokes.clear();
                let settle = Instant::now() + std::time::Duration::from_millis(100);
                for canvas in &mut self.canvases {
                    canvas.content_revision = canvas.content_revision.wrapping_add(1);
                    if canvas.content.native_preview {
                        canvas.content.settle_at = Some(settle);
                    }
                }
            }
            Input::Control(EditorControl::CanvasStroke { segment }) => {
                damage = damage::Damage::stroke(&segment);
                self.strokes.push(segment);
            }
            Input::Control(EditorControl::TextEditor {
                active,
                output_name,
                text,
                cursor_byte,
            }) => {
                for canvas in &mut self.canvases {
                    canvas.toolbar.text_control(
                        active && output_name.as_deref() == Some(&canvas.name),
                        &text,
                        cursor_byte,
                    );
                }
            }
            _ => return Err("unexpected editor control".into()),
        }
        for canvas in &mut self.canvases {
            if damage.affects(canvas.placement.document_rect, canvas.size) {
                canvas.dirty = true;
            }
        }
        Ok(())
    }
}
