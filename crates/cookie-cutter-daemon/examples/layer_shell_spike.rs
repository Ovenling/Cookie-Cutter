//! Phase 0 presentation probe for a fail-closed, multi-output layer-shell overlay.
//!
//! This is deliberately an example rather than part of the daemon runtime. It presents a
//! deterministic test pattern only after every output surface has received its initial configure,
//! waits for one frame callback from every surface, and then unmaps all surfaces.

use std::{
    env,
    error::Error,
    fmt,
    num::TryFromIntError,
    process::ExitCode,
    time::{Duration, Instant},
};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_output, wl_shm, wl_surface},
};

const NAMESPACE: &str = "cookie-cutter-editor-spike";
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DIMENSION: u32 = 8_192;
const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

fn main() -> ExitCode {
    match parse_args(env::args().skip(1)) {
        Ok(ParseResult::Help) => {
            print_help();
            ExitCode::SUCCESS
        }
        Ok(ParseResult::Run(options)) => match run(options) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("layer-shell spike failed: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("{error}");
            eprintln!("Try --help for usage.");
            ExitCode::from(2)
        }
    }
}

fn print_help() {
    println!(
        "Usage: cargo run -p cookie-cutter-daemon --example layer_shell_spike -- [--keyboard-exclusive]\n\
         \n\
         Presents a bounded, non-interactive overlay test pattern on every active output.\n\
         Keyboard focus is disabled unless --keyboard-exclusive is explicitly supplied."
    );
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Options {
    keyboard_exclusive: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParseResult {
    Help,
    Run(Options),
}

#[derive(Debug, Eq, PartialEq)]
struct ArgumentError(String);

impl fmt::Display for ArgumentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for ArgumentError {}

fn parse_args<I, S>(args: I) -> Result<ParseResult, ArgumentError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut options = Options::default();

    for argument in args {
        match argument.as_ref() {
            "--help" | "-h" => return Ok(ParseResult::Help),
            "--keyboard-exclusive" if !options.keyboard_exclusive => {
                options.keyboard_exclusive = true;
            }
            "--keyboard-exclusive" => {
                return Err(ArgumentError(
                    "--keyboard-exclusive may be supplied only once".to_owned(),
                ));
            }
            unknown => return Err(ArgumentError(format!("unknown argument: {unknown}"))),
        }
    }

    Ok(ParseResult::Run(options))
}

fn run(options: Options) -> Result<(), Box<dyn Error>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init(&connection)?;
    let queue_handle = event_queue.handle();

    let compositor = CompositorState::bind(&globals, &queue_handle)?;
    let layer_shell = LayerShell::bind(&globals, &queue_handle)?;
    let shm = Shm::bind(&globals, &queue_handle)?;
    let registry_state = RegistryState::new(&globals);
    let output_state = OutputState::new(&globals, &queue_handle);
    let pool = SlotPool::new(1, &shm)?;

    let mut state = SpikeState {
        registry_state,
        output_state,
        shm,
        pool,
        surfaces: Vec::new(),
        barriers: MilestoneBarriers::new(0),
        presentation_started: false,
        outcome: Outcome::Running,
    };

    // Complete output enumeration before choosing the explicit output for each layer surface.
    event_queue.roundtrip(&mut state)?;
    let outputs = state.output_state.outputs().collect::<Vec<_>>();
    if outputs.is_empty() {
        return Err("the compositor did not advertise an active output".into());
    }

    state.barriers = MilestoneBarriers::new(outputs.len());
    for (pattern_index, output) in outputs.into_iter().enumerate() {
        let info = state.output_state.info(&output);
        let output_id = info.as_ref().map_or(0, |value| value.id);
        let output_name = info
            .as_ref()
            .and_then(|value| value.name.clone())
            .unwrap_or_else(|| format!("wl_output#{output_id}"));
        let fallback_size = info
            .as_ref()
            .and_then(|value| value.logical_size)
            .or_else(|| {
                info.as_ref().and_then(|value| {
                    value
                        .modes
                        .iter()
                        .find(|mode| mode.current)
                        .map(|mode| mode.dimensions)
                })
            })
            .and_then(|(width, height)| {
                Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
            })
            .unwrap_or((1, 1));

        let wl_surface = compositor.create_surface(&queue_handle);
        let layer = layer_shell.create_layer_surface(
            &queue_handle,
            wl_surface,
            Layer::Overlay,
            Some(NAMESPACE),
            Some(&output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::RIGHT | Anchor::BOTTOM | Anchor::LEFT);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(if options.keyboard_exclusive {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        });

        // A presentation-only spike must not swallow pointer input from the desktop below it.
        let empty_input_region = Region::new(&compositor)?;
        layer.set_input_region(Some(empty_input_region.wl_region()));

        let initial_commit_at = Instant::now();
        layer.commit();
        state.surfaces.push(SurfaceProbe {
            output,
            output_name,
            pattern_index,
            fallback_size,
            layer,
            initial_commit_at,
            configured_at: None,
            first_buffer_commit_at: None,
            frame_at: None,
            configured_size: None,
            closed: false,
        });
    }

    let deadline = Instant::now() + TIMEOUT;
    let event_result = drive_until_complete(&mut event_queue, &mut state, deadline);
    if let Err(error) = event_result {
        state.fail(error.to_string());
    }
    if matches!(state.outcome, Outcome::Running) {
        state.fail(format!("timed out after {} ms", TIMEOUT.as_millis()));
    }

    state.report_latencies();
    state.unmap_all();
    // Flush the unmap requests without waiting indefinitely for another compositor event.
    let _ = event_queue.flush();

    match state.outcome {
        Outcome::Presented => Ok(()),
        Outcome::Failed(error) => Err(error.into()),
        Outcome::Running => unreachable!("the event loop always resolves the outcome"),
    }
}

fn drive_until_complete(
    event_queue: &mut wayland_client::EventQueue<SpikeState>,
    state: &mut SpikeState,
    deadline: Instant,
) -> Result<(), Box<dyn Error>> {
    while matches!(state.outcome, Outcome::Running) {
        event_queue.dispatch_pending(state)?;
        if !matches!(state.outcome, Outcome::Running) {
            break;
        }

        let now = Instant::now();
        if now >= deadline {
            break;
        }
        event_queue.flush()?;

        let Some(read_guard) = event_queue.prepare_read() else {
            continue;
        };
        let remaining = deadline.saturating_duration_since(now);
        let timeout = duration_to_timespec(remaining)?;
        let (ready_count, readiness) = {
            let mut poll_fds = [PollFd::new(event_queue, PollFlags::IN)];
            let count = poll(&mut poll_fds, Some(&timeout))?;
            (count, poll_fds[0].revents())
        };

        if ready_count == 0 {
            drop(read_guard);
            break;
        }
        if readiness.contains(PollFlags::IN) {
            read_guard.read()?;
        } else {
            drop(read_guard);
            return Err(format!("Wayland socket became unavailable: {readiness:?}").into());
        }
    }

    Ok(())
}

fn duration_to_timespec(duration: Duration) -> Result<Timespec, TryFromIntError> {
    Ok(Timespec {
        tv_sec: duration.as_secs().try_into()?,
        tv_nsec: duration.subsec_nanos().into(),
    })
}

struct SpikeState {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    surfaces: Vec<SurfaceProbe>,
    barriers: MilestoneBarriers,
    presentation_started: bool,
    outcome: Outcome,
}

struct SurfaceProbe {
    output: wl_output::WlOutput,
    output_name: String,
    pattern_index: usize,
    fallback_size: (u32, u32),
    layer: LayerSurface,
    initial_commit_at: Instant,
    configured_at: Option<Instant>,
    first_buffer_commit_at: Option<Instant>,
    frame_at: Option<Instant>,
    configured_size: Option<(u32, u32)>,
    closed: bool,
}

#[derive(Debug, Eq, PartialEq)]
enum Outcome {
    Running,
    Presented,
    Failed(String),
}

#[derive(Debug)]
struct MilestoneBarriers {
    configured: Vec<bool>,
    framed: Vec<bool>,
}

impl MilestoneBarriers {
    fn new(surface_count: usize) -> Self {
        Self {
            configured: vec![false; surface_count],
            framed: vec![false; surface_count],
        }
    }

    fn mark_configured(&mut self, index: usize) -> bool {
        Self::mark(&mut self.configured, index)
    }

    fn mark_framed(&mut self, index: usize) -> bool {
        Self::mark(&mut self.framed, index)
    }

    fn mark(milestones: &mut [bool], index: usize) -> bool {
        if let Some(milestone) = milestones.get_mut(index) {
            *milestone = true;
        }
        !milestones.is_empty() && milestones.iter().all(|seen| *seen)
    }
}

impl SpikeState {
    fn fail(&mut self, message: String) {
        if matches!(self.outcome, Outcome::Running) {
            self.outcome = Outcome::Failed(message);
        }
    }

    fn present_all(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), String> {
        if self.presentation_started {
            return Ok(());
        }
        self.presentation_started = true;

        let mut total_bytes = 0_usize;
        for surface in &self.surfaces {
            let (width, height) = surface.configured_size.unwrap_or(surface.fallback_size);
            validate_dimensions(width, height, &mut total_bytes)?;
        }

        for surface in &mut self.surfaces {
            let (width, height) = surface.configured_size.unwrap_or(surface.fallback_size);
            let width_i32 = i32::try_from(width).map_err(|_| "surface width is too large")?;
            let height_i32 = i32::try_from(height).map_err(|_| "surface height is too large")?;
            let stride = width_i32
                .checked_mul(4)
                .ok_or("surface stride overflowed")?;
            let (buffer, canvas) = self
                .pool
                .create_buffer(width_i32, height_i32, stride, wl_shm::Format::Argb8888)
                .map_err(|error| format!("could not allocate a shared-memory buffer: {error}"))?;
            paint_dimmed_pattern(canvas, width, height, surface.pattern_index);

            let wl_surface = surface.layer.wl_surface();
            wl_surface.damage_buffer(0, 0, width_i32, height_i32);
            wl_surface.frame(queue_handle, FrameCallbackData(wl_surface.clone()));
            buffer
                .attach_to(wl_surface)
                .map_err(|error| format!("could not attach a shared-memory buffer: {error}"))?;
            surface.first_buffer_commit_at = Some(Instant::now());
            surface.layer.commit();
        }

        Ok(())
    }

    fn unmap_all(&mut self) {
        for surface in &self.surfaces {
            if !surface.closed {
                surface.layer.wl_surface().attach(None, 0, 0);
                surface.layer.commit();
            }
        }
        self.surfaces.clear();
    }

    fn report_latencies(&self) {
        for surface in &self.surfaces {
            let configure_ms = surface
                .configured_at
                .map(|configured| millis_between(surface.initial_commit_at, configured));
            let first_commit_ms = surface.configured_at.and_then(|configured| {
                surface
                    .first_buffer_commit_at
                    .map(|committed| millis_between(configured, committed))
            });
            let frame_ms = surface.first_buffer_commit_at.and_then(|committed| {
                surface
                    .frame_at
                    .map(|frame| millis_between(committed, frame))
            });
            eprintln!(
                "surface output={} configure_ms={} first_commit_ms={} frame_callback_ms={}",
                surface.output_name,
                display_latency(configure_ms),
                display_latency(first_commit_ms),
                display_latency(frame_ms),
            );
        }
    }
}

fn validate_dimensions(width: u32, height: u32, total_bytes: &mut usize) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("the compositor configured a zero-sized surface".to_owned());
    }
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(format!(
            "configured surface {width}x{height} exceeds the {MAX_DIMENSION}px safety limit"
        ));
    }
    let bytes = usize::try_from(width)
        .ok()
        .and_then(|value| value.checked_mul(usize::try_from(height).ok()?))
        .and_then(|value| value.checked_mul(4))
        .ok_or_else(|| "configured surface byte size overflowed".to_owned())?;
    *total_bytes = total_bytes
        .checked_add(bytes)
        .ok_or_else(|| "combined surface byte size overflowed".to_owned())?;
    if *total_bytes > MAX_TOTAL_BYTES {
        return Err(format!(
            "combined surface buffers exceed the {} MiB safety limit",
            MAX_TOTAL_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

fn paint_dimmed_pattern(canvas: &mut [u8], width: u32, height: u32, pattern_index: usize) {
    let width_usize = width as usize;
    let height_usize = height as usize;
    let stride = width_usize * 4;
    let accent = u8::try_from(pattern_index % 4).unwrap_or_default() * 5;
    let border = argb_bytes(52 + accent, 58, 74);
    let checker_a = argb_bytes(28 + accent, 35, 47);
    let checker_b = argb_bytes(17, 22 + accent, 31);

    // Building two scanlines keeps the full-size buffer deterministic while avoiding an expensive
    // debug-build calculation for every one of the millions of pixels on each output.
    let mut even_row = vec![0_u8; stride];
    let mut odd_row = vec![0_u8; stride];
    for (x, (even_pixel, odd_pixel)) in even_row
        .chunks_exact_mut(4)
        .zip(odd_row.chunks_exact_mut(4))
        .enumerate()
    {
        let horizontal_border = x < 2 || x >= width_usize.saturating_sub(2);
        let even_color = if horizontal_border {
            border
        } else if ((x / 48) + pattern_index).is_multiple_of(2) {
            checker_a
        } else {
            checker_b
        };
        let odd_color = if horizontal_border {
            border
        } else if even_color == checker_a {
            checker_b
        } else {
            checker_a
        };
        even_pixel.copy_from_slice(&even_color);
        odd_pixel.copy_from_slice(&odd_color);
    }
    let border_row = border.repeat(width_usize);

    for (y, row) in canvas.chunks_exact_mut(stride).enumerate() {
        let source = if y < 2 || y >= height_usize.saturating_sub(2) {
            &border_row
        } else if (y / 48).is_multiple_of(2) {
            &even_row
        } else {
            &odd_row
        };
        row.copy_from_slice(source);
    }
}

fn argb_bytes(red: u8, green: u8, blue: u8) -> [u8; 4] {
    ((u32::from(0xff_u8) << 24)
        | (u32::from(red) << 16)
        | (u32::from(green) << 8)
        | u32::from(blue))
    .to_ne_bytes()
}

fn millis_between(start: Instant, end: Instant) -> u128 {
    end.saturating_duration_since(start).as_millis()
}

fn display_latency(value: Option<u128>) -> String {
    value.map_or_else(|| "n/a".to_owned(), |milliseconds| milliseconds.to_string())
}

impl CompositorHandler for SpikeState {
    fn scale_factor_changed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        let Some(index) = self
            .surfaces
            .iter()
            .position(|probe| probe.layer.wl_surface() == surface)
        else {
            self.fail("received a frame callback for an unknown surface".to_owned());
            return;
        };
        if self.surfaces[index].frame_at.is_none() {
            self.surfaces[index].frame_at = Some(Instant::now());
        }
        if self.barriers.mark_framed(index) {
            self.outcome = Outcome::Presented;
        }
    }

    fn surface_enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for SpikeState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if self.surfaces.iter().any(|surface| surface.output == output) {
            self.fail("an output was removed while the spike was presenting".to_owned());
        }
    }
}

impl LayerShellHandler for SpikeState {
    fn closed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        layer: &LayerSurface,
    ) {
        if let Some(surface) = self.surfaces.iter_mut().find(|probe| probe.layer == *layer) {
            surface.closed = true;
        }
        self.fail("the compositor closed a layer surface".to_owned());
    }

    fn configure(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let Some(index) = self.surfaces.iter().position(|probe| probe.layer == *layer) else {
            self.fail("received a configure for an unknown layer surface".to_owned());
            return;
        };

        let surface = &mut self.surfaces[index];
        surface.configured_size = Some((
            if configure.new_size.0 == 0 {
                surface.fallback_size.0
            } else {
                configure.new_size.0
            },
            if configure.new_size.1 == 0 {
                surface.fallback_size.1
            } else {
                configure.new_size.1
            },
        ));
        if surface.configured_at.is_none() {
            surface.configured_at = Some(Instant::now());
        }

        if self.barriers.mark_configured(index)
            && let Err(error) = self.present_all(queue_handle)
        {
            self.fail(error);
        }
    }
}

impl ShmHandler for SpikeState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(SpikeState);

impl ProvidesRegistryState for SpikeState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState];
}

smithay_client_toolkit::delegate_dispatch2!(SpikeState);

#[cfg(test)]
mod tests {
    use super::{
        ArgumentError, MilestoneBarriers, Options, ParseResult, argb_bytes, paint_dimmed_pattern,
        parse_args,
    };

    #[test]
    fn keyboard_is_noninteractive_by_default() {
        assert_eq!(
            parse_args(std::iter::empty::<&str>()),
            Ok(ParseResult::Run(Options {
                keyboard_exclusive: false,
            }))
        );
    }

    #[test]
    fn keyboard_exclusive_requires_the_explicit_flag() {
        assert_eq!(
            parse_args(["--keyboard-exclusive"]),
            Ok(ParseResult::Run(Options {
                keyboard_exclusive: true,
            }))
        );
        assert_eq!(
            parse_args(["--keyboard-exclusive", "--keyboard-exclusive"]),
            Err(ArgumentError(
                "--keyboard-exclusive may be supplied only once".to_owned()
            ))
        );
    }

    #[test]
    fn configure_and_frame_barriers_are_order_independent_and_idempotent() {
        let mut barriers = MilestoneBarriers::new(3);
        assert!(!barriers.mark_configured(2));
        assert!(!barriers.mark_configured(0));
        assert!(!barriers.mark_configured(2));
        assert!(barriers.mark_configured(1));

        assert!(!barriers.mark_framed(1));
        assert!(!barriers.mark_framed(0));
        assert!(barriers.mark_framed(2));
    }

    #[test]
    fn out_of_range_milestones_do_not_complete_a_barrier() {
        let mut barriers = MilestoneBarriers::new(1);
        assert!(!barriers.mark_configured(3));
        assert!(barriers.mark_configured(0));
    }

    #[test]
    fn scanline_pattern_is_opaque_bordered_and_checkered() {
        let (width, height) = (100_u32, 100_u32);
        let mut canvas = vec![0_u8; width as usize * height as usize * 4];
        paint_dimmed_pattern(&mut canvas, width, height, 0);

        let pixel = |x: usize, y: usize| {
            let offset = (y * width as usize + x) * 4;
            &canvas[offset..offset + 4]
        };
        assert_eq!(pixel(50, 0), argb_bytes(52, 58, 74));
        assert_eq!(pixel(0, 50), argb_bytes(52, 58, 74));
        assert_ne!(pixel(20, 20), pixel(60, 20));
        assert_ne!(pixel(20, 20), pixel(20, 60));
        assert!(canvas.chunks_exact(4).all(|value| {
            u32::from_ne_bytes(value.try_into().expect("four-byte pixel")) >> 24 == 0xff
        }));
    }
}
