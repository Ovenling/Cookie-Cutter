use std::{
    collections::BTreeSet,
    io::ErrorKind,
    num::{NonZeroU64, TryFromIntError},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::owner_wake::OwnerWake;
use cookie_cutter_core::EventNotifier;

use cookie_cutter_core::{
    CapturePixels, CoreError, EditorKey, GlobalLogical, ImageMemoryBudget, ImageMemoryReservation,
    IntRect, InteractionModifiers, ObjectId, OutputSnapshot, OutputTransform, Point, Rect,
    SceneObject, ZOrderDirection, config::Config, protected_mapping_allocation_bytes,
    scene::SceneObjectPayload, shortcuts::ShortcutAction,
};
use cookie_cutter_render::Image;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState, SimpleGlobal},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{BTN_LEFT, BTN_RIGHT, PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    backend::WaylandError,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::{self, WpViewport},
    wp_viewporter::WpViewporter,
};

use super::{
    CancellationResolution, EditorCancelReason, EditorCommand, EditorEvent, EditorEventSender,
    EditorFinalizeAction, EditorOutcome, EditorRuntimeError, FinalizationLease,
    FinalizationPublication, MAX_FINALIZATION_REQUEST_ID,
    controller::{ActiveStrokePreview, ControllerAction, EditorChrome, EditorController},
    paint::{
        ArrowPreviewBackup, Banner, SurfaceComposeOutcome, capture_arrow_preview_backup,
        compose_preflighted_surface, geometry_preview_pixel_bounds, preflight_surface_compose,
        repaint_geometry_preview, repaint_stroke_segment, repaint_text_preview, repaint_toolbar,
        restore_arrow_preview,
    },
    toolbar::{ToolbarItem, ToolbarLayout},
    ui_process::{EditorPreload, PresentationProcess, PreviewRenderClient},
};
use crate::{
    PreparedCapture,
    finalize::{
        FinalizeError, FinalizedExport, finalize_export_budgeted_cancellable_with_padding,
        finalize_export_with_preview_and_padding,
    },
};
use cookie_cutter_editor_protocol::{
    CanvasState, EditorAction, EditorCommand as UiCommand, EditorControl, EditorDirection,
    fit_document_to_canvas,
};
use cookie_cutter_wayland::{
    ClipboardFailure, CoreClipboardConnection, DiscoveryError, WaylandSetupWatchdog,
    WaylandSetupWatchdogError, WaylandSetupWatchdogOutcome, connect_wayland_to_env_cancellable,
};

const NAMESPACE: &str = "cookie-cutter-editor";
const MINIMUM_MAPPING_TIMEOUT: Duration = Duration::from_secs(5);

#[allow(
    clippy::too_many_arguments,
    reason = "the editor thread entry keeps ownership, IPC, lifecycle, and memory capabilities explicit"
)]
pub(super) fn run(
    mut capture: PreparedCapture,
    config: Config,
    commands: Receiver<EditorCommand>,
    wake: OwnerWake,
    events: EditorEventSender,
    cancel_requested: Arc<AtomicBool>,
    finalization_lease: Arc<FinalizationLease>,
    unmap_confirmed: &AtomicBool,
    memory_budget: ImageMemoryBudget,
    preload: Option<EditorPreload>,
) -> Result<EditorOutcome, EditorRuntimeError> {
    config.validate()?;
    validate_capture(&capture)?;
    ensure_capture_reservation(&mut capture, &memory_budget)?;
    let (presentation_layouts, presentation_bytes) = presentation_layouts(&capture, &config)?;
    let presentation_memory = memory_budget.try_reserve(presentation_bytes)?;
    if cancel_requested.load(Ordering::Acquire) {
        return Ok(EditorOutcome::Cancelled {
            reason: EditorCancelReason::Command,
        });
    }

    let discovery_started = Instant::now();
    let mapping_timeout = Duration::from_millis(u64::from(config.capture.capture_timeout_ms))
        .max(MINIMUM_MAPPING_TIMEOUT);
    let (mut wayland, resources, core_clipboard) =
        if capture.backend == cookie_cutter_wayland::CaptureBackend::X11 {
            (None, None, None)
        } else {
            let connection =
                match connect_wayland_to_env_cancellable(mapping_timeout, &cancel_requested) {
                    Ok(connection) => connection,
                    Err(DiscoveryError::Cancelled) => {
                        return Ok(EditorOutcome::Cancelled {
                            reason: EditorCancelReason::Command,
                        });
                    }
                    Err(DiscoveryError::Timeout { .. }) => {
                        return Err(mapping_timeout_error(mapping_timeout));
                    }
                    Err(error) => return Err(EditorRuntimeError::Connect(error.to_string())),
                };
            let registry_watchdog = WaylandSetupWatchdog::arm_cancellable(
                &connection,
                mapping_timeout,
                Arc::clone(&cancel_requested),
            )
            .map_err(|error| editor_watchdog_error("registry initialization", &error))?;
            let registry_result = registry_queue_init(&connection);
            let registry_outcome = registry_watchdog
                .disarm()
                .map_err(|error| editor_watchdog_error("registry initialization", &error))?;
            if editor_setup_cancelled(registry_outcome, mapping_timeout)? {
                return Ok(EditorOutcome::Cancelled {
                    reason: EditorCancelReason::Command,
                });
            }
            let (globals, event_queue) =
                registry_result.map_err(|error| EditorRuntimeError::Registry(error.to_string()))?;
            let queue_handle = event_queue.handle();
            let compositor = CompositorState::bind(&globals, &queue_handle).map_err(|error| {
                EditorRuntimeError::MissingGlobal {
                    protocol: "wl_compositor",
                    reason: error.to_string(),
                }
            })?;
            let layer_shell = if super::USE_UI_CANVAS {
                None
            } else {
                Some(LayerShell::bind(&globals, &queue_handle).map_err(|error| {
                    EditorRuntimeError::MissingGlobal {
                        protocol: "zwlr_layer_shell_v1",
                        reason: error.to_string(),
                    }
                })?)
            };
            let shm = Shm::bind(&globals, &queue_handle).map_err(|error| {
                EditorRuntimeError::MissingGlobal {
                    protocol: "wl_shm",
                    reason: error.to_string(),
                }
            })?;
            let viewporter = SimpleGlobal::<WpViewporter, 1>::bind(&globals, &queue_handle)
                .map_err(|error| EditorRuntimeError::MissingGlobal {
                    protocol: "wp_viewporter",
                    reason: error.to_string(),
                })?;
            let core_clipboard = CoreClipboardConnection::from_globals(&connection, &globals);
            let resources = WaylandResources {
                queue_handle: queue_handle.clone(),
                compositor: compositor.clone(),
                registry_state: RegistryState::new(&globals),
                output_state: OutputState::new(&globals, &queue_handle),
                seat_state: SeatState::new(&globals, &queue_handle),
                shm,
                viewporter,
            };
            (
                Some((connection, event_queue, compositor, layer_shell)),
                Some(resources),
                core_clipboard,
            )
        };
    let mut initial_config = config.clone();
    if capture.imported_image.is_some() {
        // This option governs desktop captures; imported images remain ready to export.
        initial_config.capture.select_all_screens_by_default = true;
    }
    let mut controller = EditorController::new_with_capture_regions(
        &initial_config,
        capture
            .outputs
            .iter()
            .map(|output| output.snapshot.logical_rect)
            .collect(),
    )?;
    controller.set_region_targets(capture.region_targets.clone());
    let mut state = EditorState {
        wl: resources,
        region_lookup: capture.region_lookup.take(),
        capture: Arc::new(capture),
        presentation_layouts,
        controller,
        config,
        commands,
        wake,
        events,
        cancel_requested,
        finalization_lease,
        surfaces: Vec::new(),
        watched_outputs: Vec::new(),
        selected_seat: None,
        pointer: None,
        keyboard: None,
        core_clipboard,
        current_input_serial: None,
        keyboard_super: false,
        last_click: None,
        active_click: None,
        barriers: PresentationBarriers::new(0),
        monitoring_topology: false,
        mapped: false,
        canvas_ready: false,
        ui_toolbar_ready: false,
        mapping_timeout,
        mapping_deadline: None,
        banner: Banner::None,
        finalization_error: None,
        export_worker: None,
        save_path_for_next_finalization: None,
        export_padding_pixels: 0,
        pending_finalization: None,
        next_request_id: Some(NonZeroU64::new(1).expect("one is nonzero")),
        completion: Completion::Running,
        ui_toolbar: None,
        ui_text_state: None,
        memory_budget,
        _presentation_memory: presentation_memory,
    };

    if let Some(lookup) = &mut state.region_lookup {
        lookup.provide_pixels(Arc::clone(&state.capture), state.memory_budget.clone());
    }

    if let Some((connection, event_queue, _, _)) = &mut wayland {
        let output_watchdog = WaylandSetupWatchdog::arm_cancellable(
            connection,
            mapping_timeout,
            Arc::clone(&state.cancel_requested),
        )
        .map_err(|error| editor_watchdog_error("initial output enumeration", &error))?;
        let output_roundtrip = event_queue.roundtrip(&mut state);
        let output_outcome = output_watchdog
            .disarm()
            .map_err(|error| editor_watchdog_error("initial output enumeration", &error))?;
        if editor_setup_cancelled(output_outcome, mapping_timeout)? {
            state.cancel(EditorCancelReason::Command);
            return state.into_result();
        }
        output_roundtrip.map_err(|error| EditorRuntimeError::Wayland {
            operation: "initial output enumeration",
            reason: error.to_string(),
        })?;
    }

    eprintln!(
        "Cookie Cutter editor setup: discovery_ms={:.1}",
        discovery_started.elapsed().as_secs_f64() * 1_000.0
    );
    let setup_started = Instant::now();
    let setup_result = (|| {
        state.handle_commands()?;
        if !state.is_running() {
            return Ok(());
        }
        if let Some((_, queue, compositor, shell)) = &wayland {
            state.bind_input(&queue.handle())?;
            state.create_surfaces(compositor, shell.as_ref(), &queue.handle())?;
        } else {
            // The X11 helper checks the exact RandR layout before mapping,
            // owns input and closes on any later layout change.
            state.canvas_ready = true;
            state.mapping_deadline = Some(Instant::now() + mapping_timeout);
        }
        state.ui_toolbar = Some(
            PresentationProcess::spawn(
                &state.capture,
                &state.config,
                state.controller.active_tool(),
                &state.memory_budget,
                preload,
            )
            .map_err(|reason| EditorRuntimeError::Presentation {
                output: "egui toolbar".to_owned(),
                reason,
            })?,
        );
        state.sync_ui_canvas()?;
        state.update_region_targets()?;
        state.monitoring_topology = true;
        eprintln!(
            "Cookie Cutter editor setup: surfaces={} outputs={} session_ms={:.1}",
            state.surfaces.len(),
            state.capture.presentations.len(),
            setup_started.elapsed().as_secs_f64() * 1_000.0
        );
        Ok(())
    })();
    if let Err(error) = setup_result {
        state.fail(error);
    } else if let Err(error) = drive(wayland.as_mut().map(|(_, queue, _, _)| queue), &mut state) {
        state.fail(error);
    }

    state.teardown();
    // Dropping the presentation process above waits for the helper to exit.
    // On X11 that also tears down every surface and both input grabs.
    if let Some((_, event_queue, _, _)) = wayland
        && let Err(error) = event_queue.flush()
    {
        state.fail_teardown(EditorRuntimeError::Wayland {
            operation: "editor unmap flush",
            reason: error.to_string(),
        });
    } else {
        unmap_confirmed.store(true, Ordering::Release);
    }
    state.join_export_worker_after_unmap();
    state.into_result()
}

fn editor_setup_cancelled(
    outcome: WaylandSetupWatchdogOutcome,
    timeout: Duration,
) -> Result<bool, EditorRuntimeError> {
    match outcome {
        WaylandSetupWatchdogOutcome::Disarmed => Ok(false),
        WaylandSetupWatchdogOutcome::Cancelled => Ok(true),
        WaylandSetupWatchdogOutcome::TimedOut => Err(mapping_timeout_error(timeout)),
        WaylandSetupWatchdogOutcome::SocketShutdownFailed {
            interruption,
            error,
        } => Err(EditorRuntimeError::Wayland {
            operation: "setup interruption",
            reason: format!(
                "could not interrupt the Wayland setup socket after {interruption:?}: {error}"
            ),
        }),
    }
}

fn editor_watchdog_error(
    operation: &'static str,
    error: &WaylandSetupWatchdogError,
) -> EditorRuntimeError {
    EditorRuntimeError::Wayland {
        operation,
        reason: error.to_string(),
    }
}

fn mapping_timeout_error(timeout: Duration) -> EditorRuntimeError {
    EditorRuntimeError::MappingTimeout {
        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
    }
}

fn drive(
    mut queue: Option<&mut wayland_client::EventQueue<EditorState>>,
    state: &mut EditorState,
) -> Result<(), EditorRuntimeError> {
    while state.is_running() {
        // Drain before consuming queues: a producer arriving afterward leaves
        // either queued work for this turn or a readable descriptor for the next.
        state
            .wake
            .drain()
            .map_err(|error| editor_wake_error(&error))?;
        if let Some(toolbar) = &state.ui_toolbar {
            toolbar
                .wake_source()
                .drain()
                .map_err(|error| editor_wake_error(&error))?;
        }
        state.handle_commands()?;
        if let Some(event_queue) = queue.as_deref_mut() {
            event_queue
                .dispatch_pending(state)
                .map_err(|error| EditorRuntimeError::Wayland {
                    operation: "event dispatch",
                    reason: error.to_string(),
                })?;
            state.retry_released_buffers(&event_queue.handle())?;
        }
        if !state.is_running() {
            break;
        }
        state.handle_commands()?;
        state.poll_export_worker()?;
        if !state.is_running() {
            break;
        }
        state.update_region_targets()?;
        state.check_mapping_timeout();
        if !state.is_running() {
            break;
        }

        let read_guard = if let Some(event_queue) = queue.as_deref() {
            event_queue
                .flush()
                .map_err(|error| EditorRuntimeError::Wayland {
                    operation: "request flush",
                    reason: error.to_string(),
                })?;
            let Some(read_guard) = event_queue.prepare_read() else {
                continue;
            };
            Some(read_guard)
        } else {
            None
        };
        let timeout = editor_wait_timeout(state.mapping_deadline, Instant::now())
            .map(duration_to_timespec)
            .transpose()
            .map_err(|error| EditorRuntimeError::Wayland {
                operation: "event poll timeout conversion",
                reason: error.to_string(),
            })?;
        let (readiness, wake_failed) = {
            let toolbar_wake = state
                .ui_toolbar
                .as_ref()
                .map(PresentationProcess::wake_source);
            let mut descriptors = [
                queue.as_deref().map_or_else(
                    || PollFd::new(&state.wake, PollFlags::IN),
                    |q| PollFd::new(q, PollFlags::IN),
                ),
                PollFd::new(&state.wake, PollFlags::IN),
                PollFd::new(toolbar_wake.unwrap_or(&state.wake), PollFlags::IN),
                PollFd::new(
                    state
                        .region_lookup
                        .as_ref()
                        .map_or(&state.wake, |lookup| lookup.wake_source()),
                    PollFlags::IN,
                ),
            ];
            let count = if state.region_lookup.is_some() {
                4
            } else if toolbar_wake.is_some() {
                3
            } else {
                2
            };
            let poll_fds = &mut descriptors[usize::from(queue.is_none())..count];
            match poll(poll_fds, timeout.as_ref()) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => {
                    drop(read_guard);
                    continue;
                }
                Err(error) => {
                    return Err(EditorRuntimeError::Wayland {
                        operation: "event poll",
                        reason: error.to_string(),
                    });
                }
            }
            (
                if queue.is_some() {
                    poll_fds[0].revents()
                } else {
                    PollFlags::empty()
                },
                poll_fds[usize::from(queue.is_some())..].iter().any(|fd| {
                    fd.revents()
                        .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
                }),
            )
        };
        if wake_failed {
            return Err(EditorRuntimeError::Wayland {
                operation: "editor wake poll",
                reason: "wake channel closed".to_owned(),
            });
        }
        let Some(read_guard) = read_guard else {
            continue;
        };
        if readiness.contains(PollFlags::IN) {
            match read_guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => {
                    return Err(EditorRuntimeError::Wayland {
                        operation: "event socket read",
                        reason: error.to_string(),
                    });
                }
            }
        } else {
            drop(read_guard);
            if !readiness.is_empty() {
                return Err(EditorRuntimeError::Wayland {
                    operation: "event socket poll",
                    reason: format!("unexpected readiness {readiness:?}"),
                });
            }
        }
    }
    Ok(())
}

fn editor_wake_error(error: &std::io::Error) -> EditorRuntimeError {
    EditorRuntimeError::Wayland {
        operation: "editor wake drain",
        reason: error.to_string(),
    }
}

fn editor_wait_timeout(mapping_deadline: Option<Instant>, now: Instant) -> Option<Duration> {
    mapping_deadline.map(|deadline| deadline.saturating_duration_since(now))
}

fn duration_to_timespec(duration: Duration) -> Result<Timespec, TryFromIntError> {
    Ok(Timespec {
        tv_sec: duration.as_secs().try_into()?,
        tv_nsec: duration.subsec_nanos().into(),
    })
}

fn validate_capture(capture: &PreparedCapture) -> Result<(), EditorRuntimeError> {
    if capture.outputs.is_empty() {
        return Err(EditorRuntimeError::OutputSetMismatch {
            reason: "the prepared capture contains no outputs".to_owned(),
        });
    }
    if capture.presentations.len() != capture.outputs.len() {
        return Err(EditorRuntimeError::OutputSetMismatch {
            reason: format!(
                "the prepared capture has {} sources but {} presentation outputs",
                capture.outputs.len(),
                capture.presentations.len()
            ),
        });
    }
    let mut ids = BTreeSet::new();
    for (output, presentation) in capture.outputs.iter().zip(&capture.presentations) {
        output
            .snapshot
            .validate()
            .map_err(EditorRuntimeError::Interaction)?;
        presentation
            .logical_rect
            .min
            .validate()
            .map_err(EditorRuntimeError::Interaction)?;
        presentation
            .logical_rect
            .max
            .validate()
            .map_err(EditorRuntimeError::Interaction)?;
        if presentation.logical_rect.is_empty() {
            return Err(EditorRuntimeError::OutputSetMismatch {
                reason: format!(
                    "presentation output {} has empty physical geometry",
                    presentation.output_name
                ),
            });
        }
        if presentation.output_name != output.snapshot.stable_id {
            return Err(EditorRuntimeError::OutputSetMismatch {
                reason: format!(
                    "source {} does not match presentation output {}",
                    output.snapshot.stable_id, presentation.output_name
                ),
            });
        }
        if let Some(document_rect) = presentation.document_rect
            && document_rect != output.snapshot.logical_rect
        {
            return Err(EditorRuntimeError::OutputSetMismatch {
                reason: format!(
                    "presentation output {} maps a different document rectangle",
                    presentation.output_name
                ),
            });
        }
        if !ids.insert(presentation.output_name.as_str()) {
            return Err(EditorRuntimeError::OutputSetMismatch {
                reason: format!(
                    "the prepared capture repeats output {}",
                    presentation.output_name
                ),
            });
        }
    }
    Ok(())
}

fn presentation_layouts(
    capture: &PreparedCapture,
    config: &Config,
) -> Result<(Vec<PresentationBufferLayout>, u64), EditorRuntimeError> {
    let maximum_dimension = config.limits.maximum_image_dimension;
    let maximum_memory = config.limits.maximum_image_memory_bytes();
    let mut aggregate = 0_u64;
    let mut maximum_compose_scratch = 0_u64;
    let mut layouts = Vec::with_capacity(capture.outputs.len());
    for output in &capture.outputs {
        let capture_width = output.image.width();
        let capture_height = output.image.height();
        if capture_width > maximum_dimension || capture_height > maximum_dimension {
            return Err(EditorRuntimeError::Presentation {
                output: output.snapshot.stable_id.clone(),
                reason: format!(
                    "presentation buffer {capture_width}x{capture_height} exceeds the {maximum_dimension} pixel limit"
                ),
            });
        }
        if super::USE_UI_CANVAS {
            continue;
        }
        let (width, height) = (capture_width, capture_height);
        let layout = PresentationBufferLayout::new(width, height).map_err(|reason| {
            EditorRuntimeError::Presentation {
                output: output.snapshot.stable_id.clone(),
                reason: reason.to_owned(),
            }
        })?;
        let pool_bytes =
            u64::try_from(layout.pool_len).map_err(|_| EditorRuntimeError::Presentation {
                output: output.snapshot.stable_id.clone(),
                reason: "presentation pool does not fit the memory counter".to_owned(),
            })?;
        aggregate = reserve_presentation_memory(aggregate, pool_bytes, maximum_memory).map_err(
            |error| EditorRuntimeError::Presentation {
                output: output.snapshot.stable_id.clone(),
                reason: match error {
                    PresentationBudgetError::Overflow => {
                        "aggregate presentation memory overflowed".to_owned()
                    }
                    PresentationBudgetError::Exceeded { required } => format!(
                        "aligned presentation pools need {required} bytes, above the {maximum_memory} byte limit"
                    ),
                },
            },
        )?;
        if !super::USE_UI_CANVAS {
            maximum_compose_scratch =
                maximum_compose_scratch.max(u64::try_from(layout.buffer_len).map_err(|_| {
                    EditorRuntimeError::Presentation {
                        output: output.snapshot.stable_id.clone(),
                        reason: "compose scratch does not fit the memory counter".to_owned(),
                    }
                })?);
        }
        layouts.push(layout);
    }
    let resident = reserve_presentation_memory(
        aggregate,
        maximum_compose_scratch,
        maximum_memory,
    )
    .map_err(|error| EditorRuntimeError::Presentation {
        output: "all outputs".to_owned(),
        reason: match error {
            PresentationBudgetError::Overflow => {
                "presentation pools plus compose scratch overflowed".to_owned()
            }
            PresentationBudgetError::Exceeded { required } => format!(
                "presentation pools plus compose scratch need {required} bytes, above the {maximum_memory} byte limit"
            ),
        },
    })?;
    Ok((layouts, resident))
}

fn ensure_capture_reservation(
    capture: &mut PreparedCapture,
    memory_budget: &ImageMemoryBudget,
) -> Result<(), EditorRuntimeError> {
    if let Some(reservation) = capture.memory_reservation() {
        if !memory_budget.owns(&reservation) {
            return Err(EditorRuntimeError::Interaction(CoreError::InvalidCommand(
                "prepared capture belongs to a different image-memory budget",
            )));
        }
        return Ok(());
    }
    capture.memory_reservation = Some(memory_budget.try_reserve(capture.image_bytes())?);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentationBudgetError {
    Overflow,
    Exceeded { required: u64 },
}

fn reserve_presentation_memory(
    current: u64,
    pool_bytes: u64,
    maximum: u64,
) -> Result<u64, PresentationBudgetError> {
    let required = current
        .checked_add(pool_bytes)
        .ok_or(PresentationBudgetError::Overflow)?;
    if required > maximum {
        return Err(PresentationBudgetError::Exceeded { required });
    }
    Ok(required)
}

fn exact_surface_pool(shm: &Shm, layout: PresentationBufferLayout) -> Result<SlotPool, String> {
    let pool = SlotPool::new(layout.pool_len, shm)
        .map_err(|error| format!("could not create presentation shared-memory pool: {error}"))?;
    if pool.len() != layout.pool_len {
        return Err(format!(
            "presentation pool has {} bytes instead of the bounded {} bytes",
            pool.len(),
            layout.pool_len
        ));
    }
    Ok(pool)
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent Wayland, egui, lifecycle, and mapping milestones advance separately"
)]
struct EditorState {
    wl: Option<WaylandResources>,
    capture: Arc<PreparedCapture>,
    region_lookup: Option<Box<crate::window_targets::WindowLookup>>,
    presentation_layouts: Vec<PresentationBufferLayout>,
    controller: EditorController,
    config: Config,
    commands: Receiver<EditorCommand>,
    wake: OwnerWake,
    events: EditorEventSender,
    cancel_requested: Arc<AtomicBool>,
    finalization_lease: Arc<FinalizationLease>,
    surfaces: Vec<EditorSurface>,
    // Output identity must survive independently of optional native surfaces.
    watched_outputs: Vec<(usize, wl_output::WlOutput)>,
    selected_seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    core_clipboard: Option<CoreClipboardConnection>,
    current_input_serial: Option<u32>,
    keyboard_super: bool,
    last_click: Option<PointerClick>,
    active_click: Option<PointerClick>,
    barriers: PresentationBarriers,
    monitoring_topology: bool,
    mapped: bool,
    canvas_ready: bool,
    ui_toolbar_ready: bool,
    mapping_timeout: Duration,
    mapping_deadline: Option<Instant>,
    banner: Banner,
    finalization_error: Option<String>,
    export_worker: Option<ExportWorker>,
    save_path_for_next_finalization: Option<PathBuf>,
    export_padding_pixels: u32,
    pending_finalization: Option<PendingFinalization>,
    next_request_id: Option<NonZeroU64>,
    completion: Completion,
    ui_toolbar: Option<PresentationProcess>,
    ui_text_state: Option<(String, usize, String)>,
    memory_budget: ImageMemoryBudget,
    _presentation_memory: ImageMemoryReservation,
}

struct WaylandResources {
    queue_handle: QueueHandle<EditorState>,
    compositor: CompositorState,
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    viewporter: SimpleGlobal<WpViewporter, 1>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PointerClick {
    time: u32,
    point: Point<GlobalLogical>,
}

const DOUBLE_CLICK_MILLISECONDS: u32 = 500;
const DOUBLE_CLICK_DISTANCE_SQUARED: f64 = 16.0;

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent protocol milestones and redraw flags can advance in different orders"
)]
struct EditorSurface {
    output: wl_output::WlOutput,
    output_name: String,
    capture_index: usize,
    expected_size: (u32, u32),
    layer: LayerSurface,
    viewport: WpViewport,
    // One exact-sized pool and one reusable buffer bound resident presentation
    // memory. The pool cannot grow because repainting never allocates a second
    // slot while the compositor owns the first one.
    pool: SlotPool,
    buffer: Option<Buffer>,
    layout: PresentationBufferLayout,
    pacer: FramePacer,
    stroke_tail: Option<Point<GlobalLogical>>,
    pending_stroke: Option<ActiveStrokePreview>,
    stroke_finishing: bool,
    pending_geometry: Option<SceneObject>,
    geometry_base: Option<GeometryPreviewBase>,
    geometry_finishing: bool,
    text_base: Option<TextPreviewBase>,
    configured: bool,
    first_committed: bool,
    first_frame: bool,
    closed: bool,
}

struct GeometryPreviewBase {
    pixels: Option<Image>,
    arrow_backup: Option<ArrowPreviewBackup>,
    painted_bounds: Option<IntRect<CapturePixels>>,
    _memory: Option<ImageMemoryReservation>,
}

fn union_pixel_bounds(
    left: Option<IntRect<CapturePixels>>,
    right: Option<IntRect<CapturePixels>>,
) -> Option<IntRect<CapturePixels>> {
    match (left, right) {
        (Some(left), Some(right)) => IntRect::new(
            left.min_x.min(right.min_x),
            left.min_y.min(right.min_y),
            left.max_x.max(right.max_x),
            left.max_y.max(right.max_y),
        )
        .ok(),
        (Some(bounds), None) | (None, Some(bounds)) => Some(bounds),
        (None, None) => None,
    }
}

fn copy_pixel_bounds(
    target: &mut [u8],
    source: &[u8],
    image_width: u32,
    bounds: IntRect<CapturePixels>,
) -> Result<(), EditorRuntimeError> {
    let width = usize::try_from(image_width).map_err(|error| EditorRuntimeError::Presentation {
        output: "geometry preview".to_owned(),
        reason: format!("image width did not fit the address space: {error}"),
    })?;
    let min_x =
        usize::try_from(bounds.min_x).map_err(|error| EditorRuntimeError::Presentation {
            output: "geometry preview".to_owned(),
            reason: format!("dirty minimum x was invalid: {error}"),
        })?;
    let max_x =
        usize::try_from(bounds.max_x).map_err(|error| EditorRuntimeError::Presentation {
            output: "geometry preview".to_owned(),
            reason: format!("dirty maximum x was invalid: {error}"),
        })?;
    let min_y =
        usize::try_from(bounds.min_y).map_err(|error| EditorRuntimeError::Presentation {
            output: "geometry preview".to_owned(),
            reason: format!("dirty minimum y was invalid: {error}"),
        })?;
    let max_y =
        usize::try_from(bounds.max_y).map_err(|error| EditorRuntimeError::Presentation {
            output: "geometry preview".to_owned(),
            reason: format!("dirty maximum y was invalid: {error}"),
        })?;
    for y in min_y..max_y {
        let start = y
            .checked_mul(width)
            .and_then(|pixel| pixel.checked_add(min_x))
            .and_then(|pixel| pixel.checked_mul(4))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: "geometry preview".to_owned(),
                reason: "dirty row offset overflowed".to_owned(),
            })?;
        let end = y
            .checked_mul(width)
            .and_then(|pixel| pixel.checked_add(max_x))
            .and_then(|pixel| pixel.checked_mul(4))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: "geometry preview".to_owned(),
                reason: "dirty row end overflowed".to_owned(),
            })?;
        let destination =
            target
                .get_mut(start..end)
                .ok_or_else(|| EditorRuntimeError::Presentation {
                    output: "geometry preview".to_owned(),
                    reason: "dirty destination row exceeded the canvas".to_owned(),
                })?;
        let source = source
            .get(start..end)
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: "geometry preview".to_owned(),
                reason: "dirty source row exceeded the snapshot".to_owned(),
            })?;
        destination.copy_from_slice(source);
    }
    Ok(())
}

struct TextPreviewBase {
    object_id: ObjectId,
    pixels: Image,
    _memory: ImageMemoryReservation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PresentationBufferLayout {
    width: i32,
    height: i32,
    stride: i32,
    buffer_len: usize,
    pool_len: usize,
}

impl PresentationBufferLayout {
    fn new(width: u32, height: u32) -> Result<Self, &'static str> {
        if width == 0 || height == 0 {
            return Err("presentation buffer dimensions must be non-zero");
        }
        let width_i32 =
            i32::try_from(width).map_err(|_| "presentation buffer width exceeds wl_shm limits")?;
        let height_i32 = i32::try_from(height)
            .map_err(|_| "presentation buffer height exceeds wl_shm limits")?;
        let stride = width_i32
            .checked_mul(4)
            .ok_or("presentation buffer stride overflowed")?;
        let buffer_len_u64 = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("presentation buffer byte length overflowed")?;
        let buffer_len = usize::try_from(buffer_len_u64)
            .map_err(|_| "presentation buffer does not fit the address space")?;
        let pool_len = buffer_len
            .checked_add(63)
            .map(|length| length & !63)
            .ok_or("presentation pool alignment overflowed")?;
        // SCTK forwards the pool length through the signed wl_shm protocol
        // field, so reject it before its internal conversion can truncate.
        if pool_len > i32::MAX as usize {
            return Err("presentation pool exceeds wl_shm limits");
        }
        Ok(Self {
            width: width_i32,
            height: height_i32,
            stride,
            buffer_len,
            pool_len,
        })
    }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent compositor ownership and prioritized redraw classes coalesce separately"
)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FramePacer {
    frame_pending: bool,
    redraw_pending: bool,
    stroke_redraw_pending: bool,
    geometry_redraw_pending: bool,
    text_redraw_pending: bool,
    toolbar_redraw_pending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingDraw {
    Full,
    Stroke,
    Geometry,
    Text,
    Toolbar,
}

impl FramePacer {
    fn request_draw(&mut self, buffer_available: bool) -> bool {
        if self.frame_pending || !buffer_available {
            self.redraw_pending = true;
            self.stroke_redraw_pending = false;
            self.geometry_redraw_pending = false;
            self.text_redraw_pending = false;
            self.toolbar_redraw_pending = false;
            return false;
        }
        self.redraw_pending = false;
        self.stroke_redraw_pending = false;
        self.geometry_redraw_pending = false;
        self.text_redraw_pending = false;
        self.toolbar_redraw_pending = false;
        true
    }

    fn request_geometry_draw(&mut self, buffer_available: bool) -> bool {
        if self.frame_pending || !buffer_available {
            if !self.redraw_pending && !self.stroke_redraw_pending {
                self.geometry_redraw_pending = true;
                self.text_redraw_pending = false;
            }
            return false;
        }
        self.geometry_redraw_pending = false;
        self.text_redraw_pending = false;
        true
    }

    fn request_stroke_draw(&mut self, buffer_available: bool) -> bool {
        if self.frame_pending || !buffer_available {
            if !self.redraw_pending {
                self.stroke_redraw_pending = true;
                self.geometry_redraw_pending = false;
                self.text_redraw_pending = false;
            }
            return false;
        }
        self.stroke_redraw_pending = false;
        self.geometry_redraw_pending = false;
        self.text_redraw_pending = false;
        true
    }

    fn request_text_draw(&mut self, buffer_available: bool) -> bool {
        if self.frame_pending || !buffer_available {
            if !self.redraw_pending && !self.stroke_redraw_pending && !self.geometry_redraw_pending
            {
                self.text_redraw_pending = true;
            }
            return false;
        }
        self.text_redraw_pending = false;
        true
    }

    fn request_toolbar_draw(&mut self, buffer_available: bool) -> bool {
        if self.frame_pending || !buffer_available {
            if !self.redraw_pending
                && !self.stroke_redraw_pending
                && !self.geometry_redraw_pending
                && !self.text_redraw_pending
            {
                self.toolbar_redraw_pending = true;
            }
            return false;
        }
        self.toolbar_redraw_pending = false;
        true
    }

    fn mark_dirty(&mut self) {
        self.redraw_pending = true;
        self.stroke_redraw_pending = false;
        self.geometry_redraw_pending = false;
        self.text_redraw_pending = false;
        self.toolbar_redraw_pending = false;
    }

    fn mark_stroke_dirty(&mut self) {
        if !self.redraw_pending {
            self.stroke_redraw_pending = true;
            self.geometry_redraw_pending = false;
            self.text_redraw_pending = false;
        }
    }

    fn mark_geometry_dirty(&mut self) {
        if !self.redraw_pending && !self.stroke_redraw_pending && !self.geometry_redraw_pending {
            self.geometry_redraw_pending = true;
            self.text_redraw_pending = false;
        }
    }

    fn mark_text_dirty(&mut self) {
        if !self.redraw_pending
            && !self.stroke_redraw_pending
            && !self.geometry_redraw_pending
            && !self.text_redraw_pending
        {
            self.text_redraw_pending = true;
        }
    }

    fn mark_toolbar_dirty(&mut self) {
        if !self.redraw_pending
            && !self.stroke_redraw_pending
            && !self.geometry_redraw_pending
            && !self.text_redraw_pending
        {
            self.toolbar_redraw_pending = true;
        }
    }

    fn committed(&mut self) {
        self.frame_pending = true;
    }

    fn frame_done(&mut self) {
        self.frame_pending = false;
    }

    fn pending_draw(self) -> Option<PendingDraw> {
        if self.frame_pending {
            None
        } else if self.redraw_pending {
            Some(PendingDraw::Full)
        } else if self.stroke_redraw_pending {
            Some(PendingDraw::Stroke)
        } else if self.geometry_redraw_pending {
            Some(PendingDraw::Geometry)
        } else if self.text_redraw_pending {
            Some(PendingDraw::Text)
        } else if self.toolbar_redraw_pending {
            Some(PendingDraw::Toolbar)
        } else {
            None
        }
    }
}

#[derive(Debug)]
struct PendingFinalization {
    request_id: u64,
    action: EditorFinalizeAction,
    input_serial: Option<u32>,
    core_claim_started: bool,
    _exports: Vec<Arc<FinalizedExport>>,
}

#[derive(Debug)]
struct ExportWorker {
    request_id: u64,
    action: EditorFinalizeAction,
    save_path: Option<PathBuf>,
    input_serial: Option<u32>,
    cancel: Arc<AtomicBool>,
    completed: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<Vec<FinalizedExport>, FinalizeError>>>,
}

struct ExportCompletionWake {
    completed: Arc<AtomicBool>,
    wake: EventNotifier,
}

impl Drop for ExportCompletionWake {
    fn drop(&mut self) {
        // JoinHandle::is_finished may still be false when the wake is consumed.
        // Publish completion first so that this final notification cannot be lost.
        self.completed.store(true, Ordering::Release);
        self.wake.notify();
    }
}

impl ExportWorker {
    fn is_finished(&self) -> bool {
        self.completed.load(Ordering::Acquire)
            || self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    fn join(mut self) -> Result<CompletedExport, EditorRuntimeError> {
        let result = self
            .thread
            .take()
            .ok_or_else(|| EditorRuntimeError::Finalization {
                stage: "export worker join",
                reason: "the export worker was already joined".to_owned(),
            })?
            .join()
            .map_err(|_| EditorRuntimeError::Finalization {
                stage: "export worker join",
                reason: "the export worker panicked".to_owned(),
            })?;
        Ok(CompletedExport {
            request_id: self.request_id,
            action: self.action,
            save_path: self.save_path.take(),
            input_serial: self.input_serial,
            cancelled: self.cancel.load(Ordering::Acquire),
            result,
        })
    }
}

impl Drop for ExportWorker {
    fn drop(&mut self) {
        self.request_cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Debug)]
struct CompletedExport {
    request_id: u64,
    action: EditorFinalizeAction,
    save_path: Option<PathBuf>,
    input_serial: Option<u32>,
    cancelled: bool,
    result: Result<Vec<FinalizedExport>, FinalizeError>,
}

#[derive(Debug)]
enum Completion {
    Running,
    Cancelled(EditorCancelReason),
    Finalize,
    Failed(EditorRuntimeError),
}

#[derive(Debug)]
struct PresentationBarriers {
    configured: Vec<bool>,
    first_frame: Vec<bool>,
}

impl PresentationBarriers {
    fn new(surface_count: usize) -> Self {
        Self {
            configured: vec![false; surface_count],
            first_frame: vec![false; surface_count],
        }
    }

    fn mark_configured(&mut self, index: usize) -> bool {
        mark_barrier(&mut self.configured, index)
    }

    fn mark_first_frame(&mut self, index: usize) -> bool {
        mark_barrier(&mut self.first_frame, index)
    }
}

fn mark_barrier(barrier: &mut [bool], index: usize) -> bool {
    if let Some(entry) = barrier.get_mut(index) {
        *entry = true;
    }
    !barrier.is_empty() && barrier.iter().all(|entry| *entry)
}

fn validate_acknowledgment(
    pending_request_id: Option<u64>,
    request_id: u64,
) -> Result<(), EditorRuntimeError> {
    match pending_request_id {
        None => Err(EditorRuntimeError::UnexpectedFinalizationAck { request_id }),
        Some(expected_request_id) if expected_request_id != request_id => {
            Err(EditorRuntimeError::MismatchedFinalizationAck {
                request_id,
                expected_request_id,
            })
        }
        Some(_) => Ok(()),
    }
}

fn advance_finalization_request_id(current: NonZeroU64) -> Option<NonZeroU64> {
    (current.get() < MAX_FINALIZATION_REQUEST_ID)
        .then(|| NonZeroU64::new(current.get() + 1).expect("a positive increment stays nonzero"))
}

fn pointer_input_serial(kind: &PointerEventKind) -> Option<u32> {
    match kind {
        PointerEventKind::Press { serial, .. } | PointerEventKind::Release { serial, .. } => {
            Some(*serial)
        }
        _ => None,
    }
}

fn finalization_input_serial(
    action: EditorFinalizeAction,
    current_input_serial: Option<u32>,
) -> Option<u32> {
    (action == EditorFinalizeAction::Copy)
        .then_some(current_input_serial)
        .flatten()
}

fn core_claim_correlation_is_valid(
    expected_request_id: u64,
    action: EditorFinalizeAction,
    core_claim_started: bool,
    request_id: u64,
) -> bool {
    expected_request_id == request_id && action == EditorFinalizeAction::Copy && !core_claim_started
}

#[allow(
    clippy::too_many_arguments,
    reason = "the isolated export worker receives explicit correlation, destination, payload, policy, and budget values"
)]
fn spawn_export_worker(
    request_id: u64,
    action: EditorFinalizeAction,
    padding_pixels: u32,
    save_path: Option<PathBuf>,
    input_serial: Option<u32>,
    capture: Arc<PreparedCapture>,
    document: cookie_cutter_core::EditorDocument,
    config: Config,
    memory_budget: ImageMemoryBudget,
    preview: Option<PreviewRenderClient>,
    wake: EventNotifier,
) -> Result<ExportWorker, std::io::Error> {
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let completed = Arc::new(AtomicBool::new(false));
    let worker_completed = Arc::clone(&completed);
    let thread = thread::Builder::new()
        .name("cookie-cutter-export".to_owned())
        .spawn(move || {
            let _completion = ExportCompletionWake {
                completed: worker_completed,
                wake,
            };
            crate::finalize::finalize_region_exports(
                &document,
                action.separate_regions(),
                |group| {
                    if let Some(preview) = &preview {
                        return finalize_export_with_preview_and_padding(
                            &capture,
                            group,
                            &config,
                            &memory_budget,
                            &worker_cancel,
                            padding_pixels,
                            |plan, memory| {
                                preview.render(request_id, plan, group, memory, &worker_cancel)
                            },
                        );
                    }
                    finalize_export_budgeted_cancellable_with_padding(
                        &capture,
                        group,
                        &config,
                        &memory_budget,
                        &worker_cancel,
                        padding_pixels,
                    )
                },
            )
        })?;
    Ok(ExportWorker {
        request_id,
        action,
        save_path,
        input_serial,
        cancel,
        completed,
        thread: Some(thread),
    })
}

fn editor_notice(banner: Banner, reason: Option<&str>) -> Option<String> {
    match banner {
        Banner::None => None,
        Banner::SelectRegion => Some("Select an area before finishing the image.".to_owned()),
        Banner::FinalizationFailed => Some(format!(
            "Could not finish the image: {}. Your edits are still here; you can try again.",
            reason.unwrap_or("the action failed")
        )),
    }
}

fn editor_export_geometry(
    capture: &PreparedCapture,
    undimmed_regions: &[Rect<GlobalLogical>],
    padding: u32,
) -> (u32, Vec<Rect<GlobalLogical>>) {
    let outputs = capture
        .outputs
        .iter()
        .map(|output| output.snapshot.clone())
        .collect::<Vec<_>>();
    let geometry =
        cookie_cutter_core::export::capture_region_geometry(undimmed_regions, &outputs, padding)
            .ok();
    let scale = geometry
        .as_ref()
        .map_or(120, |geometry| geometry.export_scale_120);
    let padded = if padding == 0 {
        Vec::new()
    } else {
        geometry.map_or_else(Vec::new, |geometry| geometry.clipped_regions_gls)
    };
    (scale, padded)
}

impl EditorState {
    fn bind_input(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), EditorRuntimeError> {
        let wl = self.wl.as_mut().expect("Wayland seat");
        let seat = wl
            .seat_state
            .seats()
            .find(|seat| {
                wl.seat_state
                    .info(seat)
                    .is_some_and(|info| info.has_pointer && info.has_keyboard)
            })
            .ok_or(EditorRuntimeError::MissingInputSeat)?;
        if super::USE_UI_CANVAS {
            // GDK owns the input connection and its serials. Keep seat identity
            // for lifecycle checks, without a second pointer or keyboard binding.
            self.selected_seat = Some(seat);
            return Ok(());
        }
        let pointer = wl
            .seat_state
            .get_pointer(queue_handle, &seat)
            .map_err(|error| EditorRuntimeError::InputBinding {
                capability: "pointer",
                reason: error.to_string(),
            })?;
        let keyboard = match wl.seat_state.get_keyboard(queue_handle, &seat, None) {
            Ok(keyboard) => keyboard,
            Err(error) => {
                pointer.release();
                return Err(EditorRuntimeError::InputBinding {
                    capability: "keyboard",
                    reason: error.to_string(),
                });
            }
        };
        self.selected_seat = Some(seat);
        self.pointer = Some(pointer);
        self.keyboard = Some(keyboard);
        Ok(())
    }

    fn create_surfaces(
        &mut self,
        compositor: &CompositorState,
        layer_shell: Option<&LayerShell>,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        let capture = &self.capture;
        let live_outputs = self
            .wl
            .as_ref()
            .expect("Wayland output")
            .output_state
            .outputs()
            .collect::<Vec<_>>();
        if live_outputs.len() != capture.outputs.len() {
            return Err(EditorRuntimeError::OutputSetMismatch {
                reason: format!(
                    "capture has {} outputs but compositor advertises {}",
                    capture.outputs.len(),
                    live_outputs.len()
                ),
            });
        }

        let mut matched_outputs = BTreeSet::new();
        let mut matches = Vec::with_capacity(capture.outputs.len());
        for (capture_index, _captured) in capture.outputs.iter().enumerate() {
            let presentation = &capture.presentations[capture_index];
            let mut matching = None;
            for output in &live_outputs {
                let Some(info) = self
                    .wl
                    .as_ref()
                    .expect("Wayland output")
                    .output_state
                    .info(output)
                else {
                    continue;
                };
                if info.name.as_deref() == Some(presentation.output_name.as_str()) {
                    matching = Some((output.clone(), info));
                    break;
                }
            }
            let Some((output, info)) = matching else {
                return Err(EditorRuntimeError::OutputSetMismatch {
                    reason: format!(
                        "captured output {} is not active or has no stable name",
                        presentation.output_name
                    ),
                });
            };
            if !matched_outputs.insert(info.id) {
                return Err(EditorRuntimeError::OutputSetMismatch {
                    reason: format!(
                        "multiple captures matched compositor output {}",
                        presentation.output_name
                    ),
                });
            }
            validate_live_presentation(
                &presentation.output_name,
                presentation.logical_rect,
                info.logical_position,
                info.logical_size,
            )?;
            matches.push((capture_index, output));
        }

        self.watched_outputs.clone_from(&matches);
        self.mapping_deadline = Some(Instant::now() + self.mapping_timeout);
        if super::USE_UI_CANVAS {
            // egui owns all visible rendering and input. No duplicate layer
            // surfaces, buffers, configure waits, or frame callbacks are needed.
            self.canvas_ready = true;
            return Ok(());
        }
        self.barriers = PresentationBarriers::new(matches.len());
        let layer_shell = layer_shell.ok_or_else(|| EditorRuntimeError::MissingGlobal {
            protocol: "zwlr_layer_shell_v1",
            reason: "the diagnostic CPU presenter requires layer-shell".to_owned(),
        })?;
        for (surface_index, (capture_index, output)) in matches.into_iter().enumerate() {
            let snapshot = &capture.outputs[capture_index].snapshot;
            let presentation = &capture.presentations[capture_index];
            let layout = *self
                .presentation_layouts
                .get(capture_index)
                .ok_or_else(|| EditorRuntimeError::Presentation {
                    output: snapshot.stable_id.clone(),
                    reason: "presentation layout is missing for the captured output".to_owned(),
                })?;
            let pool = exact_surface_pool(&self.wl.as_ref().expect("Wayland buffers").shm, layout)
                .map_err(|reason| EditorRuntimeError::Presentation {
                    output: snapshot.stable_id.clone(),
                    reason,
                })?;
            let expected_size =
                logical_rect_size(&presentation.output_name, presentation.logical_rect)?;
            let wl_surface = compositor.create_surface(queue_handle);
            let layer = layer_shell.create_layer_surface(
                queue_handle,
                wl_surface,
                if super::USE_UI_CANVAS {
                    Layer::Bottom
                } else {
                    Layer::Overlay
                },
                Some(NAMESPACE),
                Some(&output),
            );
            layer.set_anchor(Anchor::TOP | Anchor::RIGHT | Anchor::BOTTOM | Anchor::LEFT);
            layer.set_size(0, 0);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(if super::USE_UI_CANVAS {
                KeyboardInteractivity::None
            } else if surface_index == 0 {
                KeyboardInteractivity::OnDemand
            } else {
                KeyboardInteractivity::None
            });

            let input_region =
                Region::new(compositor).map_err(|error| EditorRuntimeError::Presentation {
                    output: snapshot.stable_id.clone(),
                    reason: format!("could not create pointer input region: {error}"),
                })?;
            if !super::USE_UI_CANVAS {
                input_region.add(
                    0,
                    0,
                    i32::try_from(expected_size.0).map_err(|error| {
                        EditorRuntimeError::Presentation {
                            output: snapshot.stable_id.clone(),
                            reason: format!("logical width is too large: {error}"),
                        }
                    })?,
                    i32::try_from(expected_size.1).map_err(|error| {
                        EditorRuntimeError::Presentation {
                            output: snapshot.stable_id.clone(),
                            reason: format!("logical height is too large: {error}"),
                        }
                    })?,
                );
            }
            layer.set_input_region(Some(input_region.wl_region()));
            let viewport = self
                .wl
                .as_ref()
                .expect("Wayland surface")
                .viewporter
                .get()
                .map_err(|error| EditorRuntimeError::MissingGlobal {
                    protocol: "wp_viewporter",
                    reason: error.to_string(),
                })?
                .get_viewport(layer.wl_surface(), queue_handle, ());
            layer.commit();
            self.surfaces.push(EditorSurface {
                output,
                output_name: presentation.output_name.clone(),
                capture_index,
                expected_size,
                layer,
                viewport,
                pool,
                buffer: None,
                layout,
                pacer: FramePacer::default(),
                stroke_tail: None,
                pending_stroke: None,
                stroke_finishing: false,
                pending_geometry: None,
                geometry_base: None,
                geometry_finishing: false,
                text_base: None,
                configured: false,
                first_committed: false,
                first_frame: false,
                closed: false,
            });
        }
        self.mapping_deadline = Some(Instant::now() + self.mapping_timeout);
        Ok(())
    }

    fn present_all(&mut self, queue_handle: &QueueHandle<Self>) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        if self.surfaces.iter().any(|surface| !surface.configured) {
            return Err(EditorRuntimeError::Wayland {
                operation: "initial editor presentation",
                reason: "attempted to map before every output configured".to_owned(),
            });
        }
        let regions = self.controller.displayed_regions();
        for index in 0..self.surfaces.len() {
            self.draw_surface(index, &regions, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn redraw_all(&mut self) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        if super::USE_UI_CANVAS {
            return self.sync_ui_canvas_metadata();
        }
        let queue_handle = &self
            .wl
            .as_ref()
            .expect("Wayland presenter")
            .queue_handle
            .clone();
        let regions = self.controller.displayed_regions();
        for surface in &mut self.surfaces {
            surface.pacer.mark_dirty();
        }
        for index in 0..self.surfaces.len() {
            self.draw_surface(index, &regions, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn redraw_bounds(
        &mut self,
        bounds: Rect<GlobalLogical>,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        let regions = self.controller.displayed_regions();
        let affected = self
            .surfaces
            .iter()
            .enumerate()
            .filter_map(|(index, surface)| {
                self.capture.outputs[surface.capture_index]
                    .snapshot
                    .logical_rect
                    .intersection(bounds)
                    .is_some()
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        for &index in &affected {
            self.surfaces[index].pacer.mark_dirty();
        }
        for index in affected {
            self.draw_surface(index, &regions, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn redraw_active_stroke(
        &mut self,
        preview: ActiveStrokePreview,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        self.redraw_stroke(preview, false, queue_handle)
    }

    fn finish_active_stroke(
        &mut self,
        preview: ActiveStrokePreview,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        self.redraw_stroke(preview, true, queue_handle)
    }

    fn redraw_stroke(
        &mut self,
        preview: ActiveStrokePreview,
        finishing: bool,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        let radius = preview.width / 2.0 + 1.0;
        let bounds = Rect::from_xywh(
            preview.from.x.min(preview.to.x) - radius,
            preview.from.y.min(preview.to.y) - radius,
            (preview.from.x - preview.to.x).abs() + 2.0 * radius,
            (preview.from.y - preview.to.y).abs() + 2.0 * radius,
        )
        .map_err(EditorRuntimeError::Interaction)?;
        let affected = self
            .surfaces
            .iter()
            .enumerate()
            .filter_map(|(index, surface)| {
                self.capture.outputs[surface.capture_index]
                    .snapshot
                    .logical_rect
                    .intersection(bounds)
                    .is_some()
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        let mut draw = Vec::new();
        for index in 0..self.surfaces.len() {
            let is_affected = affected.contains(&index);
            let surface = &mut self.surfaces[index];
            if is_affected {
                surface.pending_stroke = Some(preview);
                surface.pacer.mark_stroke_dirty();
            }
            if finishing {
                if surface.pending_stroke.is_some() {
                    surface.stroke_finishing = true;
                } else {
                    surface.stroke_tail = None;
                }
            }
            if surface.pending_stroke.is_some() {
                draw.push(index);
            }
        }
        for index in draw {
            self.draw_stroke_surface(index, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn redraw_toolbars(
        &mut self,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        for surface in &mut self.surfaces {
            surface.pacer.mark_toolbar_dirty();
        }
        for index in 0..self.surfaces.len() {
            self.draw_toolbar_surface(index, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn redraw_geometry_preview(
        &mut self,
        object: &SceneObject,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        let object_bounds = object.global_bounds();
        let padding = match &object.payload {
            SceneObjectPayload::Rectangle(style) | SceneObjectPayload::Ellipse(style) => {
                style.stroke_width.max(style.corner_radius)
            }
            SceneObjectPayload::Arrow(arrow) => arrow
                .head_size
                .max(arrow.stroke_width)
                .max(arrow.end_stroke_width),
            _ => 0.0,
        };
        let bounds = Rect::from_xywh(
            object_bounds.min.x - padding,
            object_bounds.min.y - padding,
            object_bounds.width() + padding * 2.0,
            object_bounds.height() + padding * 2.0,
        )
        .map_err(EditorRuntimeError::Interaction)?;
        let mut draw = Vec::new();
        for index in 0..self.surfaces.len() {
            let capture_index = self.surfaces[index].capture_index;
            let intersects = self.capture.outputs[capture_index]
                .snapshot
                .logical_rect
                .intersection(bounds)
                .is_some();
            let surface = &mut self.surfaces[index];
            if intersects {
                surface.pending_geometry = Some(object.clone());
                surface.geometry_finishing = false;
                surface.pacer.mark_geometry_dirty();
                draw.push(index);
            } else if surface.geometry_base.is_some() {
                surface.pending_geometry = None;
                surface.geometry_finishing = false;
                surface.pacer.mark_geometry_dirty();
                draw.push(index);
            }
        }
        for index in draw {
            self.draw_geometry_surface(index, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn finish_geometry_preview(
        &mut self,
        object: &SceneObject,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        let object_bounds = object.global_bounds();
        let padding = match &object.payload {
            SceneObjectPayload::Rectangle(style) | SceneObjectPayload::Ellipse(style) => {
                style.stroke_width.max(style.corner_radius)
            }
            SceneObjectPayload::Arrow(arrow) => arrow
                .head_size
                .max(arrow.stroke_width)
                .max(arrow.end_stroke_width),
            _ => 0.0,
        };
        let bounds = Rect::from_xywh(
            object_bounds.min.x - padding,
            object_bounds.min.y - padding,
            object_bounds.width() + padding * 2.0,
            object_bounds.height() + padding * 2.0,
        )
        .map_err(EditorRuntimeError::Interaction)?;
        let mut draw = Vec::new();
        for index in 0..self.surfaces.len() {
            let capture_index = self.surfaces[index].capture_index;
            let intersects = self.capture.outputs[capture_index]
                .snapshot
                .logical_rect
                .intersection(bounds)
                .is_some();
            let surface = &mut self.surfaces[index];
            if intersects {
                surface.pending_geometry = Some(object.clone());
                surface.geometry_finishing = true;
                surface.pacer.mark_geometry_dirty();
                draw.push(index);
            } else if surface.geometry_base.is_some() {
                surface.pending_geometry = None;
                surface.geometry_finishing = true;
                surface.pacer.mark_geometry_dirty();
                draw.push(index);
            }
        }
        for index in draw {
            self.draw_geometry_surface(index, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn redraw_active_text(
        &mut self,
        object: &SceneObject,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        let bounds = object.global_bounds();
        let mut draw = Vec::new();
        for index in 0..self.surfaces.len() {
            let capture_index = self.surfaces[index].capture_index;
            let intersects = self.capture.outputs[capture_index]
                .snapshot
                .logical_rect
                .intersection(bounds)
                .is_some();
            if intersects || self.surfaces[index].text_base.is_some() {
                self.surfaces[index].pacer.mark_text_dirty();
                draw.push(index);
            }
        }
        for index in draw {
            self.draw_text_surface(index, queue_handle)?;
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn retry_released_buffers(
        &mut self,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if !self.is_running() {
            return Ok(());
        }
        let regions = self.controller.displayed_regions();
        for index in 0..self.surfaces.len() {
            match self.surfaces[index].pacer.pending_draw() {
                Some(PendingDraw::Full) => self.draw_surface(index, &regions, queue_handle)?,
                Some(PendingDraw::Stroke) => self.draw_stroke_surface(index, queue_handle)?,
                Some(PendingDraw::Geometry) => self.draw_geometry_surface(index, queue_handle)?,
                Some(PendingDraw::Text) => self.draw_text_surface(index, queue_handle)?,
                Some(PendingDraw::Toolbar) => self.draw_toolbar_surface(index, queue_handle)?,
                None => continue,
            }
            self.handle_commands()?;
            if !self.is_running() {
                break;
            }
        }
        Ok(())
    }

    fn buffer_available(&mut self, index: usize) -> bool {
        let surface = &mut self.surfaces[index];
        match &surface.buffer {
            Some(buffer) => buffer.canvas(&mut surface.pool).is_some(),
            None => true,
        }
    }

    fn draw_stroke_surface(
        &mut self,
        index: usize,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if self.surfaces[index].buffer.is_none() {
            let regions = self.controller.displayed_regions();
            return self.draw_surface(index, &regions, queue_handle);
        }
        let buffer_available = self.buffer_available(index);
        if !self.surfaces[index]
            .pacer
            .request_stroke_draw(buffer_available)
        {
            return Ok(());
        }
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        let capture_index = self.surfaces[index].capture_index;
        let captured = &self.capture.outputs[capture_index];
        let mut preview = self.surfaces[index].pending_stroke.take().ok_or_else(|| {
            EditorRuntimeError::Presentation {
                output: self.surfaces[index].output_name.clone(),
                reason: "stroke redraw was requested without a pending segment".to_owned(),
            }
        })?;
        if let Some(tail) = self.surfaces[index].stroke_tail {
            preview.from = tail;
        }
        {
            let surface = &mut self.surfaces[index];
            let canvas = surface
                .buffer
                .as_ref()
                .and_then(|buffer| buffer.canvas(&mut surface.pool))
                .ok_or_else(|| EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: "presentation buffer became busy before stroke repaint".to_owned(),
                })?;
            if !repaint_stroke_segment(canvas, captured, preview, &self.cancel_requested)? {
                self.cancel(EditorCancelReason::Command);
                return Ok(());
            }
            if surface.stroke_finishing {
                surface.stroke_tail = None;
                surface.stroke_finishing = false;
            } else {
                surface.stroke_tail = Some(preview.to);
            }
        }
        let surface = &mut self.surfaces[index];
        let wl_surface = surface.layer.wl_surface();
        wl_surface.damage_buffer(0, 0, surface.layout.width, surface.layout.height);
        wl_surface.frame(queue_handle, FrameCallbackData(wl_surface.clone()));
        surface
            .buffer
            .as_ref()
            .expect("the stroke fast path requires an existing presentation buffer")
            .attach_to(wl_surface)
            .map_err(|error| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: format!("could not attach stroke repaint buffer: {error}"),
            })?;
        surface.pacer.committed();
        surface.layer.commit();
        Ok(())
    }

    fn draw_toolbar_surface(
        &mut self,
        index: usize,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if self.surfaces[index].buffer.is_none() {
            let regions = self.controller.displayed_regions();
            return self.draw_surface(index, &regions, queue_handle);
        }
        let buffer_available = self.buffer_available(index);
        if !self.surfaces[index]
            .pacer
            .request_toolbar_draw(buffer_available)
        {
            return Ok(());
        }
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        let capture_index = self.surfaces[index].capture_index;
        let captured = &self.capture.outputs[capture_index];
        let toolbar_state = self.controller.toolbar_visual_state();
        {
            let surface = &mut self.surfaces[index];
            let canvas = surface
                .buffer
                .as_ref()
                .and_then(|buffer| buffer.canvas(&mut surface.pool))
                .ok_or_else(|| EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: "presentation buffer became busy before toolbar repaint".to_owned(),
                })?;
            if !repaint_toolbar(canvas, captured, toolbar_state, &self.cancel_requested)? {
                self.cancel(EditorCancelReason::Command);
                return Ok(());
            }
        }
        let surface = &mut self.surfaces[index];
        let wl_surface = surface.layer.wl_surface();
        wl_surface.damage_buffer(0, 0, surface.layout.width, surface.layout.height);
        wl_surface.frame(queue_handle, FrameCallbackData(wl_surface.clone()));
        surface
            .buffer
            .as_ref()
            .expect("the toolbar fast path requires an existing presentation buffer")
            .attach_to(wl_surface)
            .map_err(|error| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: format!("could not attach toolbar repaint buffer: {error}"),
            })?;
        surface.pacer.committed();
        surface.layer.commit();
        Ok(())
    }

    fn draw_geometry_surface(
        &mut self,
        index: usize,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        if self.surfaces[index].buffer.is_none() {
            let regions = self.controller.displayed_regions();
            return self.draw_surface(index, &regions, queue_handle);
        }
        let buffer_available = self.buffer_available(index);
        if !self.surfaces[index]
            .pacer
            .request_geometry_draw(buffer_available)
        {
            return Ok(());
        }
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        let pending_is_arrow = self.surfaces[index]
            .pending_geometry
            .as_ref()
            .is_some_and(|object| matches!(object.payload, SceneObjectPayload::Arrow(_)));
        if self.surfaces[index].geometry_base.is_none() {
            if pending_is_arrow {
                self.surfaces[index].geometry_base = Some(GeometryPreviewBase {
                    pixels: None,
                    arrow_backup: None,
                    painted_bounds: None,
                    _memory: None,
                });
            } else {
                let layout = self.surfaces[index].layout;
                let payload_bytes = u64::try_from(layout.buffer_len).map_err(|_| {
                    EditorRuntimeError::Presentation {
                        output: self.surfaces[index].output_name.clone(),
                        reason: "geometry preview size does not fit the memory counter".to_owned(),
                    }
                })?;
                let allocation_bytes = protected_mapping_allocation_bytes(payload_bytes)
                    .ok_or_else(|| EditorRuntimeError::Presentation {
                        output: self.surfaces[index].output_name.clone(),
                        reason: "geometry preview mapping size overflowed".to_owned(),
                    })?;
                let reservation = self.memory_budget.try_reserve(allocation_bytes)?;
                let width = u32::try_from(layout.width).map_err(|error| {
                    EditorRuntimeError::Presentation {
                        output: self.surfaces[index].output_name.clone(),
                        reason: format!("geometry preview width is invalid: {error}"),
                    }
                })?;
                let height = u32::try_from(layout.height).map_err(|error| {
                    EditorRuntimeError::Presentation {
                        output: self.surfaces[index].output_name.clone(),
                        reason: format!("geometry preview height is invalid: {error}"),
                    }
                })?;
                let mut pixels = Image::transparent(width, height).map_err(|error| {
                    EditorRuntimeError::Presentation {
                        output: self.surfaces[index].output_name.clone(),
                        reason: format!("could not allocate geometry preview base: {error}"),
                    }
                })?;
                let surface = &mut self.surfaces[index];
                let canvas = surface
                    .buffer
                    .as_ref()
                    .and_then(|buffer| buffer.canvas(&mut surface.pool))
                    .ok_or_else(|| EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: "presentation buffer became busy before geometry snapshot"
                            .to_owned(),
                    })?;
                pixels.as_rgba_mut().copy_from_slice(canvas);
                surface.geometry_base = Some(GeometryPreviewBase {
                    pixels: Some(pixels),
                    arrow_backup: None,
                    painted_bounds: None,
                    _memory: Some(reservation),
                });
            }
        }

        let capture_index = self.surfaces[index].capture_index;
        let captured = &self.capture.outputs[capture_index];
        let pending_geometry = self.surfaces[index].pending_geometry.clone();
        let selected_regions = self.controller.displayed_regions();
        let dim_amount = self.config.capture.dim_amount;
        let preview_memory_budget = self.memory_budget.clone();
        let surface = &mut self.surfaces[index];
        let next_bounds = pending_geometry
            .as_ref()
            .map(|object| geometry_preview_pixel_bounds(captured, object))
            .transpose()?
            .flatten();
        let base = surface
            .geometry_base
            .as_mut()
            .expect("the geometry base was initialized above");
        let dirty_bounds = union_pixel_bounds(base.painted_bounds, next_bounds);
        let canvas = surface
            .buffer
            .as_ref()
            .and_then(|buffer| buffer.canvas(&mut surface.pool))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: "presentation buffer became busy before geometry repaint".to_owned(),
            })?;
        if let Some(backup) = base.arrow_backup.take() {
            if !restore_arrow_preview(canvas, &backup, &self.cancel_requested)? {
                self.cancel(EditorCancelReason::Command);
                return Ok(());
            }
        } else if let Some(bounds) = base.painted_bounds {
            let pixels = base
                .pixels
                .as_ref()
                .ok_or_else(|| EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: "geometry preview base was missing its pixels".to_owned(),
                })?;
            copy_pixel_bounds(canvas, pixels.as_rgba(), captured.image.width(), bounds)?;
        }
        if let Some(object) = pending_geometry.as_ref()
            && matches!(object.payload, SceneObjectPayload::Arrow(_))
        {
            base.arrow_backup = capture_arrow_preview_backup(
                canvas,
                captured,
                object,
                &preview_memory_budget,
                &self.cancel_requested,
            )?;
        }
        if let Some(object) = pending_geometry.as_ref()
            && !repaint_geometry_preview(
                canvas,
                captured,
                object,
                &selected_regions,
                dim_amount,
                &preview_memory_budget,
                &self.cancel_requested,
            )?
        {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        base.painted_bounds = next_bounds;
        let surface = &mut self.surfaces[index];
        let wl_surface = surface.layer.wl_surface();
        if let Some(bounds) = dirty_bounds {
            wl_surface.damage_buffer(
                i32::try_from(bounds.min_x).unwrap_or(0),
                i32::try_from(bounds.min_y).unwrap_or(0),
                i32::try_from(bounds.width()).unwrap_or(surface.layout.width),
                i32::try_from(bounds.height()).unwrap_or(surface.layout.height),
            );
        }
        wl_surface.frame(queue_handle, FrameCallbackData(wl_surface.clone()));
        surface
            .buffer
            .as_ref()
            .expect("the geometry fast path requires an existing presentation buffer")
            .attach_to(wl_surface)
            .map_err(|error| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: format!("could not attach geometry repaint buffer: {error}"),
            })?;
        if surface.geometry_finishing {
            surface.pending_geometry = None;
            surface.geometry_base = None;
            surface.geometry_finishing = false;
        }
        surface.pacer.committed();
        surface.layer.commit();
        Ok(())
    }

    fn draw_text_surface(
        &mut self,
        index: usize,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        let Some(object) = self.controller.active_text_object().cloned() else {
            let regions = self.controller.displayed_regions();
            return self.draw_surface(index, &regions, queue_handle);
        };
        if self.surfaces[index].buffer.is_none() {
            let regions = self.controller.displayed_regions();
            return self.draw_surface(index, &regions, queue_handle);
        }
        let buffer_available = self.buffer_available(index);
        if !self.surfaces[index]
            .pacer
            .request_text_draw(buffer_available)
        {
            return Ok(());
        }
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }

        let needs_base = self.surfaces[index]
            .text_base
            .as_ref()
            .is_none_or(|base| base.object_id != object.id);
        if needs_base {
            let capture_index = self.surfaces[index].capture_index;
            let captured = &self.capture.outputs[capture_index];
            let regions = self.controller.displayed_regions();
            let mut background = self.controller.presentation_document();
            background
                .scene_objects
                .retain(|candidate| candidate.id != object.id);
            let preflight =
                preflight_surface_compose(captured, &regions, &background, &self.config)?;
            let compose_memory = self
                .memory_budget
                .try_reserve(preflight.additional_peak_image_memory_bytes())?;
            let outcome = compose_preflighted_surface(
                captured,
                self.config.capture.dim_amount,
                &regions,
                &background,
                EditorChrome::default(),
                self.banner,
                self.controller.toolbar_visual_state(),
                preflight,
                &self.cancel_requested,
            )?;
            let SurfaceComposeOutcome::Completed(background_pixels) = outcome else {
                drop(compose_memory);
                self.cancel(EditorCancelReason::Command);
                return Ok(());
            };
            let layout = self.surfaces[index].layout;
            let payload_bytes =
                u64::try_from(layout.buffer_len).map_err(|_| EditorRuntimeError::Presentation {
                    output: self.surfaces[index].output_name.clone(),
                    reason: "text preview base size does not fit the memory counter".to_owned(),
                })?;
            let allocation_bytes =
                protected_mapping_allocation_bytes(payload_bytes).ok_or_else(|| {
                    EditorRuntimeError::Presentation {
                        output: self.surfaces[index].output_name.clone(),
                        reason: "text preview base mapping size overflowed".to_owned(),
                    }
                })?;
            let reservation = self.memory_budget.try_reserve(allocation_bytes)?;
            let width =
                u32::try_from(layout.width).map_err(|error| EditorRuntimeError::Presentation {
                    output: self.surfaces[index].output_name.clone(),
                    reason: format!("text preview base width is invalid: {error}"),
                })?;
            let height =
                u32::try_from(layout.height).map_err(|error| EditorRuntimeError::Presentation {
                    output: self.surfaces[index].output_name.clone(),
                    reason: format!("text preview base height is invalid: {error}"),
                })?;
            let mut pixels = Image::transparent(width, height).map_err(|error| {
                EditorRuntimeError::Presentation {
                    output: self.surfaces[index].output_name.clone(),
                    reason: format!("could not allocate text preview base: {error}"),
                }
            })?;
            pixels.as_rgba_mut().copy_from_slice(&background_pixels);
            drop(background_pixels);
            drop(compose_memory);
            self.surfaces[index].text_base = Some(TextPreviewBase {
                object_id: object.id,
                pixels,
                _memory: reservation,
            });
        }

        let capture_index = self.surfaces[index].capture_index;
        let captured = &self.capture.outputs[capture_index];
        let chrome = self.controller.presentation_chrome();
        let document = self.controller.document();
        let preview_memory_budget = self.memory_budget.clone();
        let surface = &mut self.surfaces[index];
        let base = surface
            .text_base
            .as_ref()
            .expect("the text preview base was initialized above");
        let canvas = surface
            .buffer
            .as_ref()
            .and_then(|buffer| buffer.canvas(&mut surface.pool))
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: "presentation buffer became busy before text repaint".to_owned(),
            })?;
        canvas.copy_from_slice(base.pixels.as_rgba());
        if !repaint_text_preview(
            canvas,
            captured,
            document,
            &object,
            chrome,
            &self.config,
            &preview_memory_budget,
            &self.cancel_requested,
        )? {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        if !repaint_toolbar(
            canvas,
            captured,
            self.controller.toolbar_visual_state(),
            &self.cancel_requested,
        )? {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        let surface = &mut self.surfaces[index];
        let wl_surface = surface.layer.wl_surface();
        wl_surface.damage_buffer(0, 0, surface.layout.width, surface.layout.height);
        wl_surface.frame(queue_handle, FrameCallbackData(wl_surface.clone()));
        surface
            .buffer
            .as_ref()
            .expect("the text fast path requires an existing presentation buffer")
            .attach_to(wl_surface)
            .map_err(|error| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: format!("could not attach text repaint buffer: {error}"),
            })?;
        surface.pacer.committed();
        surface.layer.commit();
        Ok(())
    }

    fn draw_surface(
        &mut self,
        index: usize,
        regions: &[Rect<GlobalLogical>],
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        let buffer_available = self.buffer_available(index);
        if !self.surfaces[index].pacer.request_draw(buffer_available) {
            return Ok(());
        }
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        if super::USE_UI_CANVAS {
            return self.draw_ui_placeholder_surface(index, queue_handle);
        }
        let capture_index = self.surfaces[index].capture_index;
        let presentation = self.controller.presentation_document();
        let captured = &self.capture.outputs[capture_index];
        let capture_transform = captured.snapshot.transform;
        let capture_output = captured.snapshot.stable_id.clone();
        let chrome = self.controller.presentation_chrome();
        let compose_preflight =
            preflight_surface_compose(captured, regions, &presentation, &self.config)?;
        let preview_memory = self
            .memory_budget
            .try_reserve(compose_preflight.additional_peak_image_memory_bytes())?;
        let compose_outcome = compose_preflighted_surface(
            captured,
            self.config.capture.dim_amount,
            regions,
            &presentation,
            chrome,
            self.banner,
            self.controller.toolbar_visual_state(),
            compose_preflight,
            &self.cancel_requested,
        )?;
        let canvas_bytes = match compose_outcome {
            SurfaceComposeOutcome::Completed(canvas_bytes) => canvas_bytes,
            SurfaceComposeOutcome::Cancelled => {
                drop(preview_memory);
                self.cancel(EditorCancelReason::Command);
                return Ok(());
            }
        };
        if self.cancel_requested.load(Ordering::Acquire) {
            drop(canvas_bytes);
            drop(preview_memory);
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        let layout = self.surfaces[index].layout;
        if canvas_bytes.len() != layout.buffer_len {
            return Err(EditorRuntimeError::Presentation {
                output: capture_output,
                reason: format!(
                    "composed frame has {} bytes instead of the bounded {} bytes",
                    canvas_bytes.len(),
                    layout.buffer_len
                ),
            });
        }

        {
            let surface = &mut self.surfaces[index];
            if surface.buffer.is_none() {
                let (buffer, canvas) = surface
                    .pool
                    .create_buffer(
                        layout.width,
                        layout.height,
                        layout.stride,
                        wl_shm::Format::Argb8888,
                    )
                    .map_err(|error| EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: format!("could not allocate shared-memory buffer: {error}"),
                    })?;
                if canvas.len() != layout.buffer_len {
                    return Err(EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: format!(
                            "shared-memory canvas has {} bytes instead of {} bytes",
                            canvas.len(),
                            layout.buffer_len
                        ),
                    });
                }
                canvas.copy_from_slice(&canvas_bytes);
                if surface.pool.len() != layout.pool_len {
                    return Err(EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: format!(
                            "presentation pool grew to {} bytes, above its exact {} byte budget",
                            surface.pool.len(),
                            layout.pool_len
                        ),
                    });
                }
                surface.buffer = Some(buffer);
            } else {
                let canvas = surface
                    .buffer
                    .as_ref()
                    .and_then(|buffer| buffer.canvas(&mut surface.pool))
                    .ok_or_else(|| EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: "presentation buffer became busy before repaint".to_owned(),
                    })?;
                if canvas.len() != layout.buffer_len {
                    return Err(EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: format!(
                            "reusable canvas has {} bytes instead of {} bytes",
                            canvas.len(),
                            layout.buffer_len
                        ),
                    });
                }
                canvas.copy_from_slice(&canvas_bytes);
            }
        }
        drop(canvas_bytes);
        drop(preview_memory);
        {
            let surface = &mut self.surfaces[index];
            surface
                .layer
                .set_buffer_transform(wl_transform(capture_transform))
                .map_err(|_| EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: "wl_surface does not support buffer transforms".to_owned(),
                })?;
            surface.viewport.set_destination(
                i32::try_from(surface.expected_size.0).map_err(|error| {
                    EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: format!("viewport width is too large: {error}"),
                    }
                })?,
                i32::try_from(surface.expected_size.1).map_err(|error| {
                    EditorRuntimeError::Presentation {
                        output: surface.output_name.clone(),
                        reason: format!("viewport height is too large: {error}"),
                    }
                })?,
            );
        }
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        let stroke_tail = self
            .controller
            .active_stroke_preview()
            .map(|preview| preview.to);
        let surface = &mut self.surfaces[index];
        let wl_surface = surface.layer.wl_surface();
        wl_surface.damage_buffer(0, 0, layout.width, layout.height);
        wl_surface.frame(queue_handle, FrameCallbackData(wl_surface.clone()));
        surface
            .buffer
            .as_ref()
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: "presentation buffer disappeared before attachment".to_owned(),
            })?
            .attach_to(wl_surface)
            .map_err(|error| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: format!("could not attach shared-memory buffer: {error}"),
            })?;
        surface.first_committed = true;
        surface.stroke_tail = stroke_tail;
        surface.pending_stroke = None;
        surface.stroke_finishing = false;
        surface.pending_geometry = None;
        surface.geometry_base = None;
        surface.geometry_finishing = false;
        surface.text_base = None;
        surface.pacer.committed();
        surface.layer.commit();
        Ok(())
    }

    fn draw_ui_placeholder_surface(
        &mut self,
        index: usize,
        queue_handle: &QueueHandle<Self>,
    ) -> Result<(), EditorRuntimeError> {
        let surface = &mut self.surfaces[index];
        let layout = surface.layout;
        if layout.width != 1 || layout.height != 1 || layout.buffer_len != 4 {
            return Err(EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: "egui canvas placeholder is not exactly one transparent pixel".to_owned(),
            });
        }
        if surface.buffer.is_none() {
            let (buffer, canvas) = surface
                .pool
                .create_buffer(
                    layout.width,
                    layout.height,
                    layout.stride,
                    wl_shm::Format::Argb8888,
                )
                .map_err(|error| EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: format!("could not allocate egui placeholder buffer: {error}"),
                })?;
            if canvas.len() < layout.buffer_len || canvas.len() > layout.pool_len {
                return Err(EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: format!(
                        "egui placeholder exposes {} bytes outside the expected {}..={} range",
                        canvas.len(),
                        layout.buffer_len,
                        layout.pool_len
                    ),
                });
            }
            canvas.fill(0);
            surface.buffer = Some(buffer);
        }
        surface
            .layer
            .set_buffer_transform(wl_transform(OutputTransform::Normal))
            .map_err(|_| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: "wl_surface does not support a normal placeholder transform".to_owned(),
            })?;
        surface.viewport.set_destination(
            i32::try_from(surface.expected_size.0).map_err(|error| {
                EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: format!("viewport width is too large: {error}"),
                }
            })?,
            i32::try_from(surface.expected_size.1).map_err(|error| {
                EditorRuntimeError::Presentation {
                    output: surface.output_name.clone(),
                    reason: format!("viewport height is too large: {error}"),
                }
            })?,
        );
        let wl_surface = surface.layer.wl_surface();
        wl_surface.damage_buffer(0, 0, 1, 1);
        wl_surface.frame(queue_handle, FrameCallbackData(wl_surface.clone()));
        surface
            .buffer
            .as_ref()
            .expect("egui placeholder buffer was initialized")
            .attach_to(wl_surface)
            .map_err(|error| EditorRuntimeError::Presentation {
                output: surface.output_name.clone(),
                reason: format!("could not attach egui placeholder buffer: {error}"),
            })?;
        surface.first_committed = true;
        surface.pacer.committed();
        surface.layer.commit();
        Ok(())
    }

    fn apply_controller_action(
        &mut self,
        action: ControllerAction,
    ) -> Result<(), EditorRuntimeError> {
        if super::USE_UI_CANVAS {
            return self.apply_ui_controller_action(&action);
        }
        let queue_handle = &self
            .wl
            .as_ref()
            .expect("Wayland presenter")
            .queue_handle
            .clone();
        let result = match action {
            ControllerAction::None => Ok(()),
            ControllerAction::ToolbarRedraw if super::USE_UI_TOOLBAR => Ok(()),
            ControllerAction::ToolbarRedraw => self.redraw_toolbars(queue_handle),
            ControllerAction::StrokeCommitted(preview) => {
                self.finish_active_stroke(preview, queue_handle)
            }
            ControllerAction::GeometryCommitted(object) => {
                self.finish_geometry_preview(&object, queue_handle)
            }
            ControllerAction::RedrawBounds(bounds) => self.redraw_bounds(bounds, queue_handle),
            ControllerAction::Redraw | ControllerAction::MetadataRedraw => {
                self.banner = Banner::None;
                if let Some(preview) = self.controller.active_stroke_preview() {
                    self.redraw_active_stroke(preview, queue_handle)
                } else if let Some(object) = self.controller.active_geometry_preview().cloned() {
                    self.redraw_geometry_preview(&object, queue_handle)
                } else if let Some(object) = self.controller.active_text_object().cloned() {
                    self.redraw_active_text(&object, queue_handle)
                } else {
                    self.redraw_all()
                }
            }
            ControllerAction::Instruction => {
                self.banner = Banner::SelectRegion;
                self.events
                    .send(EditorEvent::NoRegionInstructionShown)
                    .map_err(|_| EditorRuntimeError::ControllerDisconnected)?;
                self.redraw_all()
            }
            ControllerAction::Cancel => {
                self.cancel(EditorCancelReason::Escape);
                Ok(())
            }
            ControllerAction::Finalize(action) => self.request_finalization(action),
        };
        result?;
        self.sync_ui_text_editor()
    }

    fn apply_ui_controller_action(
        &mut self,
        action: &ControllerAction,
    ) -> Result<(), EditorRuntimeError> {
        match action {
            ControllerAction::None | ControllerAction::ToolbarRedraw => {}
            ControllerAction::StrokeCommitted(_)
            | ControllerAction::GeometryCommitted(_)
            | ControllerAction::Redraw => self.sync_ui_canvas()?,
            ControllerAction::MetadataRedraw | ControllerAction::RedrawBounds(_) => {
                self.sync_ui_canvas_metadata()?;
            }
            ControllerAction::Instruction => {
                self.banner = Banner::SelectRegion;
                self.events
                    .send(EditorEvent::NoRegionInstructionShown)
                    .map_err(|_| EditorRuntimeError::ControllerDisconnected)?;
                self.sync_ui_canvas_metadata()?;
            }
            ControllerAction::Cancel => self.cancel(EditorCancelReason::Escape),
            ControllerAction::Finalize(action) => {
                self.request_finalization(*action)?;
            }
        }
        self.sync_ui_text_editor()
    }

    fn update_region_targets(&mut self) -> Result<(), EditorRuntimeError> {
        let Some(lookup) = self.region_lookup.as_mut() else {
            return Ok(());
        };
        if let Some(targets) = lookup.poll_ready(&self.capture.presentations) {
            self.controller.set_region_targets(targets.clone());
            if let Some(toolbar) = self.ui_toolbar.as_mut() {
                toolbar
                    .send_control(&EditorControl::RegionTargets { targets })
                    .map_err(|reason| EditorRuntimeError::Presentation {
                        output: "egui targets".to_owned(),
                        reason,
                    })?;
            }
        }
        if lookup.is_finished() {
            self.region_lookup = None;
        }
        Ok(())
    }

    fn sync_ui_canvas(&mut self) -> Result<(), EditorRuntimeError> {
        let document = self.controller.presentation_document();
        let undimmed_regions = self.controller.presentation_undimmed_regions(&document);
        let (export_scale_120, padded_regions) =
            editor_export_geometry(&self.capture, &undimmed_regions, self.export_padding_pixels);
        let chrome = self.controller.presentation_chrome();
        let state = CanvasState {
            dim_amount: self.config.capture.dim_amount,
            notice: editor_notice(self.banner, self.finalization_error.as_deref()),
            regions: document.capture_regions,
            undimmed_regions,
            padded_regions,
            export_scale_120,
            objects: document.scene_objects,
            selected_regions: document.selection.region_ids,
            selected_objects: document.selection.object_ids,
            rotating_objects: self.controller.rotating_objects(),
            editing_object: self.controller.editing_object(),
            object_marquee: chrome.object_marquee,
        };
        if let Some(toolbar) = self.ui_toolbar.as_mut() {
            toolbar
                .send_canvas_state(state, self.controller.drawing_stroke())
                .map_err(|reason| EditorRuntimeError::Presentation {
                    output: "egui canvas".to_owned(),
                    reason,
                })?;
        }
        Ok(())
    }

    fn sync_ui_canvas_metadata(&mut self) -> Result<(), EditorRuntimeError> {
        let controller = &self.controller;
        if let Some(objects) = controller.borrowed_presentation_objects()
            && let Some(toolbar) = self.ui_toolbar.as_mut()
        {
            let capture = &self.capture;
            let padding = self.export_padding_pixels;
            let dim = self.config.capture.dim_amount;
            let notice = editor_notice(self.banner, self.finalization_error.as_deref());
            if toolbar
                .try_send_metadata(objects, || {
                    let mut metadata = controller.presentation_metadata(dim, notice);
                    (metadata.export_scale_120, metadata.padded_regions) =
                        editor_export_geometry(capture, &metadata.undimmed_regions, padding);
                    metadata
                })
                .map_err(|reason| EditorRuntimeError::Presentation {
                    output: "egui canvas".to_owned(),
                    reason,
                })?
            {
                return Ok(());
            }
        }
        self.sync_ui_canvas()
    }

    fn sync_ui_text_editor(&mut self) -> Result<(), EditorRuntimeError> {
        let next = self.ui_text_editor_state();
        if next == self.ui_text_state {
            return Ok(());
        }
        let control = match &next {
            Some((text, cursor_byte, output_name)) => EditorControl::TextEditor {
                active: true,
                output_name: Some(output_name.clone()),
                text: text.clone(),
                cursor_byte: *cursor_byte,
            },
            None => EditorControl::TextEditor {
                active: false,
                output_name: None,
                text: String::new(),
                cursor_byte: 0,
            },
        };
        if let Some(toolbar) = self.ui_toolbar.as_mut() {
            toolbar
                .send_control(&control)
                .map_err(|reason| EditorRuntimeError::Presentation {
                    output: "egui toolbar".to_owned(),
                    reason,
                })?;
        }
        self.ui_text_state = next;
        Ok(())
    }

    fn ui_text_editor_state(&self) -> Option<(String, usize, String)> {
        let (text, cursor_byte) = self.controller.active_text_editor_state()?;
        let bounds = self.controller.active_text_object()?.global_bounds();
        let output_name = choose_text_editor_output(
            self.capture.outputs.iter().map(|output| {
                (
                    output.snapshot.stable_id.as_str(),
                    output.snapshot.logical_rect,
                )
            }),
            bounds,
        )?
        .to_owned();
        Some((text, cursor_byte, output_name))
    }

    fn request_finalization(
        &mut self,
        action: EditorFinalizeAction,
    ) -> Result<(), EditorRuntimeError> {
        if self.pending_finalization.is_some() || self.export_worker.is_some() {
            eprintln!("Cookie Cutter action: action={action:?} stage=already-pending");
            return Ok(());
        }
        if action.separate_regions()
            && !self
                .config
                .editor
                .separate_region_actions_available(&self.controller.document().capture_regions)
        {
            let reason = if self.config.editor.separate_region_actions {
                "Separate region actions require several independent explicit region groups."
            } else {
                "Separate region actions are disabled in settings."
            };
            return self.report_export_failure(reason.to_owned());
        }
        eprintln!("Cookie Cutter action: action={action:?} stage=export-requested");
        self.banner = Banner::None;
        self.finalization_error = None;
        if super::USE_UI_CANVAS {
            self.sync_ui_canvas_metadata()?;
        }
        let request_id =
            self.next_request_id
                .take()
                .ok_or_else(|| EditorRuntimeError::Finalization {
                    stage: "request allocation",
                    reason: "finalization request identifiers are exhausted".to_owned(),
                })?;
        self.next_request_id = advance_finalization_request_id(request_id);
        let input_serial = finalization_input_serial(action, self.current_input_serial);
        let save_path = (action == EditorFinalizeAction::Save)
            .then(|| self.save_path_for_next_finalization.take())
            .flatten();
        let document = self.controller.finalization_document()?;
        match spawn_export_worker(
            request_id.get(),
            action,
            self.export_padding_pixels,
            save_path,
            input_serial,
            Arc::clone(&self.capture),
            document,
            self.config.clone(),
            self.memory_budget.clone(),
            self.ui_toolbar
                .as_ref()
                .map(PresentationProcess::render_client),
            self.wake.notifier(),
        ) {
            Ok(worker) => self.export_worker = Some(worker),
            Err(error) => {
                self.report_export_failure(format!(
                    "could not start the final export worker: {error}"
                ))?;
            }
        }
        Ok(())
    }

    fn poll_export_worker(&mut self) -> Result<(), EditorRuntimeError> {
        if !self
            .export_worker
            .as_ref()
            .is_some_and(ExportWorker::is_finished)
        {
            return Ok(());
        }
        let completed = self
            .export_worker
            .take()
            .expect("a finished export worker was present")
            .join()?;
        if completed.cancelled
            || self.cancel_requested.load(Ordering::Acquire)
            || !self.is_running()
        {
            return Ok(());
        }
        let CompletedExport {
            request_id,
            action,
            save_path,
            input_serial,
            result,
            ..
        } = completed;
        match result {
            Ok(export) => {
                self.publish_completed_export(request_id, action, save_path, input_serial, export)
            }
            Err(error) => {
                eprintln!(
                    "Cookie Cutter action: action={action:?} stage=export-failed category={:?}",
                    crate::ToApiError::to_api_error(&error).code
                );
                self.report_export_failure(error.to_string())
            }
        }
    }

    fn publish_completed_export(
        &mut self,
        request_id: u64,
        action: EditorFinalizeAction,
        save_path: Option<PathBuf>,
        input_serial: Option<u32>,
        exports: Vec<FinalizedExport>,
    ) -> Result<(), EditorRuntimeError> {
        eprintln!("Cookie Cutter action: action={action:?} stage=export-ready");
        let exports = exports.into_iter().map(Arc::new).collect::<Vec<_>>();
        let lease = Arc::clone(&self.finalization_lease);
        if !self.is_running() {
            self.cancel(EditorCancelReason::Command);
            return Ok(());
        }
        let publication = lease.publish_event_if_active(request_id, &self.cancel_requested, || {
            self.events.send(EditorEvent::FinalizeRequested {
                request_id,
                action,
                save_path,
                exports: exports.clone(),
            })
        });
        match publication {
            Ok(FinalizationPublication::Published) => {}
            Ok(FinalizationPublication::Cancelled) => {
                self.cancel(EditorCancelReason::Command);
                return Ok(());
            }
            Ok(FinalizationPublication::LeaseUnavailable) => {
                if !self.is_running() {
                    self.cancel(EditorCancelReason::Command);
                    return Ok(());
                }
                return Err(EditorRuntimeError::Finalization {
                    stage: "request publication",
                    reason: "another finalization lease is still live".to_owned(),
                });
            }
            Err(_) => return Err(EditorRuntimeError::ControllerDisconnected),
        }
        self.pending_finalization = Some(PendingFinalization {
            request_id,
            action,
            input_serial,
            core_claim_started: false,
            _exports: exports,
        });
        if self.banner != Banner::None {
            self.banner = Banner::None;
            self.redraw_all()?;
        }
        Ok(())
    }

    fn report_export_failure(&mut self, reason: String) -> Result<(), EditorRuntimeError> {
        if self.cancel_requested.load(Ordering::Acquire) || !self.is_running() {
            return Ok(());
        }
        self.banner = Banner::FinalizationFailed;
        self.finalization_error = Some(reason.clone());
        self.events
            .send(EditorEvent::FinalizationFailed { reason })
            .map_err(|_| EditorRuntimeError::ControllerDisconnected)?;
        self.redraw_all()
    }

    fn acknowledge_finalization(
        &mut self,
        request_id: u64,
        succeeded: bool,
        failure_reason: Option<String>,
    ) -> Result<(), EditorRuntimeError> {
        validate_acknowledgment(
            self.pending_finalization
                .as_ref()
                .map(|pending| pending.request_id),
            request_id,
        )?;
        let Some(pending) = self.pending_finalization.take() else {
            return Err(EditorRuntimeError::UnexpectedFinalizationAck { request_id });
        };
        if succeeded {
            self.complete_finalization();
            return Ok(());
        }
        self.finalization_lease.release_failed_request(request_id);
        let reason = failure_reason
            .unwrap_or_else(|| format!("external {:?} action failed", pending.action));
        self.banner = Banner::FinalizationFailed;
        self.finalization_error = Some(reason.clone());
        self.events
            .send(EditorEvent::FinalizationFailed {
                reason: reason.clone(),
            })
            .map_err(|_| EditorRuntimeError::ControllerDisconnected)?;
        self.redraw_all()
    }

    fn pointer_context(
        &self,
        surface: &wl_surface::WlSurface,
        position: (f64, f64),
    ) -> Result<(Point<GlobalLogical>, Option<ToolbarItem>), EditorRuntimeError> {
        let capture_index = self
            .surfaces
            .iter()
            .find(|entry| entry.layer.wl_surface() == surface)
            .map(|entry| entry.capture_index)
            .ok_or_else(|| EditorRuntimeError::Wayland {
                operation: "pointer routing",
                reason: "pointer event referenced an unknown editor surface".to_owned(),
            })?;
        let snapshot = &self.capture.outputs[capture_index].snapshot;
        let point = surface_point(snapshot, position);
        let item = toolbar_item_at_global(
            point,
            self.capture
                .outputs
                .iter()
                .map(|captured| captured.snapshot.logical_rect),
        );
        Ok((point, item))
    }

    fn handle_keysym(
        &mut self,
        keysym: Keysym,
        utf8: Option<&str>,
        repeated: bool,
        text_editor: bool,
    ) -> Result<(), EditorRuntimeError> {
        let modifiers = self.controller.modifiers();
        let action = super::shortcuts::resolve_key(
            &self.config.editor.shortcuts,
            &super::shortcuts::chord(keysym.raw(), modifiers, self.keyboard_super),
            repeated,
            self.controller.is_editing_text(),
            text_editor,
        );
        if (self.pending_finalization.is_some() || self.export_worker.is_some())
            && action != Some(ShortcutAction::Close)
        {
            return Ok(());
        }
        if let Some(action) = action {
            let result = super::shortcuts::dispatch(&mut self.controller, action)?;
            return self.apply_controller_action(result);
        }
        // Native text fields own their standard editing keys. The legacy text
        // path may insert text, but never falls back to hard-coded app bindings.
        if super::USE_UI_CANVAS && self.controller.is_editing_text() && !text_editor {
            return Ok(());
        }
        if self.controller.is_editing_text() {
            let result = match keysym {
                Keysym::Return | Keysym::KP_Enter if !repeated => {
                    self.controller.insert_text_newline()?
                }
                Keysym::BackSpace => self.controller.backspace_text()?,
                Keysym::Left => self.controller.key_press(EditorKey::ArrowLeft)?,
                Keysym::Right => self.controller.key_press(EditorKey::ArrowRight)?,
                _ if !modifiers.control && !modifiers.alt && !self.keyboard_super => {
                    let Some(input) = utf8.filter(|input| {
                        !input.is_empty() && input.chars().all(|character| !character.is_control())
                    }) else {
                        return Ok(());
                    };
                    self.controller.insert_text(input)?
                }
                _ => return Ok(()),
            };
            return self.apply_controller_action(result);
        }
        Ok(())
    }

    fn handle_commands(&mut self) -> Result<(), EditorRuntimeError> {
        self.handle_ui_toolbar_commands()?;
        if self.cancel_requested.load(Ordering::Acquire) {
            self.cancel(EditorCancelReason::Command);
            if !self.is_running() {
                return Ok(());
            }
        }
        loop {
            match self.commands.try_recv() {
                Ok(EditorCommand::Cancel) => {
                    self.cancel(EditorCancelReason::Command);
                    if !self.is_running() {
                        return Ok(());
                    }
                }
                Ok(EditorCommand::ClaimCoreClipboard {
                    request_id,
                    request,
                }) => {
                    let pending = self.pending_finalization.as_mut();
                    let valid = pending.as_ref().is_some_and(|pending| {
                        core_claim_correlation_is_valid(
                            pending.request_id,
                            pending.action,
                            pending.core_claim_started,
                            request_id,
                        )
                    });
                    if !valid {
                        request.reject(ClipboardFailure::InvalidCoreClaim);
                        continue;
                    }
                    let pending = pending.expect("a validated pending finalization exists");
                    pending.core_claim_started = true;
                    if let Some(helper) = self.ui_toolbar.as_mut() {
                        match helper.claim_png(
                            request.request_id(),
                            request.png_bytes(),
                            &self.memory_budget,
                            &self.cancel_requested,
                        ) {
                            Ok(()) => {
                                let helper = self.ui_toolbar.take().expect("focused helper exists");
                                let _ = request
                                    .adopt_external(Box::new(helper), &self.cancel_requested);
                            }
                            Err(failure) => request.reject(failure),
                        }
                        continue;
                    }
                    let input_serial = pending.input_serial;
                    let context = self.core_clipboard.clone();
                    let seat = self.selected_seat.clone();
                    match (context, seat, input_serial) {
                        (Some(context), Some(seat), Some(serial)) => {
                            let _ = request.claim(&context, &seat, serial, &self.cancel_requested);
                        }
                        _ => request.reject(ClipboardFailure::InputSerialRequired),
                    }
                }
                Ok(EditorCommand::FinalizeSucceeded { request_id }) => {
                    self.acknowledge_finalization(request_id, true, None)?;
                    if !self.is_running() {
                        return Ok(());
                    }
                }
                Ok(EditorCommand::FinalizeFailed { request_id, reason }) => {
                    self.acknowledge_finalization(request_id, false, Some(reason))?;
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    self.cancel(EditorCancelReason::ControllerDropped);
                    return Ok(());
                }
            }
        }
    }

    fn handle_ui_toolbar_commands(&mut self) -> Result<(), EditorRuntimeError> {
        loop {
            let command =
                match self.ui_toolbar.as_mut() {
                    Some(toolbar) => toolbar.try_command().map_err(|reason| {
                        EditorRuntimeError::Presentation {
                            output: "egui toolbar".to_owned(),
                            reason,
                        }
                    })?,
                    None => None,
                };
            let Some(command) = command else {
                return Ok(());
            };
            let action = match command {
                UiCommand::CanvasPointerPress {
                    output_name,
                    x,
                    y,
                    time,
                    button,
                    shift,
                    control,
                    alt,
                } => {
                    self.controller.set_modifiers(InteractionModifiers {
                        shift,
                        control,
                        alt,
                    });
                    let Some(point) = ui_canvas_point(&self.capture, &output_name, x, y, false)?
                    else {
                        continue;
                    };
                    if button == 3 {
                        self.last_click = None;
                        self.active_click = None;
                        self.controller.route_pointer_resize_press(point)?
                    } else {
                        let current = PointerClick { time, point };
                        let double_click = button == 1
                            && self.controller.modifiers() == InteractionModifiers::default()
                            && self
                                .last_click
                                .is_some_and(|previous| is_double_click(previous, current));
                        self.last_click = None;
                        self.active_click = if button == 1 && !double_click {
                            Some(current)
                        } else {
                            None
                        };
                        if double_click {
                            self.controller.route_pointer_double_click(point, None)?
                        } else if button == 1 {
                            self.controller.route_pointer_press(point, None)?
                        } else {
                            ControllerAction::None
                        }
                    }
                }
                UiCommand::CanvasPointerMotion {
                    output_name,
                    x,
                    y,
                    shift,
                    control,
                    alt,
                } => {
                    self.controller.set_modifiers(InteractionModifiers {
                        shift,
                        control,
                        alt,
                    });
                    let Some(point) = ui_canvas_point(&self.capture, &output_name, x, y, true)?
                    else {
                        continue;
                    };
                    if self.active_click.is_some_and(|press| {
                        !clicks_are_near(
                            press,
                            PointerClick {
                                time: press.time,
                                point,
                            },
                        )
                    }) {
                        self.active_click = None;
                    }
                    self.controller.route_pointer_motion(point, None)?
                }
                UiCommand::CanvasPointerRelease {
                    output_name,
                    x,
                    y,
                    time,
                    button,
                    shift,
                    control,
                    alt,
                } => {
                    self.controller.set_modifiers(InteractionModifiers {
                        shift,
                        control,
                        alt,
                    });
                    let Some(point) = ui_canvas_point(&self.capture, &output_name, x, y, true)?
                    else {
                        continue;
                    };
                    if button == 1
                        && let Some(press) = self.active_click.take()
                        && clicks_are_near(
                            press,
                            PointerClick {
                                time: press.time,
                                point,
                            },
                        )
                    {
                        self.last_click = Some(PointerClick { time, point });
                    }
                    if matches!(button, 1 | 3) {
                        self.controller.route_pointer_release(point, None)?
                    } else {
                        ControllerAction::None
                    }
                }
                UiCommand::CanvasPointerLeave => {
                    self.active_click = None;
                    self.controller.pointer_leave()
                }
                UiCommand::Geometry {
                    output_name,
                    width,
                    height,
                    margin_top,
                } => {
                    self.exclude_ui_toolbar_from_canvas(&output_name, width, height, margin_top)?;
                    ControllerAction::None
                }
                UiCommand::KeyPressed {
                    keysym,
                    utf8,
                    shift,
                    control,
                    alt,
                    text_editor,
                } => {
                    self.keyboard_super = false;
                    self.controller.set_modifiers(InteractionModifiers {
                        shift,
                        control,
                        alt,
                    });
                    self.handle_keysym(Keysym::new(keysym), utf8.as_deref(), false, text_editor)?;
                    ControllerAction::None
                }
                UiCommand::InvokeShortcut { action } => {
                    if (self.pending_finalization.is_some() || self.export_worker.is_some())
                        && action != ShortcutAction::Close
                    {
                        ControllerAction::None
                    } else {
                        super::shortcuts::dispatch(&mut self.controller, action)?
                    }
                }
                UiCommand::Ready => {
                    self.ui_toolbar_ready = true;
                    self.maybe_publish_mapped();
                    ControllerAction::None
                }
                UiCommand::ActivateTool { tool } => {
                    self.controller.activate_toolbar(ToolbarItem::Tool(tool))?
                }
                UiCommand::RestoreTool { tool } => self.controller.restore_tool(tool)?,
                UiCommand::Reorder { direction } => {
                    let direction = match direction {
                        EditorDirection::Backward => ZOrderDirection::Backward,
                        EditorDirection::Forward => ZOrderDirection::Forward,
                        EditorDirection::Front => ZOrderDirection::Front,
                        EditorDirection::Back => ZOrderDirection::Back,
                    };
                    self.controller
                        .activate_toolbar(ToolbarItem::ZOrder(direction))?
                }
                UiCommand::Finalize { action, save_path } => {
                    let action = match action {
                        EditorAction::Copy => EditorFinalizeAction::Copy,
                        EditorAction::Save => EditorFinalizeAction::Save,
                        EditorAction::Pin => EditorFinalizeAction::Pin,
                        EditorAction::SendToPantry => EditorFinalizeAction::SendToPantry,
                        EditorAction::SaveRegions => EditorFinalizeAction::SaveRegions,
                        EditorAction::PinRegions => EditorFinalizeAction::PinRegions,
                        EditorAction::SendRegionsToPantry => {
                            EditorFinalizeAction::SendRegionsToPantry
                        }
                    };
                    if action == EditorFinalizeAction::Save {
                        self.save_path_for_next_finalization = save_path;
                    } else if save_path.is_some() {
                        return Err(EditorRuntimeError::Finalization {
                            stage: "egui action validation",
                            reason: "a non-save action supplied a save path".to_owned(),
                        });
                    }
                    self.controller
                        .activate_toolbar(ToolbarItem::Action(action))?
                }
                UiCommand::SetExportPadding { pixels } => {
                    if pixels > 128 {
                        return Err(EditorRuntimeError::Finalization {
                            stage: "egui padding validation",
                            reason: "export padding exceeds 128 pixels".to_owned(),
                        });
                    }
                    self.export_padding_pixels = pixels;
                    ControllerAction::Redraw
                }
                UiCommand::SelectProfile {
                    index,
                    tool_defaults,
                } => self.controller.select_profile(index, *tool_defaults)?,
                UiCommand::UpdateToolDefaults { tool_defaults } => {
                    self.controller.update_tool_defaults(*tool_defaults)?;
                    ControllerAction::None
                }
                UiCommand::UpdateSelectedObjectDefaults {
                    object_id,
                    tool_defaults,
                } => self
                    .controller
                    .update_selected_object_defaults(object_id, *tool_defaults)?,
                UiCommand::TextEdited {
                    output_name,
                    text,
                    cursor_byte,
                } => {
                    let action = self
                        .controller
                        .replace_active_text_from_ui(&text, cursor_byte)?;
                    let next = self.ui_text_editor_state();
                    if next
                        .as_ref()
                        .is_some_and(|(_, _, target)| *target == output_name)
                    {
                        self.ui_text_state = next;
                    }
                    action
                }
                UiCommand::TextCursorMoved {
                    output_name,
                    cursor_byte,
                } => {
                    let action = self.controller.move_active_text_caret_from_ui(cursor_byte);
                    let next = self.ui_text_editor_state();
                    if next
                        .as_ref()
                        .is_some_and(|(_, _, target)| *target == output_name)
                    {
                        self.ui_text_state = next;
                    }
                    action
                }
                UiCommand::ClipboardClaimed { .. }
                | UiCommand::ClipboardFailed { .. }
                | UiCommand::ExportReady { .. }
                | UiCommand::ExportFailed { .. } => {
                    return Err(EditorRuntimeError::Finalization {
                        stage: "preview render",
                        reason: "unexpected render reply in input stream".to_owned(),
                    });
                }
                UiCommand::Closed => ControllerAction::Cancel,
            };
            self.apply_controller_action(action)?;
            if !self.is_running() {
                return Ok(());
            }
        }
    }

    fn exclude_ui_toolbar_from_canvas(
        &mut self,
        output_name: &str,
        toolbar_width: u32,
        toolbar_height: u32,
        margin_top: u32,
    ) -> Result<(), EditorRuntimeError> {
        if super::USE_UI_CANVAS {
            return Ok(());
        }
        let surface = self
            .surfaces
            .iter()
            .find(|surface| surface.output_name == output_name)
            .ok_or_else(|| EditorRuntimeError::Presentation {
                output: output_name.to_owned(),
                reason: "egui toolbar targeted an output outside the capture".to_owned(),
            })?;
        let hole = centered_toolbar_hole(
            surface.expected_size,
            toolbar_width,
            toolbar_height,
            margin_top,
        )
        .ok_or_else(|| EditorRuntimeError::Presentation {
            output: output_name.to_owned(),
            reason: "egui toolbar reported an empty allocation".to_owned(),
        })?;
        let input_region = Region::new(&self.wl.as_ref().expect("Wayland surface").compositor)
            .map_err(|error| EditorRuntimeError::Presentation {
                output: output_name.to_owned(),
                reason: format!("could not update the canvas input region: {error}"),
            })?;
        let (surface_width, surface_height) = surface.expected_size;
        input_region.add(
            0,
            0,
            i32::try_from(surface_width).map_err(|error| EditorRuntimeError::Presentation {
                output: output_name.to_owned(),
                reason: format!("logical width is too large: {error}"),
            })?,
            i32::try_from(surface_height).map_err(|error| EditorRuntimeError::Presentation {
                output: output_name.to_owned(),
                reason: format!("logical height is too large: {error}"),
            })?,
        );
        let logical_coordinate = |value| {
            i32::try_from(value).map_err(|error| EditorRuntimeError::Presentation {
                output: output_name.to_owned(),
                reason: format!("egui toolbar geometry is too large: {error}"),
            })
        };
        input_region.subtract(
            logical_coordinate(hole.0)?,
            logical_coordinate(hole.1)?,
            logical_coordinate(hole.2)?,
            logical_coordinate(hole.3)?,
        );
        surface
            .layer
            .set_input_region(Some(input_region.wl_region()));
        surface.layer.commit();
        Ok(())
    }

    fn check_mapping_timeout(&mut self) {
        if !self.mapped
            && self
                .mapping_deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.fail(EditorRuntimeError::MappingTimeout {
                timeout_ms: u64::try_from(self.mapping_timeout.as_millis()).unwrap_or(u64::MAX),
            });
        }
    }

    fn maybe_publish_mapped(&mut self) {
        if self.mapped || !self.canvas_ready || !self.ui_toolbar_ready {
            return;
        }
        self.mapped = true;
        self.mapping_deadline = None;
        if self
            .events
            .send(EditorEvent::Mapped {
                output_count: self.capture.presentations.len(),
                topology_generation: self.capture.topology_generation,
            })
            .is_err()
        {
            self.fail(EditorRuntimeError::ControllerDisconnected);
        }
    }

    fn fail(&mut self, error: EditorRuntimeError) {
        if std::env::var_os("COOKIE_CUTTER_DEBUG_EDITOR").is_some() {
            eprintln!("Cookie Cutter editor runtime failed: {error}");
        }
        self.cancel_export_worker();
        self.finalization_lease.invalidate();
        if self.is_running() {
            self.completion = Completion::Failed(error);
        }
    }

    fn fail_teardown(&mut self, error: EditorRuntimeError) {
        if std::env::var_os("COOKIE_CUTTER_DEBUG_EDITOR").is_some() {
            eprintln!("Cookie Cutter editor teardown failed: {error}");
        }
        self.cancel_export_worker();
        self.finalization_lease.invalidate();
        self.completion = Completion::Failed(error);
    }

    fn cancel(&mut self, reason: EditorCancelReason) {
        self.cancel_export_worker();
        match self.finalization_lease.resolve_cancellation() {
            CancellationResolution::CancellationWon => {
                self.controller.abort_pointer();
                self.completion = Completion::Cancelled(reason);
            }
            CancellationResolution::FinalizationCommitted
                if reason == EditorCancelReason::ControllerDropped =>
            {
                self.complete_finalization();
            }
            CancellationResolution::FinalizationCommitted => {
                // Destination completion won the same atomic race. Keep the editor alive long
                // enough to consume its correlated success acknowledgment. Preserve the
                // cancellation intent: a later publication rollback must cancel instead of
                // reviving the editor for another attempt.
            }
        }
    }

    fn complete_finalization(&mut self) {
        self.finalization_lease.invalidate();
        self.completion = Completion::Finalize;
    }

    fn is_running(&self) -> bool {
        matches!(self.completion, Completion::Running)
    }

    fn teardown(&mut self) {
        self.region_lookup.take();
        self.cancel_export_worker();
        self.finalization_lease.invalidate();
        self.ui_toolbar.take();
        if let Some(pointer) = self.pointer.take() {
            pointer.release();
        }
        if let Some(keyboard) = self.keyboard.take() {
            keyboard.release();
        }
        for surface in &self.surfaces {
            if !surface.closed {
                surface.layer.wl_surface().attach(None, 0, 0);
                surface.layer.commit();
            }
            surface.viewport.destroy();
        }
        self.surfaces.clear();
    }

    fn cancel_export_worker(&self) {
        if let Some(worker) = &self.export_worker {
            worker.request_cancel();
        }
    }

    fn join_export_worker_after_unmap(&mut self) {
        let Some(worker) = self.export_worker.take() else {
            return;
        };
        if let Err(error) = worker.join() {
            self.fail_teardown(error);
        }
    }

    fn into_result(self) -> Result<EditorOutcome, EditorRuntimeError> {
        let Self {
            completion,
            capture,
            controller,
            ..
        } = self;
        match completion {
            Completion::Running => Err(EditorRuntimeError::Wayland {
                operation: "editor shutdown",
                reason: "event loop ended without a terminal state".to_owned(),
            }),
            Completion::Cancelled(reason) => Ok(EditorOutcome::Cancelled { reason }),
            Completion::Finalize => Arc::try_unwrap(capture)
                .map(|capture| EditorOutcome::Finalize {
                    capture,
                    document: controller.into_render_snapshot(),
                })
                .map_err(|_| EditorRuntimeError::Finalization {
                    stage: "capture ownership recovery",
                    reason: "the completed export worker retained captured pixels".to_owned(),
                }),
            Completion::Failed(error) => Err(error),
        }
    }
}

#[cfg(test)]
fn validate_live_geometry(
    snapshot: &OutputSnapshot,
    logical_position: Option<(i32, i32)>,
    live_size: Option<(i32, i32)>,
) -> Result<(), EditorRuntimeError> {
    validate_live_presentation(
        &snapshot.stable_id,
        snapshot.logical_rect,
        logical_position,
        live_size,
    )
}

fn validate_live_presentation(
    output_name: &str,
    logical_rect: Rect<GlobalLogical>,
    logical_position: Option<(i32, i32)>,
    live_size: Option<(i32, i32)>,
) -> Result<(), EditorRuntimeError> {
    let expected_position = logical_rect_position(output_name, logical_rect)?;
    let expected_size = logical_rect_size(output_name, logical_rect)?;
    let Some(position) = logical_position else {
        return Err(EditorRuntimeError::OutputSetMismatch {
            reason: format!("output {output_name} has no live logical position"),
        });
    };
    let Some((width, height)) = live_size else {
        return Err(EditorRuntimeError::OutputSetMismatch {
            reason: format!("output {output_name} has no live logical size"),
        });
    };
    let live_size = u32::try_from(width).ok().zip(u32::try_from(height).ok());
    if position != expected_position || live_size != Some(expected_size) {
        return Err(EditorRuntimeError::OutputSetMismatch {
            reason: format!(
                "output {output_name} changed from {expected_position:?} {expected_size:?} to {position:?} {live_size:?}"
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
fn live_output_topology_matches(
    snapshot: &OutputSnapshot,
    live_name: Option<&str>,
    logical_position: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
) -> bool {
    live_name == Some(snapshot.stable_id.as_str())
        && validate_live_geometry(snapshot, logical_position, logical_size).is_ok()
}

fn logical_rect_position(
    output_name: &str,
    logical_rect: Rect<GlobalLogical>,
) -> Result<(i32, i32), EditorRuntimeError> {
    Ok((
        exact_i32_for_output(logical_rect.min.x, "logical x", output_name)?,
        exact_i32_for_output(logical_rect.min.y, "logical y", output_name)?,
    ))
}

fn logical_rect_size(
    output_name: &str,
    logical_rect: Rect<GlobalLogical>,
) -> Result<(u32, u32), EditorRuntimeError> {
    Ok((
        exact_u32_for_output(logical_rect.width(), "logical width", output_name)?,
        exact_u32_for_output(logical_rect.height(), "logical height", output_name)?,
    ))
}

fn exact_i32_for_output(
    value: f64,
    label: &'static str,
    output_name: &str,
) -> Result<i32, EditorRuntimeError> {
    if !value.is_finite()
        || value.fract() != 0.0
        || value < f64::from(i32::MIN)
        || value > f64::from(i32::MAX)
    {
        return Err(EditorRuntimeError::OutputSetMismatch {
            reason: format!(
                "output {output_name} {label} {value} is not an exact protocol integer"
            ),
        });
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the preceding range and integrality checks prove an exact i32"
    )]
    Ok(value as i32)
}

fn exact_u32_for_output(
    value: f64,
    label: &'static str,
    output_name: &str,
) -> Result<u32, EditorRuntimeError> {
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > f64::from(u32::MAX) {
        return Err(EditorRuntimeError::OutputSetMismatch {
            reason: format!(
                "output {output_name} {label} {value} is not an exact protocol integer"
            ),
        });
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the preceding range and integrality checks prove an exact u32"
    )]
    Ok(value as u32)
}

fn centered_toolbar_hole(
    output_size: (u32, u32),
    toolbar_width: u32,
    toolbar_height: u32,
    margin_top: u32,
) -> Option<(u32, u32, u32, u32)> {
    if toolbar_width == 0 || toolbar_height == 0 {
        return None;
    }
    let width = toolbar_width.min(output_size.0);
    let x = output_size.0.saturating_sub(width) / 2;
    let y = margin_top.min(output_size.1);
    let height = toolbar_height.min(output_size.1.saturating_sub(y));
    (width > 0 && height > 0).then_some((x, y, width, height))
}

const fn wl_transform(transform: OutputTransform) -> wl_output::Transform {
    match transform {
        OutputTransform::Normal => wl_output::Transform::Normal,
        OutputTransform::Rotate90 => wl_output::Transform::_90,
        OutputTransform::Rotate180 => wl_output::Transform::_180,
        OutputTransform::Rotate270 => wl_output::Transform::_270,
        OutputTransform::Flipped => wl_output::Transform::Flipped,
        OutputTransform::Flipped90 => wl_output::Transform::Flipped90,
        OutputTransform::Flipped180 => wl_output::Transform::Flipped180,
        OutputTransform::Flipped270 => wl_output::Transform::Flipped270,
    }
}

fn ui_canvas_point(
    capture: &PreparedCapture,
    output_name: &str,
    x: f64,
    y: f64,
    allow_outside: bool,
) -> Result<Option<Point<GlobalLogical>>, EditorRuntimeError> {
    let presentation = capture
        .presentations
        .iter()
        .find(|output| output.output_name == output_name)
        .ok_or_else(|| EditorRuntimeError::Presentation {
            output: output_name.to_owned(),
            reason: "egui canvas reported an unknown output".to_owned(),
        })?;
    if !x.is_finite() || !y.is_finite() {
        return Err(EditorRuntimeError::Presentation {
            output: output_name.to_owned(),
            reason: "egui canvas reported non-finite pointer coordinates".to_owned(),
        });
    }
    let Some(document) = presentation.document_rect else {
        return Ok(None);
    };
    let canvas_width = presentation.logical_rect.width();
    let canvas_height = presentation.logical_rect.height();
    let fitted = fit_document_to_canvas(document, canvas_width, canvas_height);
    let inside = x >= fitted.min.x && x <= fitted.max.x && y >= fitted.min.y && y <= fitted.max.y;
    if !inside && !allow_outside {
        return Ok(None);
    }
    if capture.imported_image.is_none() {
        // Wayland keeps a drag relative to its originating surface, including
        // motion/release beyond that output. Desktop captures share one global
        // logical coordinate space; clamping here would stop at monitor seams.
        return Ok(Some(Point::new(
            presentation.logical_rect.min.x + x,
            presentation.logical_rect.min.y + y,
        )));
    }
    let fitted_x = x.clamp(fitted.min.x, fitted.max.x);
    let fitted_y = y.clamp(fitted.min.y, fitted.max.y);
    Ok(Some(Point::new(
        document.min.x + (fitted_x - fitted.min.x) * document.width() / fitted.width(),
        document.min.y + (fitted_y - fitted.min.y) * document.height() / fitted.height(),
    )))
}

fn surface_point(snapshot: &OutputSnapshot, position: (f64, f64)) -> Point<GlobalLogical> {
    Point::new(
        snapshot.logical_rect.min.x + position.0,
        snapshot.logical_rect.min.y + position.1,
    )
}

fn is_double_click(previous: PointerClick, current: PointerClick) -> bool {
    let elapsed = current.time.wrapping_sub(previous.time);
    elapsed <= DOUBLE_CLICK_MILLISECONDS && clicks_are_near(previous, current)
}

fn clicks_are_near(previous: PointerClick, current: PointerClick) -> bool {
    let dx = current.point.x - previous.point.x;
    let dy = current.point.y - previous.point.y;
    dx.mul_add(dx, dy * dy) <= DOUBLE_CLICK_DISTANCE_SQUARED
}

fn choose_text_editor_output<'a>(
    outputs: impl IntoIterator<Item = (&'a str, Rect<GlobalLogical>)>,
    text_bounds: Rect<GlobalLogical>,
) -> Option<&'a str> {
    let center = Point::new(
        text_bounds.min.x.midpoint(text_bounds.max.x),
        text_bounds.min.y.midpoint(text_bounds.max.y),
    );
    let mut best = None::<(&str, f64)>;
    for (name, output) in outputs {
        if output.contains(center) {
            return Some(name);
        }
        let width =
            (output.max.x.min(text_bounds.max.x) - output.min.x.max(text_bounds.min.x)).max(0.0);
        let height =
            (output.max.y.min(text_bounds.max.y) - output.min.y.max(text_bounds.min.y)).max(0.0);
        let area = width * height;
        if area > best.map_or(0.0, |(_, best_area)| best_area) {
            best = Some((name, area));
        }
    }
    best.filter(|(_, area)| *area > 0.0).map(|(name, _)| name)
}

fn toolbar_item_at_global(
    point: Point<GlobalLogical>,
    output_rects: impl IntoIterator<Item = Rect<GlobalLogical>>,
) -> Option<ToolbarItem> {
    if super::USE_UI_TOOLBAR {
        return None;
    }
    output_rects
        .into_iter()
        .find_map(|output| ToolbarLayout::for_output(output).hit_test(point))
}

impl CompositorHandler for EditorState {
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
        queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        let Some(index) = self
            .surfaces
            .iter()
            .position(|entry| entry.layer.wl_surface() == surface)
        else {
            self.fail(EditorRuntimeError::Wayland {
                operation: "frame callback",
                reason: "callback referenced an unknown editor surface".to_owned(),
            });
            return;
        };
        self.surfaces[index].pacer.frame_done();
        let was_first_frame = !self.surfaces[index].first_frame;
        if was_first_frame {
            self.surfaces[index].first_frame = true;
        }
        if was_first_frame && self.barriers.mark_first_frame(index) {
            self.canvas_ready = true;
            self.maybe_publish_mapped();
        }
        if self.is_running()
            && let Some(pending) = self.surfaces[index].pacer.pending_draw()
        {
            let result = match pending {
                PendingDraw::Full => {
                    let regions = self.controller.displayed_regions();
                    self.draw_surface(index, &regions, queue_handle)
                }
                PendingDraw::Stroke => self.draw_stroke_surface(index, queue_handle),
                PendingDraw::Geometry => self.draw_geometry_surface(index, queue_handle),
                PendingDraw::Text => self.draw_text_surface(index, queue_handle),
                PendingDraw::Toolbar => self.draw_toolbar_surface(index, queue_handle),
            };
            if let Err(error) = result {
                self.fail(error);
            }
        }
    }

    fn surface_enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if let Some(entry) = self
            .surfaces
            .iter()
            .find(|entry| entry.layer.wl_surface() == surface)
            && entry.output != *output
        {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: format!("surface {} entered an unexpected output", entry.output_name),
            });
        }
    }

    fn surface_leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if let Some(entry) = self
            .surfaces
            .iter()
            .find(|entry| entry.layer.wl_surface() == surface)
            && entry.output == *output
        {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: format!("surface {} left its captured output", entry.output_name),
            });
        }
    }
}

impl OutputHandler for EditorState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.wl.as_mut().expect("Wayland handler").output_state
    }

    fn new_output(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        if self.monitoring_topology {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: "a new output appeared while editing".to_owned(),
            });
        }
    }

    fn update_output(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if !self.monitoring_topology {
            return;
        }
        let Some(capture_index) = self
            .watched_outputs
            .iter()
            .find(|(_, watched)| *watched == output)
            .map(|(index, _)| *index)
        else {
            return;
        };
        let Some(info) = self
            .wl
            .as_ref()
            .expect("Wayland output")
            .output_state
            .info(&output)
        else {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: "captured output metadata became unavailable while editing".to_owned(),
            });
            return;
        };
        let presentation = &self.capture.presentations[capture_index];
        if info.name.as_deref() != Some(presentation.output_name.as_str())
            || validate_live_presentation(
                &presentation.output_name,
                presentation.logical_rect,
                info.logical_position,
                info.logical_size,
            )
            .is_err()
        {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: "captured output name or logical geometry changed while editing".to_owned(),
            });
        }
    }

    fn output_destroyed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if self
            .watched_outputs
            .iter()
            .any(|(_, watched)| *watched == output)
        {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: "a captured output was removed while editing".to_owned(),
            });
        }
    }
}

impl SeatHandler for EditorState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.wl.as_mut().expect("Wayland handler").seat_state
    }

    fn new_seat(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
    ) {
    }

    fn new_capability(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        _capability: Capability,
    ) {
    }

    fn remove_capability(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if self.selected_seat.as_ref() == Some(&seat)
            && matches!(capability, Capability::Pointer | Capability::Keyboard)
        {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: format!("selected seat lost its {capability:?} capability"),
            });
        }
    }

    fn remove_seat(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
    ) {
        if self.selected_seat.as_ref() == Some(&seat) {
            self.fail(EditorRuntimeError::TopologyChanged {
                reason: "selected input seat was removed".to_owned(),
            });
        }
    }
}

impl PointerHandler for EditorState {
    fn pointer_frame(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        if !self.mapped
            || self.pending_finalization.is_some()
            || self.export_worker.is_some()
            || !self.is_running()
        {
            return;
        }
        for event in events {
            self.current_input_serial = pointer_input_serial(&event.kind);
            let interaction = match &event.kind {
                PointerEventKind::Press { time, button, .. } if *button == BTN_LEFT => {
                    match self.pointer_context(&event.surface, event.position) {
                        Ok((point, item)) => {
                            let current = PointerClick { time: *time, point };
                            let double_click = self.controller.modifiers()
                                == InteractionModifiers::default()
                                && self
                                    .last_click
                                    .is_some_and(|previous| is_double_click(previous, current));
                            self.last_click = None;
                            self.active_click = if double_click { None } else { Some(current) };
                            if double_click {
                                self.controller.route_pointer_double_click(point, item)
                            } else {
                                self.controller.route_pointer_press(point, item)
                            }
                        }
                        Err(error) => Err(error),
                    }
                }
                PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                    self.last_click = None;
                    self.active_click = None;
                    match self.pointer_context(&event.surface, event.position) {
                        Ok((point, _)) => self.controller.route_pointer_resize_press(point),
                        Err(error) => Err(error),
                    }
                }
                PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. } => {
                    match self.pointer_context(&event.surface, event.position) {
                        Ok((point, item)) => {
                            if matches!(&event.kind, PointerEventKind::Motion { .. })
                                && self.active_click.is_some_and(|press| {
                                    !clicks_are_near(
                                        press,
                                        PointerClick {
                                            time: press.time,
                                            point,
                                        },
                                    )
                                })
                            {
                                self.active_click = None;
                            }
                            self.controller.route_pointer_motion(point, item)
                        }
                        Err(error) => Err(error),
                    }
                }
                PointerEventKind::Release { time, button, .. } if *button == BTN_LEFT => {
                    match self.pointer_context(&event.surface, event.position) {
                        Ok((point, item)) => {
                            if let Some(press) = self.active_click.take()
                                && clicks_are_near(
                                    press,
                                    PointerClick {
                                        time: press.time,
                                        point,
                                    },
                                )
                            {
                                self.last_click = Some(PointerClick { time: *time, point });
                            }
                            self.controller.route_pointer_release(point, item)
                        }
                        Err(error) => Err(error),
                    }
                }
                PointerEventKind::Release { button, .. } if *button == BTN_RIGHT => {
                    match self.pointer_context(&event.surface, event.position) {
                        Ok((point, _)) => self.controller.route_pointer_release(point, None),
                        Err(error) => Err(error),
                    }
                }
                PointerEventKind::Leave { .. } => {
                    self.active_click = None;
                    Ok(self.controller.pointer_leave())
                }
                PointerEventKind::Axis { .. }
                | PointerEventKind::Press { .. }
                | PointerEventKind::Release { .. } => Ok(ControllerAction::None),
            };
            let action = match interaction {
                Ok(action) => action,
                Err(error) => {
                    self.current_input_serial = None;
                    self.fail(error);
                    return;
                }
            };
            let result = self.apply_controller_action(action);
            self.current_input_serial = None;
            if let Err(error) = result {
                self.fail(error);
                return;
            }
            if !self.is_running() {
                return;
            }
        }
    }
}

impl KeyboardHandler for EditorState {
    fn enter(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        if !self
            .surfaces
            .iter()
            .any(|entry| entry.layer.wl_surface() == surface)
        {
            self.fail(EditorRuntimeError::Wayland {
                operation: "keyboard focus",
                reason: "keyboard entered an unknown editor surface".to_owned(),
            });
        }
    }

    fn leave(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
    }

    fn press_key(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        if !self.is_running() {
            return;
        }
        if !self.mapped
            && self.config.editor.shortcuts.resolve(
                &super::shortcuts::chord(
                    event.keysym.raw(),
                    self.controller.modifiers(),
                    self.keyboard_super,
                ),
                false,
            ) != Some(ShortcutAction::Close)
        {
            return;
        }
        self.current_input_serial = Some(serial);
        let result = self.handle_keysym(event.keysym, event.utf8.as_deref(), false, false);
        self.current_input_serial = None;
        if let Err(error) = result {
            self.fail(error);
        }
    }

    fn repeat_key(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if !self.mapped || !self.is_running() {
            return;
        }
        if let Err(error) = self.handle_keysym(event.keysym, event.utf8.as_deref(), true, false) {
            self.fail(error);
        }
    }

    fn release_key(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
        self.keyboard_super = modifiers.logo;
        self.controller.set_modifiers(InteractionModifiers {
            shift: modifiers.shift,
            control: modifiers.ctrl,
            alt: modifiers.alt,
        });
    }
}

impl LayerShellHandler for EditorState {
    fn closed(
        &mut self,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
        layer: &LayerSurface,
    ) {
        let Some(index) = self.surfaces.iter().position(|entry| entry.layer == *layer) else {
            self.fail(EditorRuntimeError::Wayland {
                operation: "layer close",
                reason: "the compositor closed an unknown editor surface".to_owned(),
            });
            return;
        };
        self.surfaces[index].closed = true;
        self.fail(EditorRuntimeError::SurfaceClosed {
            output: self.surfaces[index].output_name.clone(),
        });
    }

    fn configure(
        &mut self,
        _connection: &Connection,
        queue_handle: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if !self.is_running() {
            return;
        }
        let Some(index) = self.surfaces.iter().position(|entry| entry.layer == *layer) else {
            self.fail(EditorRuntimeError::Wayland {
                operation: "layer configure",
                reason: "configure referenced an unknown editor surface".to_owned(),
            });
            return;
        };
        let expected = self.surfaces[index].expected_size;
        let actual = (
            if configure.new_size.0 == 0 {
                expected.0
            } else {
                configure.new_size.0
            },
            if configure.new_size.1 == 0 {
                expected.1
            } else {
                configure.new_size.1
            },
        );
        if actual != expected {
            self.fail(EditorRuntimeError::ConfigureSizeMismatch {
                output: self.surfaces[index].output_name.clone(),
                expected_width: expected.0,
                expected_height: expected.1,
                actual_width: actual.0,
                actual_height: actual.1,
            });
            return;
        }
        if self.surfaces[index].configured {
            return;
        }
        self.surfaces[index].configured = true;
        if self.barriers.mark_configured(index)
            && let Err(error) = self.present_all(queue_handle)
        {
            self.fail(error);
        }
    }
}

impl ShmHandler for EditorState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.wl.as_mut().expect("Wayland handler").shm
    }
}

impl Dispatch<WpViewport, ()> for EditorState {
    fn event(
        _state: &mut Self,
        _proxy: &WpViewport,
        _event: wp_viewport::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        unreachable!("wp_viewport version 1 has no events")
    }
}

wayland_client::delegate_noop!(EditorState: WpViewporter);
delegate_registry!(EditorState);

impl ProvidesRegistryState for EditorState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.wl.as_mut().expect("Wayland handler").registry_state
    }

    registry_handlers![OutputState, SeatState];
}

smithay_client_toolkit::delegate_dispatch2!(EditorState);

#[cfg(test)]
mod tests {
    use super::{ExportCompletionWake, OwnerWake, editor_wait_timeout};
    use rustix::event::{PollFd, PollFlags, poll};
    use std::{
        num::NonZeroU64,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    use std::{thread, time::Instant};

    use cookie_cutter_core::{
        ColorDescription, GlobalLogical, OutputSnapshot, OutputTransform, Point, Rect,
    };
    use cookie_cutter_render::PngError;

    use smithay_client_toolkit::seat::pointer::PointerEventKind;

    use super::{
        EditorFinalizeAction, EditorRuntimeError, ExportWorker, FramePacer,
        MAX_FINALIZATION_REQUEST_ID, PendingDraw, PointerClick, PresentationBarriers,
        PresentationBudgetError, PresentationBufferLayout, WaylandSetupWatchdogOutcome,
        advance_finalization_request_id, centered_toolbar_hole, choose_text_editor_output,
        core_claim_correlation_is_valid, duration_to_timespec, editor_setup_cancelled,
        finalization_input_serial, is_double_click, live_output_topology_matches,
        pointer_input_serial, reserve_presentation_memory, surface_point, toolbar_item_at_global,
        validate_acknowledgment,
    };
    use crate::editor::toolbar::ToolbarLayout;
    use cookie_cutter_editor_protocol::fit_document_to_canvas;

    #[test]
    fn ui_feedback_preserves_failure_details_and_clears_on_retry() {
        let reason = "preview rendering failed: renderer unavailable";
        let notice = super::editor_notice(super::Banner::FinalizationFailed, Some(reason)).unwrap();
        assert!(notice.contains(reason));
        assert!(notice.contains("Your edits are still here"));
        assert_eq!(
            super::editor_notice(super::Banner::None, Some(reason)),
            None
        );
        assert!(super::editor_notice(super::Banner::SelectRegion, None).is_some());
    }

    #[test]
    fn imported_document_is_centered_without_aspect_ratio_distortion() {
        let document = Rect::from_xywh(0.0, 0.0, 4_000.0, 3_000.0).unwrap();
        let fitted = fit_document_to_canvas(document, 1_920.0, 1_080.0);
        assert_eq!(fitted.min.y.to_bits(), 0.0_f64.to_bits());
        assert_eq!(fitted.height().to_bits(), 1_080.0_f64.to_bits());
        assert_eq!(fitted.width().to_bits(), 1_440.0_f64.to_bits());
        assert_eq!(fitted.min.x.to_bits(), 240.0_f64.to_bits());
    }

    fn pointer_capture(imported: bool) -> crate::PreparedCapture {
        let rect = Rect::from_xywh(-1_280.0, -200.0, 1_280.0, 720.0).unwrap();
        let document = if imported {
            Rect::from_xywh(0.0, 0.0, 4_000.0, 3_000.0).unwrap()
        } else {
            rect
        };
        crate::PreparedCapture {
            backend: cookie_cutter_wayland::CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            presentation_skew: Duration::ZERO,
            outputs: Vec::new(),
            presentations: vec![crate::capture::CapturePresentation {
                output_name: "left".into(),
                logical_rect: rect,
                document_rect: Some(document),
            }],
            region_targets: Vec::new(),
            region_lookup: None,
            imported_image: imported.then(|| crate::capture::ImportedImageSession {
                target_output_name: "left".into(),
                image_rect: document,
            }),
            memory_reservation: None,
        }
    }

    #[test]
    fn desktop_pointer_grab_continues_past_every_output_edge() {
        let capture = pointer_capture(false);
        for (x, y, expected_x, expected_y) in [
            (1_500.0, 300.0, 220.0, 100.0),
            (-250.0, 300.0, -1_530.0, 100.0),
            (300.0, 900.0, -980.0, 700.0),
            (300.0, -150.0, -980.0, -350.0),
            (1_500.25, -150.5, 220.25, -350.5),
        ] {
            assert_eq!(
                super::ui_canvas_point(&capture, "left", x, y, true).unwrap(),
                Some(Point::new(expected_x, expected_y)),
                "grab coordinates ({x}, {y}) must remain relative to the originating surface"
            );
        }
    }

    #[test]
    fn desktop_pointer_position_is_independent_of_reporting_surface() {
        let mut capture = pointer_capture(false);
        let right = Rect::from_xywh(0.0, -400.0, 960.0, 1_440.0).unwrap();
        capture
            .presentations
            .push(crate::capture::CapturePresentation {
                output_name: "right".into(),
                logical_rect: right,
                document_rect: Some(right),
            });
        assert_eq!(
            super::ui_canvas_point(&capture, "left", 1_500.25, -150.5, true).unwrap(),
            super::ui_canvas_point(&capture, "right", 220.25, 49.5, true).unwrap(),
        );
    }

    #[test]
    fn imported_pointer_drag_stays_inside_the_fitted_image() {
        let capture = pointer_capture(true);
        // A 4000x3000 image fits as 960x720, with 160px side margins.
        for (x, y, expected_x, expected_y) in [
            (100.0, 360.0, 0.0, 1_500.0),
            (1_200.0, 360.0, 4_000.0, 1_500.0),
            (640.0, -30.0, 2_000.0, 0.0),
            (640.0, 900.0, 2_000.0, 3_000.0),
            (400.0, 180.0, 1_000.0, 750.0),
        ] {
            assert_eq!(
                super::ui_canvas_point(&capture, "left", x, y, true).unwrap(),
                Some(Point::new(expected_x, expected_y)),
            );
        }
        assert_eq!(
            super::ui_canvas_point(&capture, "left", 100.0, 360.0, false).unwrap(),
            None,
            "presses in the image's margins must not start gestures"
        );
    }

    #[test]
    fn small_import_pointer_drag_preserves_native_size_and_clamps() {
        let mut capture = pointer_capture(true);
        capture.presentations[0].document_rect =
            Some(Rect::from_xywh(0.0, 0.0, 400.0, 200.0).unwrap());
        // Smaller images are centered without upscaling.
        assert_eq!(
            super::ui_canvas_point(&capture, "left", 500.0, 300.0, false).unwrap(),
            Some(Point::new(60.0, 40.0)),
        );
        assert_eq!(
            super::ui_canvas_point(&capture, "left", 1_500.0, -30.0, true).unwrap(),
            Some(Point::new(400.0, 0.0)),
        );
    }

    #[test]
    fn canvas_pointer_rejects_invalid_input_and_unbacked_outputs() {
        let mut capture = pointer_capture(false);
        assert!(super::ui_canvas_point(&capture, "unknown", 10.0, 20.0, true).is_err());
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(super::ui_canvas_point(&capture, "left", invalid, 20.0, true).is_err());
            assert!(super::ui_canvas_point(&capture, "left", 10.0, invalid, true).is_err());
        }
        assert_eq!(
            super::ui_canvas_point(&capture, "left", -10.0, 20.0, false).unwrap(),
            None,
            "a gesture must start within its surface"
        );
        capture.presentations[0].document_rect = None;
        assert_eq!(
            super::ui_canvas_point(&capture, "left", 10.0, 20.0, true).unwrap(),
            None,
        );
    }

    #[test]
    fn setup_watchdog_outcomes_preserve_cancel_and_timeout_semantics() {
        let timeout = Duration::from_millis(123);
        assert!(!editor_setup_cancelled(WaylandSetupWatchdogOutcome::Disarmed, timeout).unwrap());
        assert!(editor_setup_cancelled(WaylandSetupWatchdogOutcome::Cancelled, timeout).unwrap());
        assert!(matches!(
            editor_setup_cancelled(WaylandSetupWatchdogOutcome::TimedOut, timeout),
            Err(EditorRuntimeError::MappingTimeout { timeout_ms: 123 })
        ));
    }

    #[test]
    fn copy_finalization_retains_only_the_current_trigger_serial() {
        let release = PointerEventKind::Release {
            time: 10,
            button: 1,
            serial: 73,
        };
        let motion = PointerEventKind::Motion { time: 11 };

        assert_eq!(pointer_input_serial(&release), Some(73));
        assert_eq!(
            finalization_input_serial(EditorFinalizeAction::Copy, Some(73)),
            Some(73)
        );
        assert_eq!(pointer_input_serial(&motion), None);
        assert_eq!(
            finalization_input_serial(EditorFinalizeAction::Copy, None),
            None
        );
        assert_eq!(
            finalization_input_serial(EditorFinalizeAction::Save, Some(73)),
            None
        );
    }

    #[test]
    fn editor_core_claim_correlation_is_exact_and_one_shot() {
        assert!(core_claim_correlation_is_valid(
            17,
            EditorFinalizeAction::Copy,
            false,
            17,
        ));
        assert!(!core_claim_correlation_is_valid(
            17,
            EditorFinalizeAction::Copy,
            true,
            17,
        ));
        assert!(!core_claim_correlation_is_valid(
            17,
            EditorFinalizeAction::Copy,
            false,
            18,
        ));
        assert!(!core_claim_correlation_is_valid(
            17,
            EditorFinalizeAction::Save,
            false,
            17,
        ));
    }

    #[test]
    fn presentation_barriers_are_order_independent_and_idempotent() {
        let mut barriers = PresentationBarriers::new(3);
        assert!(!barriers.mark_configured(2));
        assert!(!barriers.mark_configured(0));
        assert!(!barriers.mark_configured(2));
        assert!(barriers.mark_configured(1));

        assert!(!barriers.mark_first_frame(1));
        assert!(!barriers.mark_first_frame(0));
        assert!(barriers.mark_first_frame(2));
    }

    #[test]
    fn presentation_layout_is_exact_and_cache_line_aligned() {
        let layout = PresentationBufferLayout::new(3, 2).unwrap();
        assert_eq!(layout.width, 3);
        assert_eq!(layout.height, 2);
        assert_eq!(layout.stride, 12);
        assert_eq!(layout.buffer_len, 24);
        assert_eq!(layout.pool_len, 64);

        let already_aligned = PresentationBufferLayout::new(16, 2).unwrap();
        assert_eq!(already_aligned.buffer_len, 128);
        assert_eq!(already_aligned.pool_len, 128);
    }

    #[test]
    fn ui_presentation_keeps_source_limits_without_native_buffer_allocations() {
        let rect = Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 16.0, 8.0).unwrap();
        let snapshot = OutputSnapshot::new(
            "test",
            rect,
            16,
            8,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let capture = crate::PreparedCapture {
            backend: cookie_cutter_wayland::CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            presentation_skew: Duration::ZERO,
            outputs: vec![cookie_cutter_render::CapturedOutput {
                snapshot,
                image: cookie_cutter_render::Image::from_rgba(16, 8, vec![0; 16 * 8 * 4]).unwrap(),
            }],
            presentations: vec![crate::capture::CapturePresentation {
                output_name: "test".into(),
                logical_rect: rect,
                document_rect: Some(rect),
            }],
            region_targets: Vec::new(),
            region_lookup: None,
            imported_image: None,
            memory_reservation: None,
        };
        let mut config = cookie_cutter_core::config::Config::default();
        let (layouts, bytes) = super::presentation_layouts(&capture, &config).unwrap();
        assert!(layouts.is_empty());
        assert_eq!(bytes, 0);
        config.limits.maximum_image_dimension = 8;
        assert!(super::presentation_layouts(&capture, &config).is_err());
    }

    #[test]
    fn cosmetic_output_metadata_refresh_does_not_cancel_the_editor() {
        let snapshot = OutputSnapshot::new(
            "DP-1",
            Rect::<GlobalLogical>::from_xywh(1_920.0, -200.0, 1_280.0, 720.0).unwrap(),
            2_560,
            1_440,
            OutputTransform::Normal,
            240,
            ColorDescription::Srgb,
        )
        .unwrap();
        assert!(live_output_topology_matches(
            &snapshot,
            Some("DP-1"),
            Some((1_920, -200)),
            Some((1_280, 720)),
        ));
        assert!(!live_output_topology_matches(
            &snapshot,
            Some("DP-1"),
            Some((1_921, -200)),
            Some((1_280, 720)),
        ));
        assert!(!live_output_topology_matches(
            &snapshot,
            Some("DP-2"),
            Some((1_920, -200)),
            Some((1_280, 720)),
        ));
    }

    #[test]
    fn aligned_presentation_pools_and_compose_scratch_share_one_aggregate_budget() {
        let first = PresentationBufferLayout::new(3, 2).unwrap();
        let second = PresentationBufferLayout::new(1, 1).unwrap();
        let used = reserve_presentation_memory(0, first.pool_len as u64, 152).unwrap();
        let used = reserve_presentation_memory(used, second.pool_len as u64, 152).unwrap();
        assert_eq!(
            reserve_presentation_memory(used, first.buffer_len as u64, 151),
            Err(PresentationBudgetError::Exceeded { required: 152 })
        );
        assert_eq!(
            reserve_presentation_memory(used, first.buffer_len as u64, 152),
            Ok(152)
        );
        assert_eq!(
            reserve_presentation_memory(u64::MAX, 1, u64::MAX),
            Err(PresentationBudgetError::Overflow)
        );
    }

    #[test]
    fn frame_pacer_waits_for_both_frame_and_buffer_release() {
        let mut pacer = FramePacer::default();
        assert!(pacer.request_draw(true));
        pacer.committed();

        for _ in 0..1_000 {
            assert!(!pacer.request_draw(true));
        }
        pacer.frame_done();
        assert_eq!(pacer.pending_draw(), Some(PendingDraw::Full));

        // The frame callback can precede wl_buffer.release. The accumulated
        // redraw stays pending instead of allocating another slot.
        assert!(!pacer.request_draw(false));
        assert_eq!(pacer.pending_draw(), Some(PendingDraw::Full));
        assert!(pacer.request_draw(true));
        pacer.committed();
        assert_eq!(pacer.pending_draw(), None);
    }

    #[test]
    fn frame_pacer_coalesces_toolbar_updates_but_full_redraw_dominates() {
        let mut pacer = FramePacer::default();
        assert!(pacer.request_draw(true));
        pacer.committed();
        assert!(!pacer.request_toolbar_draw(true));
        assert!(!pacer.request_toolbar_draw(true));
        pacer.frame_done();
        assert_eq!(pacer.pending_draw(), Some(PendingDraw::Toolbar));

        pacer.mark_dirty();
        assert_eq!(pacer.pending_draw(), Some(PendingDraw::Full));
        assert!(!pacer.request_toolbar_draw(false));
        assert_eq!(pacer.pending_draw(), Some(PendingDraw::Full));
    }

    #[test]
    fn frame_pacer_prioritizes_stroke_over_toolbar_repaints() {
        let mut pacer = FramePacer::default();
        assert!(pacer.request_draw(true));
        pacer.committed();
        assert!(!pacer.request_toolbar_draw(true));
        assert!(!pacer.request_stroke_draw(true));
        pacer.frame_done();
        assert_eq!(pacer.pending_draw(), Some(PendingDraw::Stroke));
        assert!(pacer.request_stroke_draw(true));
        assert_eq!(pacer.pending_draw(), Some(PendingDraw::Toolbar));
    }

    #[test]
    fn command_poll_interval_converts_without_rounding() {
        let duration = Duration::new(2, 345_678_901);
        let timeout = duration_to_timespec(duration).unwrap();
        assert_eq!(timeout.tv_sec, 2);
        assert_eq!(timeout.tv_nsec, 345_678_901);
    }

    #[test]
    fn stale_and_mismatched_finalization_acks_are_distinct_typed_errors() {
        assert!(matches!(
            validate_acknowledgment(None, 7),
            Err(EditorRuntimeError::UnexpectedFinalizationAck { request_id: 7 })
        ));
        assert!(matches!(
            validate_acknowledgment(Some(8), 7),
            Err(EditorRuntimeError::MismatchedFinalizationAck {
                request_id: 7,
                expected_request_id: 8,
            })
        ));
        assert!(validate_acknowledgment(Some(7), 7).is_ok());
    }

    #[test]
    fn finalization_request_ids_never_wrap_into_the_reserved_zero_value() {
        let penultimate = NonZeroU64::new(MAX_FINALIZATION_REQUEST_ID - 1).unwrap();
        assert_eq!(
            advance_finalization_request_id(penultimate),
            NonZeroU64::new(MAX_FINALIZATION_REQUEST_ID)
        );
        assert_eq!(
            advance_finalization_request_id(NonZeroU64::new(MAX_FINALIZATION_REQUEST_ID).unwrap()),
            None
        );
    }

    #[test]
    fn double_click_detection_is_bounded_in_time_and_space_with_wrapping_timestamps() {
        let first = PointerClick {
            time: u32::MAX - 100,
            point: Point::new(10.0, 20.0),
        };
        assert!(is_double_click(
            first,
            PointerClick {
                time: 100,
                point: Point::new(12.0, 22.0),
            }
        ));
        assert!(!is_double_click(
            first,
            PointerClick {
                time: 500,
                point: Point::new(12.0, 22.0),
            }
        ));
        assert!(!is_double_click(
            first,
            PointerClick {
                time: 100,
                point: Point::new(20.0, 30.0),
            }
        ));
    }

    #[test]
    fn native_text_editor_follows_its_monitor_and_greatest_overlap() {
        let left = Rect::from_xywh(0.0, 0.0, 100.0, 100.0).unwrap();
        let right = Rect::from_xywh(100.0, 0.0, 100.0, 100.0).unwrap();
        assert_eq!(
            choose_text_editor_output(
                [("left", left), ("right", right)],
                Rect::from_xywh(120.0, 20.0, 40.0, 30.0).unwrap(),
            ),
            Some("right")
        );
        assert_eq!(
            choose_text_editor_output(
                [("left", left), ("right", right)],
                Rect::from_xywh(80.0, 20.0, 30.0, 30.0).unwrap(),
            ),
            Some("left")
        );
    }

    #[test]
    fn editor_waits_only_for_the_mapping_deadline() {
        let now = Instant::now();
        assert_eq!(editor_wait_timeout(None, now), None);
        assert_eq!(
            editor_wait_timeout(Some(now + Duration::from_secs(2)), now),
            Some(Duration::from_secs(2))
        );
        assert_eq!(editor_wait_timeout(Some(now), now), Some(Duration::ZERO));
        assert_eq!(
            editor_wait_timeout(now.checked_sub(Duration::from_secs(1)), now),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn export_completion_wakes_before_join_handle_reports_finished() {
        let wake = OwnerWake::new().unwrap();
        let completed = Arc::new(AtomicBool::new(false));
        let published = Arc::clone(&completed);
        let notifier = wake.notifier();
        let (release, wait) = std::sync::mpsc::channel();
        let (sent, received) = std::sync::mpsc::channel();
        let thread = thread::spawn(move || {
            drop(ExportCompletionWake {
                completed: published,
                wake: notifier,
            });
            sent.send(()).unwrap();
            wait.recv().unwrap();
            Err(crate::FinalizeError::Png(PngError::Cancelled))
        });
        let worker = ExportWorker {
            request_id: 1,
            action: EditorFinalizeAction::Copy,
            save_path: None,
            input_serial: None,
            cancel: Arc::new(AtomicBool::new(false)),
            completed,
            thread: Some(thread),
        };
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!worker.thread.as_ref().unwrap().is_finished());
        assert!(worker.is_finished());
        let mut descriptors = [PollFd::new(&wake, PollFlags::IN)];
        assert_eq!(
            poll(
                &mut descriptors,
                Some(&duration_to_timespec(Duration::ZERO).unwrap())
            )
            .unwrap(),
            1
        );
        release.send(()).unwrap();
        drop(worker);
    }

    #[test]
    fn export_panic_also_publishes_completion_and_wakes() {
        let wake = OwnerWake::new().unwrap();
        let completed = Arc::new(AtomicBool::new(false));
        let worker_completed = Arc::clone(&completed);
        let notifier = wake.notifier();
        assert!(
            thread::spawn(move || {
                let _completion = ExportCompletionWake {
                    completed: worker_completed,
                    wake: notifier,
                };
                panic!("synthetic export panic");
            })
            .join()
            .is_err()
        );
        assert!(completed.load(Ordering::Acquire));
        let mut descriptors = [PollFd::new(&wake, PollFlags::IN)];
        assert_eq!(
            poll(
                &mut descriptors,
                Some(&duration_to_timespec(Duration::ZERO).unwrap())
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn dropping_export_worker_cancels_and_joins_instead_of_detaching() {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = Arc::clone(&finished);
        let thread = thread::spawn(move || {
            while !worker_cancel.load(Ordering::Acquire) {
                thread::yield_now();
            }
            worker_finished.store(true, Ordering::Release);
            Err(crate::FinalizeError::Png(PngError::Cancelled))
        });
        let worker = ExportWorker {
            request_id: 1,
            action: EditorFinalizeAction::Copy,
            save_path: None,
            input_serial: Some(7),
            cancel,
            completed: Arc::new(AtomicBool::new(false)),
            thread: Some(thread),
        };

        drop(worker);
        assert!(finished.load(Ordering::Acquire));
    }

    #[test]
    fn ui_toolbar_owns_toolbar_input_at_every_output_scale() {
        let one_x = OutputSnapshot::new(
            "one-x",
            Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 1_280.0, 720.0).unwrap(),
            1_280,
            720,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let two_x = OutputSnapshot::new(
            "two-x",
            Rect::<GlobalLogical>::from_xywh(2_000.0, -100.0, 1_280.0, 720.0).unwrap(),
            2_560,
            1_440,
            OutputTransform::Normal,
            240,
            ColorDescription::Srgb,
        )
        .unwrap();
        let one_x_button = ToolbarLayout::for_output(one_x.logical_rect).buttons[0];
        let one_x_point = Point::new(
            f64::midpoint(one_x_button.bounds.min.x, one_x_button.bounds.max.x),
            f64::midpoint(one_x_button.bounds.min.y, one_x_button.bounds.max.y),
        );
        let two_x_button = ToolbarLayout::for_output(two_x.logical_rect).buttons[0];
        let two_x_point = Point::new(
            f64::midpoint(two_x_button.bounds.min.x, two_x_button.bounds.max.x),
            f64::midpoint(two_x_button.bounds.min.y, two_x_button.bounds.max.y),
        );
        assert_eq!(
            toolbar_item_at_global(one_x_point, [one_x.logical_rect]),
            None
        );
        assert_eq!(
            toolbar_item_at_global(two_x_point, [two_x.logical_rect]),
            None
        );
    }

    #[test]
    fn ui_toolbar_input_hole_is_centered_and_clamped_to_the_output() {
        assert_eq!(
            centered_toolbar_hole((2_560, 1_440), 980, 117, 12),
            Some((790, 12, 980, 117))
        );
        assert_eq!(
            centered_toolbar_hole((640, 480), 980, 600, 12),
            Some((0, 12, 640, 468))
        );
        assert_eq!(centered_toolbar_hole((640, 480), 0, 117, 12), None);
    }

    #[test]
    fn ui_toolbar_owns_input_even_when_canvas_event_resolves_to_another_output() {
        let left = Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 1_280.0, 720.0).unwrap();
        let right = OutputSnapshot::new(
            "right",
            Rect::<GlobalLogical>::from_xywh(2_000.0, 0.0, 1_280.0, 720.0).unwrap(),
            1_280,
            720,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        let button = ToolbarLayout::for_output(left).buttons[2];
        let expected_point = Point::new(
            f64::midpoint(button.bounds.min.x, button.bounds.max.x),
            f64::midpoint(button.bounds.min.y, button.bounds.max.y),
        );
        let reported_position = (
            expected_point.x - right.logical_rect.min.x,
            expected_point.y - right.logical_rect.min.y,
        );
        let resolved_point = surface_point(&right, reported_position);

        assert_eq!(resolved_point, expected_point);
        assert_eq!(
            toolbar_item_at_global(resolved_point, [left, right.logical_rect]),
            None
        );
    }

    #[test]
    fn surface_local_pointer_coordinates_preserve_global_output_offset() {
        let snapshot = OutputSnapshot::new(
            "right",
            Rect::<GlobalLogical>::from_xywh(1_920.0, -200.0, 1_280.0, 720.0).unwrap(),
            1_280,
            720,
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )
        .unwrap();
        assert_eq!(
            surface_point(&snapshot, (-5.0, 900.0)),
            Point::new(1_915.0, 700.0)
        );
    }
}
