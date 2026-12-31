use std::{
    borrow::Cow,
    cell::RefCell,
    fs::File,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use cookie_cutter_core::config::{CaptureBackendPreference, Config};
use cookie_cutter_core::{
    ColorDescription, CoreError, GlobalLogical, ImageMemoryBudget, ImageMemoryReservation,
    OutputGeometry, OutputSnapshot, OutputTransform, Point, Rect,
    protected_mapping_allocation_bytes,
};
use cookie_cutter_render::{CapturedOutput, Image, ImageError, RenderError};
use cookie_cutter_wayland::{
    BackendHealth, BackendPreference, BudgetedCaptureTransaction, CapabilityReport, CaptureBackend,
    CaptureFrame, CaptureTransaction, DiscoverySnapshot, OutputInfo, ShmPixelFormat,
    WlrCaptureOptions,
};
use gdk_pixbuf::{Colorspace, PixbufLoader, prelude::*};
use thiserror::Error;

mod portal_image;
pub(crate) mod x11;
pub use portal_image::prepare_portal_capture;
pub use x11::prepare_x11;

/// Renderer-ready result of one all-output capture transaction.
#[derive(Debug)]
pub struct PreparedCapture {
    pub backend: CaptureBackend,
    pub topology_generation: u64,
    pub presentation_skew: Duration,
    pub outputs: Vec<CapturedOutput>,
    pub presentations: Vec<CapturePresentation>,
    pub region_targets: Vec<cookie_cutter_editor_protocol::RegionTarget>,
    pub region_lookup: Option<Box<crate::window_targets::WindowLookup>>,
    pub imported_image: Option<ImportedImageSession>,
    pub(crate) memory_reservation: Option<ImageMemoryReservation>,
}

/// One physical monitor surface and the optional document rectangle shown in it.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturePresentation {
    pub output_name: String,
    pub logical_rect: Rect<GlobalLogical>,
    pub document_rect: Option<Rect<GlobalLogical>>,
}

/// Import-only placement and implicit-region metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedImageSession {
    pub target_output_name: String,
    pub image_rect: Rect<GlobalLogical>,
}

impl PreparedCapture {
    #[must_use]
    pub fn memory_reservation(&self) -> Option<ImageMemoryReservation> {
        self.memory_reservation.clone()
    }

    #[must_use]
    pub fn image_bytes(&self) -> u64 {
        self.outputs.iter().fold(0_u64, |total, output| {
            total.saturating_add(u64::try_from(output.image.allocation_bytes()).unwrap_or(u64::MAX))
        })
    }

    #[must_use]
    pub fn implicit_region(&self) -> Option<Rect<GlobalLogical>> {
        self.imported_image
            .as_ref()
            .map(|imported| imported.image_rect)
    }

    #[must_use]
    pub fn output_geometries(&self) -> Vec<OutputGeometry> {
        self.presentations
            .iter()
            .filter_map(|presentation| {
                OutputGeometry::new(presentation.output_name.clone(), presentation.logical_rect)
                    .ok()
            })
            .collect()
    }
}

/// Rejects ambiguous compositor metadata instead of guessing at pixel placement.
#[derive(Debug, Error)]
pub enum CapturePreparationError {
    #[error("X11 capture failed")]
    X11,
    #[error("could not allocate or seal converted screenshot: {0}")]
    SharedFrame(#[source] std::io::Error),
    #[error("could not start capture conversion worker: {0}")]
    ConversionWorker(#[source] std::io::Error),
    #[error("capture conversion worker panicked")]
    ConversionWorkerPanicked,
    #[error("capture preparation was cancelled")]
    Cancelled,
    #[error("capture transaction belongs to a different shared image-memory budget")]
    MismatchedImageMemoryBudget,
    #[error("output {output} has no xdg logical position")]
    MissingLogicalPosition { output: String },
    #[error("output {output} has no xdg logical size")]
    MissingLogicalSize { output: String },
    #[error("output {output} has invalid logical size {width}x{height}")]
    InvalidLogicalSize {
        output: String,
        width: i32,
        height: i32,
    },
    #[error("output {output} reported an unknown transform value {raw}")]
    UnknownTransform { output: String, raw: u32 },
    #[error("no usable monitor is available for the imported image")]
    NoImportOutput,
    #[error("could not {operation} imported image: {source}")]
    ImportIo {
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("could not decode imported image: {reason}")]
    ImportDecode { reason: String },
    #[error("imported image uses an unsupported pixel layout")]
    UnsupportedImportPixelLayout,
    #[error("the portal screenshot does not match the full desktop geometry")]
    PortalGeometry,
    #[error("output {output} has inconsistent horizontal and vertical scale")]
    InconsistentScale { output: String },
    #[error("output {output} scale cannot be represented in 1/120 increments")]
    InvalidScale { output: String },
    #[error("output {output} frame stride or dimensions overflow the address space")]
    FrameLayoutOverflow { output: String },
    #[error("output {output} frame byte length is {actual}; expected at least {minimum}")]
    FrameLength {
        output: String,
        minimum: usize,
        actual: usize,
    },
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Render(#[from] RenderError),
    #[error(transparent)]
    Core(#[from] CoreError),
}

impl From<cookie_cutter_core::MemoryError> for CapturePreparationError {
    fn from(error: cookie_cutter_core::MemoryError) -> Self {
        Self::Core(error.into())
    }
}

/// Applies the configured preference to the currently advertised protocol set.
///
/// # Errors
///
/// Returns the protocol selection error when no explicitly allowed backend is
/// available. Registry support is a candidate selection, not runtime proof.
pub fn select_capture_backend(
    report: &CapabilityReport,
    preference: CaptureBackendPreference,
    health: &BackendHealth,
) -> Result<CaptureBackend, cookie_cutter_wayland::CaptureBackendSelectionError> {
    let preference = match preference {
        CaptureBackendPreference::Auto => BackendPreference::Auto,
        CaptureBackendPreference::ExtImageCopy => BackendPreference::ExtImageCopy,
        CaptureBackendPreference::WlrScreencopy => BackendPreference::WlrScreencopy,
        CaptureBackendPreference::Portal => BackendPreference::Portal,
    };
    report
        .select_capture_backend(preference, health)
        .map(|selection| selection.backend)
}

/// Derives the capture transaction's hard limits from validated configuration.
#[must_use]
pub fn capture_options(config: &Config) -> WlrCaptureOptions {
    WlrCaptureOptions {
        overlay_cursor: config.capture.include_cursor,
        timeout: Duration::from_millis(u64::from(config.capture.capture_timeout_ms)),
        max_outputs: 32,
        max_dimension: config.limits.maximum_image_dimension,
        max_total_pixels: config.limits.maximum_capture_pixels(),
        max_frame_bytes: config
            .limits
            .maximum_image_memory_bytes()
            .min(i32::MAX as u64),
        max_transaction_bytes: config.limits.maximum_image_memory_bytes(),
    }
}

/// Converts validated protocol frames into tightly packed RGBA8 renderer inputs.
///
/// Captured bytes remain borrowed during conversion, and row padding is never
/// exposed to the renderer. The caller may release the raw transaction as soon
/// as this function returns.
///
/// # Errors
///
/// Returns an error when output placement is incomplete, transform/scale
/// metadata is ambiguous, or a frame layout does not match its bytes.
pub fn prepare_capture(
    transaction: &CaptureTransaction,
) -> Result<PreparedCapture, CapturePreparationError> {
    prepare_capture_inner(Cow::Borrowed(transaction), None)
}

fn prepare_capture_inner(
    transaction: Cow<'_, CaptureTransaction>,
    cancel: Option<&AtomicBool>,
) -> Result<PreparedCapture, CapturePreparationError> {
    let presentation_skew = transaction.presentation_skew();
    let started = Instant::now();
    let workers = conversion_workers(
        transaction.frames.len(),
        thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
    );
    let backend = transaction.backend;
    let topology_generation = transaction.topology_generation;
    let mut frames: Vec<_> = match transaction {
        Cow::Borrowed(tx) => tx.frames.iter().map(Cow::Borrowed).collect(),
        Cow::Owned(tx) => tx.frames.into_iter().map(Cow::Owned).collect(),
    };
    let outputs = prepare_frames(&mut frames, cancel, workers)?;
    eprintln!(
        "Cookie Cutter conversion: outputs={} workers={workers} convert_ms={:.1}",
        outputs.len(),
        started.elapsed().as_secs_f64() * 1_000.0
    );
    check_cancelled(cancel)?;
    let presentations = outputs
        .iter()
        .map(|output| CapturePresentation {
            output_name: output.snapshot.stable_id.clone(),
            logical_rect: output.snapshot.logical_rect,
            document_rect: Some(output.snapshot.logical_rect),
        })
        .collect();
    Ok(PreparedCapture {
        backend,
        topology_generation,
        presentation_skew,
        outputs,
        presentations,
        region_targets: Vec::new(),
        region_lookup: None,
        imported_image: None,
        memory_reservation: None,
    })
}

// Include the calling capture thread in the limit. No workers survive a capture.
fn conversion_workers(outputs: usize, available: usize) -> usize {
    outputs.min(available).clamp(1, 4)
}

fn prepare_frame_group(
    frames: &mut [Cow<'_, CaptureFrame>],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<CapturedOutput>, CapturePreparationError> {
    frames
        .iter_mut()
        .map(|frame| {
            check_cancelled(cancel)?;
            prepare_frame(frame, cancel)
        })
        .collect()
}

fn prepare_frames(
    frames: &mut [Cow<'_, CaptureFrame>],
    cancel: Option<&AtomicBool>,
    workers: usize,
) -> Result<Vec<CapturedOutput>, CapturePreparationError> {
    check_cancelled(cancel)?;
    let workers = conversion_workers(frames.len(), workers);
    if workers == 1 {
        return prepare_frame_group(frames, cancel);
    }
    thread::scope(|scope| {
        // Contiguous groups preserve transaction order regardless of completion order.
        let count = frames.len();
        let (first, mut remaining) = frames.split_at_mut(count / workers);
        let handles: Vec<_> = (1..workers)
            .map(|index| {
                let length = count * (index + 1) / workers - count * index / workers;
                let (group, rest) = std::mem::take(&mut remaining).split_at_mut(length);
                remaining = rest;
                thread::Builder::new()
                    .name("cookie-cutter-convert".to_owned())
                    .spawn_scoped(scope, move || prepare_frame_group(group, cancel))
            })
            .collect();
        let first = prepare_frame_group(first, cancel);
        // Join every worker even on cancellation/error before releasing the raw
        // transaction or its shared budget reservation. No partial result escapes.
        let remaining: Vec<_> = handles
            .into_iter()
            .map(|handle| match handle {
                Ok(handle) => handle
                    .join()
                    .unwrap_or(Err(CapturePreparationError::ConversionWorkerPanicked)),
                Err(error) => Err(CapturePreparationError::ConversionWorker(error)),
            })
            .collect();
        let mut outputs = first?;
        for group in remaining {
            outputs.extend(group?);
        }
        check_cancelled(cancel)?;
        Ok(outputs)
    })
}

/// Converts a charged raw transaction while accounting for the complete
/// raw-plus-packed-RGBA overlap, then transfers a packed-pixel lease into the
/// returned editor capture.
///
/// # Errors
///
/// Returns an error for ambiguous frame metadata, invalid pixels, arithmetic
/// overflow, or insufficient shared image-memory capacity.
pub fn prepare_capture_budgeted(
    transaction: BudgetedCaptureTransaction,
    memory_budget: &ImageMemoryBudget,
) -> Result<PreparedCapture, CapturePreparationError> {
    prepare_capture_budgeted_inner(transaction, memory_budget, None)
}

/// Converts a charged raw transaction while checking a shared cancellation
/// token before allocation and between every copied source row.
///
/// # Errors
///
/// Returns [`CapturePreparationError::Cancelled`] when `cancel` is set, in
/// addition to the validation and resource errors documented by
/// [`prepare_capture_budgeted`].
pub fn prepare_capture_budgeted_cancellable(
    transaction: BudgetedCaptureTransaction,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<PreparedCapture, CapturePreparationError> {
    prepare_capture_budgeted_inner(transaction, memory_budget, Some(cancel))
}

fn prepare_capture_budgeted_inner(
    transaction: BudgetedCaptureTransaction,
    memory_budget: &ImageMemoryBudget,
    cancel: Option<&AtomicBool>,
) -> Result<PreparedCapture, CapturePreparationError> {
    check_cancelled(cancel)?;
    if !memory_budget.owns(&transaction.memory_reservation()) {
        return Err(CapturePreparationError::MismatchedImageMemoryBudget);
    }
    let packed_bytes = transaction.frames.iter().try_fold(0_u64, |total, frame| {
        let frame_bytes = u64::from(frame.layout.width)
            .checked_mul(u64::from(frame.layout.height))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: memory_budget.limit(),
            })?;
        let frame_allocation_bytes =
            protected_mapping_allocation_bytes(frame_bytes).ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: memory_budget.limit(),
            })?;
        total
            .checked_add(frame_allocation_bytes)
            .ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: memory_budget.limit(),
            })
    })?;
    check_cancelled(cancel)?;
    let reservation = memory_budget.try_reserve(packed_bytes)?;
    // Keep the raw lease until every conversion worker has joined, even
    // when a packed buffer is moved directly into the sealed output.
    let raw = transaction.memory_reservation();
    let mut prepared = prepare_capture_inner(Cow::Owned(transaction.into_unbudgeted()), cancel)?;
    drop(raw);
    prepared.memory_reservation = Some(reservation);
    Ok(prepared)
}

/// Decodes an existing image and prepares it as a native-resolution editor document.
///
/// # Errors
///
/// Returns [`CapturePreparationError`] when monitor metadata is unusable, the
/// file cannot be read or decoded, configured resource limits are exceeded,
/// conversion fails, or cancellation is requested.
///
/// Physical monitor geometry remains separate from the image coordinate space: the egui
/// canvas fits the image onto one monitor, while annotations and final rendering continue
/// to address the source pixels one-for-one. Other monitors retain interactive editor
/// surfaces and toolbars but do not become export sources.
pub fn prepare_imported_image_budgeted_cancellable(
    backend: CaptureBackend,
    path: &Path,
    discovery: &DiscoverySnapshot,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<PreparedCapture, CapturePreparationError> {
    check_cancelled(Some(cancel))?;
    let presentations = import_presentations(&discovery.outputs)?;
    prepare_import(
        backend,
        path,
        presentations,
        discovery.generation,
        config,
        memory_budget,
        cancel,
    )
}

fn prepare_import(
    backend: CaptureBackend,
    path: &Path,
    mut presentations: Vec<CapturePresentation>,
    topology_generation: u64,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<PreparedCapture, CapturePreparationError> {
    let target_index =
        select_import_target(&presentations).ok_or(CapturePreparationError::NoImportOutput)?;
    let target_name = presentations[target_index].output_name.clone();
    let (pixbuf, mut peak_reservation) = decode_import_pixbuf(
        path,
        config,
        memory_budget,
        presentations.len().saturating_sub(1),
        cancel,
    )?;
    let width = u32::try_from(pixbuf.width())
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    let height = u32::try_from(pixbuf.height())
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    validate_import_dimensions(width, height, config)?;

    let imported = pixbuf_to_rgba(&pixbuf, width, height, cancel)?;
    drop(pixbuf);

    let image_rect = Rect::from_xywh(0.0, 0.0, f64::from(width), f64::from(height))?;
    presentations[target_index].document_rect = Some(image_rect);
    let mut imported = Some(imported);
    let mut outputs = Vec::with_capacity(presentations.len());
    for (index, presentation) in presentations.iter().enumerate() {
        check_cancelled(Some(cancel))?;
        let (logical_rect, image) = if index == target_index {
            (
                image_rect,
                imported
                    .take()
                    .ok_or_else(|| CapturePreparationError::ImportDecode {
                        reason: "the decoded image was assigned more than once".to_owned(),
                    })?,
            )
        } else {
            (dummy_document_rect(index)?, Image::transparent(1, 1)?)
        };
        let snapshot = OutputSnapshot::new(
            presentation.output_name.clone(),
            logical_rect,
            image.width(),
            image.height(),
            OutputTransform::Normal,
            120,
            ColorDescription::Srgb,
        )?;
        outputs.push(CapturedOutput::new(snapshot, image)?);
    }
    check_cancelled(Some(cancel))?;
    let retained_bytes = outputs.iter().try_fold(0_u64, |total, output| {
        total
            .checked_add(u64::try_from(output.image.allocation_bytes()).unwrap_or(u64::MAX))
            .ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: memory_budget.limit(),
            })
    })?;
    let memory_reservation = peak_reservation.try_split_off(retained_bytes)?;
    drop(peak_reservation);

    Ok(PreparedCapture {
        backend,
        topology_generation,
        presentation_skew: Duration::ZERO,
        outputs,
        presentations,
        region_targets: Vec::new(),
        region_lookup: None,
        imported_image: Some(ImportedImageSession {
            target_output_name: target_name,
            image_rect,
        }),
        memory_reservation: Some(memory_reservation),
    })
}

fn import_presentations(
    outputs: &[OutputInfo],
) -> Result<Vec<CapturePresentation>, CapturePreparationError> {
    let mut presentations = outputs
        .iter()
        .map(|output| {
            let output_name = output_name(output);
            let (x, y) = output.logical_position.ok_or_else(|| {
                CapturePreparationError::MissingLogicalPosition {
                    output: output_name.clone(),
                }
            })?;
            let (width, height) =
                output
                    .logical_size
                    .ok_or_else(|| CapturePreparationError::MissingLogicalSize {
                        output: output_name.clone(),
                    })?;
            if width <= 0 || height <= 0 {
                return Err(CapturePreparationError::InvalidLogicalSize {
                    output: output_name,
                    width,
                    height,
                });
            }
            Ok(CapturePresentation {
                output_name,
                logical_rect: Rect::from_xywh(
                    f64::from(x),
                    f64::from(y),
                    f64::from(width),
                    f64::from(height),
                )?,
                document_rect: None,
            })
        })
        .collect::<Result<Vec<_>, CapturePreparationError>>()?;
    presentations.sort_by(|left, right| {
        left.logical_rect
            .min
            .y
            .total_cmp(&right.logical_rect.min.y)
            .then_with(|| left.logical_rect.min.x.total_cmp(&right.logical_rect.min.x))
            .then_with(|| left.output_name.cmp(&right.output_name))
    });
    if presentations.is_empty() {
        return Err(CapturePreparationError::NoImportOutput);
    }
    Ok(presentations)
}

fn select_import_target(presentations: &[CapturePresentation]) -> Option<usize> {
    let origin = Point::new(0.0, 0.0);
    presentations
        .iter()
        .position(|presentation| presentation.logical_rect.contains(origin))
        .or((!presentations.is_empty()).then_some(0))
}

fn decode_import_pixbuf(
    path: &Path,
    config: &Config,
    memory_budget: &ImageMemoryBudget,
    dummy_output_count: usize,
    cancel: &AtomicBool,
) -> Result<(gdk_pixbuf::Pixbuf, ImageMemoryReservation), CapturePreparationError> {
    // A portal or CLI may supply a non-regular file. Do not block opening a
    // FIFO before the regular-file check can reject it.
    let mut file = File::options()
        .read(true)
        .custom_flags(
            i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).expect("O_NONBLOCK fits i32"),
        )
        .open(path)
        .map_err(|source| CapturePreparationError::ImportIo {
            operation: "open",
            source,
        })?;
    let metadata = file
        .metadata()
        .map_err(|source| CapturePreparationError::ImportIo {
            operation: "inspect",
            source,
        })?;
    if !metadata.is_file() {
        return Err(CapturePreparationError::ImportDecode {
            reason: "input is not a regular file".to_owned(),
        });
    }
    let input_limit = config.limits.maximum_image_memory_bytes();
    if metadata.len() == 0 {
        return Err(CapturePreparationError::ImportDecode {
            reason: "input is empty".to_owned(),
        });
    }
    if metadata.len() > input_limit {
        return Err(CoreError::ResourceLimit {
            resource: "imported_image_bytes",
            required: metadata.len(),
            limit: input_limit,
        }
        .into());
    }

    let loader = PixbufLoader::new();
    let callback_error = Rc::new(RefCell::new(None::<CapturePreparationError>));
    let callback_error_writer = Rc::clone(&callback_error);
    let peak_reservation = Rc::new(RefCell::new(None::<ImageMemoryReservation>));
    let peak_reservation_writer = Rc::clone(&peak_reservation);
    let callback_budget = memory_budget.clone();
    let maximum_dimension = config.limits.maximum_image_dimension;
    let maximum_pixels = config.limits.maximum_capture_pixels();
    loader.connect_size_prepared(move |loader, width, height| {
        let dimensions = u32::try_from(width).ok().zip(u32::try_from(height).ok());
        let pixels =
            dimensions.and_then(|(width, height)| u64::from(width).checked_mul(u64::from(height)));
        let valid = dimensions.is_some_and(|(width, height)| {
            width > 0
                && height > 0
                && width <= maximum_dimension
                && height <= maximum_dimension
                && pixels.is_some_and(|pixels| pixels <= maximum_pixels)
        });
        let reservation = pixels
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(|pixel_bytes| {
                protected_mapping_allocation_bytes(pixel_bytes).and_then(|protected| {
                    pixel_bytes
                        .checked_mul(2)
                        .and_then(|bytes| bytes.checked_add(protected))
                })
            })
            .and_then(|bytes| {
                protected_mapping_allocation_bytes(4)
                    .and_then(|dummy| {
                        dummy.checked_mul(u64::try_from(dummy_output_count).unwrap_or(u64::MAX))
                    })
                    .and_then(|dummy| bytes.checked_add(dummy))
            })
            .ok_or(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required: u64::MAX,
                limit: callback_budget.limit(),
            })
            .and_then(|bytes| callback_budget.try_reserve(bytes).map_err(CoreError::from));
        if !valid || reservation.is_err() {
            let error = reservation
                .err()
                .unwrap_or_else(|| CoreError::ResourceLimit {
                    resource: "imported_image_pixels",
                    required: pixels.unwrap_or(u64::MAX),
                    limit: maximum_pixels,
                });
            *callback_error_writer.borrow_mut() = Some(error.into());
            // Prevent the format loader from allocating the advertised image
            // while the worker unwinds with a resource-limit error.
            loader.set_size(1, 1);
        } else {
            *peak_reservation_writer.borrow_mut() = reservation.ok();
        }
    });

    let mut buffer = [0_u8; 16 * 1024];
    loop {
        check_cancelled(Some(cancel))?;
        let count = file
            .read(&mut buffer)
            .map_err(|source| CapturePreparationError::ImportIo {
                operation: "read",
                source,
            })?;
        if count == 0 {
            break;
        }
        let write_result = loader.write(&buffer[..count]);
        if let Some(error) = callback_error.borrow_mut().take() {
            return Err(error);
        }
        write_result.map_err(|error| CapturePreparationError::ImportDecode {
            reason: error.to_string(),
        })?;
    }
    let close_result = loader.close();
    if let Some(error) = callback_error.borrow_mut().take() {
        return Err(error);
    }
    close_result.map_err(|error| CapturePreparationError::ImportDecode {
        reason: error.to_string(),
    })?;
    check_cancelled(Some(cancel))?;
    let pixbuf = loader
        .pixbuf()
        .ok_or_else(|| CapturePreparationError::ImportDecode {
            reason: "decoder produced no image".to_owned(),
        })?;
    let reservation = peak_reservation.borrow_mut().take().ok_or_else(|| {
        CapturePreparationError::ImportDecode {
            reason: "decoder did not report image dimensions".to_owned(),
        }
    })?;
    Ok((pixbuf, reservation))
}

fn validate_import_dimensions(
    width: u32,
    height: u32,
    config: &Config,
) -> Result<(), CapturePreparationError> {
    if width == 0 || height == 0 {
        return Err(CapturePreparationError::ImportDecode {
            reason: "decoded image has empty dimensions".to_owned(),
        });
    }
    let pixels =
        u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or(CoreError::ResourceLimit {
                resource: "imported_image_pixels",
                required: u64::MAX,
                limit: config.limits.maximum_capture_pixels(),
            })?;
    if width > config.limits.maximum_image_dimension
        || height > config.limits.maximum_image_dimension
        || pixels > config.limits.maximum_capture_pixels()
    {
        return Err(CoreError::ResourceLimit {
            resource: "imported_image_pixels",
            required: pixels,
            limit: config.limits.maximum_capture_pixels(),
        }
        .into());
    }
    Ok(())
}

fn pixbuf_to_rgba(
    pixbuf: &gdk_pixbuf::Pixbuf,
    width: u32,
    height: u32,
    cancel: &AtomicBool,
) -> Result<Image, CapturePreparationError> {
    if pixbuf.colorspace() != Colorspace::Rgb
        || pixbuf.bits_per_sample() != 8
        || !matches!(pixbuf.n_channels(), 3 | 4)
    {
        return Err(CapturePreparationError::UnsupportedImportPixelLayout);
    }
    let channels = usize::try_from(pixbuf.n_channels())
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    let rowstride = usize::try_from(pixbuf.rowstride())
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    let width_usize = usize::try_from(width)
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    let source_row_bytes = width_usize
        .checked_mul(channels)
        .ok_or(CapturePreparationError::UnsupportedImportPixelLayout)?;
    if rowstride < source_row_bytes {
        return Err(CapturePreparationError::UnsupportedImportPixelLayout);
    }
    let pixels = pixbuf.read_pixel_bytes();
    let source = pixels.as_ref();
    let height_usize = usize::try_from(height)
        .map_err(|_| CapturePreparationError::UnsupportedImportPixelLayout)?;
    let minimum = rowstride
        .checked_mul(height_usize.saturating_sub(1))
        .and_then(|bytes| bytes.checked_add(source_row_bytes))
        .ok_or(CapturePreparationError::UnsupportedImportPixelLayout)?;
    if source.len() < minimum {
        return Err(CapturePreparationError::UnsupportedImportPixelLayout);
    }
    let destination_row_bytes = width_usize
        .checked_mul(4)
        .ok_or(CapturePreparationError::UnsupportedImportPixelLayout)?;
    // Convert directly into the sealed frame that the editor will map.
    // Keep the decoder reservation until both conversion and sealing finish.
    let length = destination_row_bytes
        .checked_mul(height_usize)
        .ok_or(CapturePreparationError::UnsupportedImportPixelLayout)?;
    let mut frame = cookie_cutter_shared_memory::FrameBuilder::new(length)
        .map_err(CapturePreparationError::SharedFrame)?;
    let mut opaque = true;
    for (input, output) in source
        .chunks(rowstride)
        .zip(frame.as_mut_slice().chunks_exact_mut(destination_row_bytes))
    {
        check_cancelled(Some(cancel))?;
        if channels == 4 {
            output.copy_from_slice(&input[..source_row_bytes]);
            opaque = opaque && output.chunks_exact(4).all(|p| p[3] == 255);
        } else {
            for (rgb, rgba) in input[..source_row_bytes]
                .chunks_exact(3)
                .zip(output.chunks_exact_mut(4))
            {
                rgba.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }
    check_cancelled(Some(cancel))?;
    let shared = frame
        .finish()
        .map_err(CapturePreparationError::SharedFrame)?;
    Ok(Image::from_shared_rgba_with_opacity(
        width, height, shared, opaque,
    )?)
}

fn dummy_document_rect(index: usize) -> Result<Rect<GlobalLogical>, CoreError> {
    #[allow(
        clippy::cast_precision_loss,
        reason = "the editor supports at most 32 monitors, exactly representable in f64"
    )]
    let offset = index as f64 * 4.0;
    Rect::from_xywh(
        -1_000_000_000_000.0 - offset,
        -1_000_000_000_000.0,
        1.0,
        1.0,
    )
}

fn prepare_frame(
    frame: &mut Cow<'_, CaptureFrame>,
    cancel: Option<&AtomicBool>,
) -> Result<CapturedOutput, CapturePreparationError> {
    check_cancelled(cancel)?;
    let output_name = output_name(&frame.output);
    let snapshot = output_snapshot(&frame.output, frame, &output_name)?;
    let image = convert_to_rgba(frame, &output_name, cancel)?;
    check_cancelled(cancel)?;
    CapturedOutput::new(snapshot, image).map_err(Into::into)
}

fn output_snapshot(
    output: &OutputInfo,
    frame: &CaptureFrame,
    output_name: &str,
) -> Result<OutputSnapshot, CapturePreparationError> {
    let (logical_x, logical_y) =
        output
            .logical_position
            .ok_or_else(|| CapturePreparationError::MissingLogicalPosition {
                output: output_name.to_owned(),
            })?;
    let (logical_width, logical_height) =
        output
            .logical_size
            .ok_or_else(|| CapturePreparationError::MissingLogicalSize {
                output: output_name.to_owned(),
            })?;
    if logical_width <= 0 || logical_height <= 0 {
        return Err(CapturePreparationError::InvalidLogicalSize {
            output: output_name.to_owned(),
            width: logical_width,
            height: logical_height,
        });
    }

    // Capture protocols describe the buffer transform independently of the
    // latest registry metadata. The frame-local value is authoritative for
    // the immutable bytes in this transaction.
    let transform = convert_transform(frame.buffer_transform, output_name)?;
    let (oriented_width, oriented_height) = if transform.swaps_axes() {
        (frame.layout.height, frame.layout.width)
    } else {
        (frame.layout.width, frame.layout.height)
    };
    let scale_x = f64::from(oriented_width) / f64::from(logical_width);
    let scale_y = f64::from(oriented_height) / f64::from(logical_height);
    let scale_tolerance = 1.0 / 240.0;
    if !scale_x.is_finite()
        || !scale_y.is_finite()
        || scale_x <= 0.0
        || scale_y <= 0.0
        || (scale_x - scale_y).abs() > scale_tolerance
    {
        return Err(CapturePreparationError::InconsistentScale {
            output: output_name.to_owned(),
        });
    }
    let scale_120_f64 = ((scale_x + scale_y) * 60.0).round();
    if !(1.0..=f64::from(u32::MAX)).contains(&scale_120_f64) {
        return Err(CapturePreparationError::InvalidScale {
            output: output_name.to_owned(),
        });
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the preceding range check proves this is a positive u32"
    )]
    let fractional_scale_120 = scale_120_f64 as u32;
    let represented_scale = f64::from(fractional_scale_120) / 120.0;
    if (represented_scale - scale_x).abs() > scale_tolerance
        || (represented_scale - scale_y).abs() > scale_tolerance
    {
        return Err(CapturePreparationError::InvalidScale {
            output: output_name.to_owned(),
        });
    }

    let logical_rect = Rect::<GlobalLogical>::from_xywh(
        f64::from(logical_x),
        f64::from(logical_y),
        f64::from(logical_width),
        f64::from(logical_height),
    )?;
    OutputSnapshot::new(
        output_name,
        logical_rect,
        frame.layout.width,
        frame.layout.height,
        transform,
        fractional_scale_120,
        ColorDescription::Srgb,
    )
    .map_err(Into::into)
}

fn convert_transform(
    transform: cookie_cutter_wayland::OutputTransform,
    output_name: &str,
) -> Result<OutputTransform, CapturePreparationError> {
    use cookie_cutter_wayland::OutputTransform as WaylandTransform;

    match transform {
        WaylandTransform::Normal => Ok(OutputTransform::Normal),
        WaylandTransform::Rotate90 => Ok(OutputTransform::Rotate90),
        WaylandTransform::Rotate180 => Ok(OutputTransform::Rotate180),
        WaylandTransform::Rotate270 => Ok(OutputTransform::Rotate270),
        WaylandTransform::Flipped => Ok(OutputTransform::Flipped),
        WaylandTransform::Flipped90 => Ok(OutputTransform::Flipped90),
        WaylandTransform::Flipped180 => Ok(OutputTransform::Flipped180),
        WaylandTransform::Flipped270 => Ok(OutputTransform::Flipped270),
        WaylandTransform::Unknown(raw) => Err(CapturePreparationError::UnknownTransform {
            output: output_name.to_owned(),
            raw,
        }),
    }
}

fn convert_to_rgba(
    frame: &mut Cow<'_, CaptureFrame>,
    output_name: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Image, CapturePreparationError> {
    let width = usize::try_from(frame.layout.width).map_err(|_| {
        CapturePreparationError::FrameLayoutOverflow {
            output: output_name.to_owned(),
        }
    })?;
    let height = usize::try_from(frame.layout.height).map_err(|_| {
        CapturePreparationError::FrameLayoutOverflow {
            output: output_name.to_owned(),
        }
    })?;
    let stride = usize::try_from(frame.layout.stride).map_err(|_| {
        CapturePreparationError::FrameLayoutOverflow {
            output: output_name.to_owned(),
        }
    })?;
    let row_bytes =
        width
            .checked_mul(4)
            .ok_or_else(|| CapturePreparationError::FrameLayoutOverflow {
                output: output_name.to_owned(),
            })?;
    let minimum =
        stride
            .checked_mul(height)
            .ok_or_else(|| CapturePreparationError::FrameLayoutOverflow {
                output: output_name.to_owned(),
            })?;
    if stride < row_bytes || frame.bytes.len() < minimum {
        return Err(CapturePreparationError::FrameLength {
            output: output_name.to_owned(),
            minimum,
            actual: frame.bytes.len(),
        });
    }
    row_bytes
        .checked_mul(height)
        .ok_or_else(|| CapturePreparationError::FrameLayoutOverflow {
            output: output_name.to_owned(),
        })?;
    check_cancelled(cancel)?;
    let reusable = match frame {
        Cow::Owned(owned) if stride == row_bytes && owned.bytes.len() == minimum => {
            owned.bytes.take_builder()
        }
        _ => None,
    };
    let mut pixels = if let Some(private) = reusable {
        private
    } else {
        let mut packed = cookie_cutter_shared_memory::FrameBuilder::new(row_bytes * height)
            .map_err(CapturePreparationError::SharedFrame)?;
        for (source, target) in frame.bytes[..minimum]
            .chunks_exact(stride)
            .zip(packed.as_mut_slice().chunks_exact_mut(row_bytes))
        {
            check_cancelled(cancel)?;
            target.copy_from_slice(&source[..row_bytes]);
        }
        packed
    };
    let mut alpha_bits = 255_u8;
    for row in pixels.as_mut_slice().chunks_exact_mut(row_bytes) {
        check_cancelled(cancel)?;
        let dst = row.as_chunks_mut::<4>().0;
        match frame.layout.format {
            ShmPixelFormat::Xrgb8888 if cfg!(target_endian = "little") => {
                for p in dst {
                    p.swap(0, 2);
                    p[3] = 255;
                }
            }
            ShmPixelFormat::Xbgr8888 if cfg!(target_endian = "little") => {
                for p in dst {
                    p[3] = 255;
                }
            }
            ShmPixelFormat::Abgr8888 if cfg!(target_endian = "little") => {
                alpha_bits &= dst.iter().fold(255, |a, p| a & p[3]);
            }
            ShmPixelFormat::Argb8888 if cfg!(target_endian = "little") => {
                for p in dst {
                    p.swap(0, 2);
                    alpha_bits &= p[3];
                }
            }
            format => {
                for p in dst {
                    *p = decode_pixel(format, p);
                    alpha_bits &= p[3];
                }
            }
        }
    }
    check_cancelled(cancel)?;
    let pixels = pixels
        .finish()
        .map_err(CapturePreparationError::SharedFrame)?;
    Ok(Image::from_shared_rgba_with_opacity(
        frame.layout.width,
        frame.layout.height,
        pixels,
        alpha_bits == 255,
    )?)
}

fn check_cancelled(cancel: Option<&AtomicBool>) -> Result<(), CapturePreparationError> {
    if cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)) {
        Err(CapturePreparationError::Cancelled)
    } else {
        Ok(())
    }
}

fn decode_pixel(format: ShmPixelFormat, pixel: &[u8]) -> [u8; 4] {
    let packed = u32::from_ne_bytes(
        pixel
            .try_into()
            .expect("callers provide one validated four-byte pixel"),
    );
    let byte = |shift: u32| {
        u8::try_from((packed >> shift) & 0xff_u32).expect("the value is masked to one byte")
    };
    match format {
        // wl_shm/DRM names describe components in a native-endian packed
        // integer, so decoding the integer first is correct on either endian.
        ShmPixelFormat::Argb8888 => [byte(16), byte(8), byte(0), byte(24)],
        ShmPixelFormat::Xrgb8888 => [byte(16), byte(8), byte(0), 255],
        ShmPixelFormat::Abgr8888 => [byte(0), byte(8), byte(16), byte(24)],
        ShmPixelFormat::Xbgr8888 => [byte(0), byte(8), byte(16), 255],
        ShmPixelFormat::Rgba8888 => [byte(24), byte(16), byte(8), byte(0)],
        ShmPixelFormat::Rgbx8888 => [byte(24), byte(16), byte(8), 255],
        ShmPixelFormat::Bgra8888 => [byte(8), byte(16), byte(24), byte(0)],
        ShmPixelFormat::Bgrx8888 => [byte(8), byte(16), byte(24), 255],
        ShmPixelFormat::Other(_) => unreachable!("capture validation rejects unknown formats"),
    }
}

fn output_name(output: &OutputInfo) -> String {
    output
        .name
        .clone()
        .unwrap_or_else(|| format!("wl-output-{}", output.registry_name))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use cookie_cutter_wayland::{
        BudgetedCaptureTransaction, CapabilityReport, CaptureFrameLayout, DiscoverySnapshot,
        OutputSubpixel, PresentationTimestamp,
    };

    use super::*;

    #[derive(Debug)]
    struct TemporaryImage(PathBuf);

    impl TemporaryImage {
        fn png(image: &Image) -> Self {
            let path = std::env::temp_dir()
                .join(format!("cookie-cutter-import-{}.png", uuid::Uuid::new_v4()));
            std::fs::write(&path, cookie_cutter_render::encode_png(image).unwrap()).unwrap();
            Self(path)
        }
    }

    impl Drop for TemporaryImage {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn output(transform: cookie_cutter_wayland::OutputTransform) -> OutputInfo {
        OutputInfo {
            registry_name: 7,
            advertised_version: 4,
            name: Some("DP-1".to_owned()),
            description: None,
            make: None,
            model: None,
            compositor_position: None,
            physical_size_mm: None,
            subpixel: OutputSubpixel::Unknown,
            transform,
            scale: 1,
            modes: Vec::new(),
            logical_position: Some((-100, 20)),
            logical_size: Some((2, 1)),
            wl_done: true,
            xdg_done: true,
        }
    }

    fn frame(format: ShmPixelFormat, bytes: Vec<u8>) -> CaptureFrame {
        CaptureFrame {
            transaction_index: 0,
            output: output(cookie_cutter_wayland::OutputTransform::Normal),
            layout: CaptureFrameLayout {
                width: 2,
                height: 1,
                stride: 12,
                format,
            },
            buffer_transform: cookie_cutter_wayland::OutputTransform::Normal,
            source_y_inverted: false,
            source_flags: 0,
            presentation_timestamp: PresentationTimestamp {
                seconds: 1,
                nanoseconds: 2,
            },
            damage: Vec::new(),
            bytes: bytes.into(),
        }
    }

    fn import_output(name: &str, x: i32, width: i32, height: i32) -> OutputInfo {
        let mut output = output(cookie_cutter_wayland::OutputTransform::Normal);
        output.name = Some(name.to_owned());
        output.logical_position = Some((x, 0));
        output.logical_size = Some((width, height));
        output
    }

    #[test]
    fn portal_pixels_map_negative_origins_gaps_and_scaled_rotated_outputs() {
        let mut image = Image::transparent(8, 4).unwrap();
        for y in 0_u8..4 {
            for x in 0_u8..8 {
                image.set_pixel(u32::from(x), u32::from(y), [x, y, 42, 255]);
            }
        }
        let file = TemporaryImage::png(&image);
        let mut left = import_output("left", -2, 2, 2);
        left.logical_position = Some((-2, -1));
        left.transform = cookie_cutter_wayland::OutputTransform::Rotate90;
        let discovery = DiscoverySnapshot {
            generation: 9,
            capabilities: CapabilityReport::from_advertised(&[], &[]),
            outputs: vec![left, import_output("right", 0, 2, 1)],
            seats: vec![],
            events: vec![],
        };
        let config = Config::default();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let capture = prepare_portal_capture(
            &file.0,
            &discovery,
            &config,
            &budget,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(capture.backend, CaptureBackend::Portal);
        assert!(capture.imported_image.is_none());
        assert_eq!(
            (
                capture.outputs[0].image.width(),
                capture.outputs[0].image.height()
            ),
            (4, 4)
        );
        assert_eq!(capture.outputs[0].image.pixel(3, 3), Some([3, 3, 42, 255]));
        assert_eq!(capture.outputs[1].image.pixel(0, 0), Some([4, 2, 42, 255]));
        assert_eq!(
            capture.outputs[0].snapshot.transform,
            OutputTransform::Normal
        );
        assert_eq!(capture.outputs[1].snapshot.fractional_scale_120, 240);
        assert_eq!(
            capture.presentations[1].logical_rect.min,
            Point::new(0.0, 0.0)
        );
        assert_eq!(
            capture.memory_reservation().unwrap().bytes(),
            capture.image_bytes()
        );
        // GdkPixbuf's read_pixel_bytes can copy the mutable crop into GBytes.
        // A ceiling covering only decoded pixels plus retained images is too low.
        let missing_read_copy = ImageMemoryBudget::new(capture.image_bytes() + 8 * 4 * 4);
        assert!(matches!(
            prepare_portal_capture(
                &file.0,
                &discovery,
                &config,
                &missing_read_copy,
                &AtomicBool::new(false)
            ),
            Err(CapturePreparationError::Core(
                CoreError::ResourceLimit { .. }
            ))
        ));
        assert!(file.0.exists(), "portal-owned file must not be removed");
        let mut wrong = discovery.clone();
        wrong.outputs[1].logical_size = Some((2, 9));
        assert!(matches!(
            prepare_portal_capture(&file.0, &wrong, &config, &budget, &AtomicBool::new(false)),
            Err(CapturePreparationError::PortalGeometry)
        ));
        assert!(matches!(
            prepare_portal_capture(
                &file.0,
                &discovery,
                &config,
                &budget,
                &AtomicBool::new(true)
            ),
            Err(CapturePreparationError::Cancelled)
        ));
        let tiny = ImageMemoryBudget::new(1);
        assert!(
            prepare_portal_capture(&file.0, &discovery, &config, &tiny, &AtomicBool::new(false))
                .is_err()
        );
    }

    #[test]
    fn returned_fifo_is_rejected_without_waiting_for_a_writer() {
        let path =
            std::env::temp_dir().join(format!("cookie-cutter-fifo-{}", uuid::Uuid::new_v4()));
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &path,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        let file = TemporaryImage(path);
        let config = Config::default();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        assert!(matches!(
            decode_import_pixbuf(&file.0, &config, &budget, 0, &AtomicBool::new(false)),
            Err(CapturePreparationError::ImportDecode { .. })
        ));
    }

    #[test]
    fn imported_png_preserves_native_pixels_and_separates_monitor_placement() {
        let source = Image::from_rgba(
            3,
            2,
            vec![
                1, 2, 3, 255, 4, 5, 6, 128, 7, 8, 9, 0, 10, 11, 12, 255, 13, 14, 15, 255, 16, 17,
                18, 255,
            ],
        )
        .unwrap();
        let file = TemporaryImage::png(&source);
        let discovery = DiscoverySnapshot {
            generation: 42,
            capabilities: CapabilityReport::from_advertised(&[], &[]),
            outputs: vec![
                import_output("DP-1", 0, 1_920, 1_080),
                import_output("DP-2", 1_920, 2_560, 1_440),
            ],
            seats: vec![],
            events: vec![],
        };
        let config = Config::default();
        let budget = ImageMemoryBudget::new(config.limits.maximum_image_memory_bytes());
        let cancel = AtomicBool::new(false);

        let prepared = prepare_imported_image_budgeted_cancellable(
            CaptureBackend::WlrScreencopy,
            &file.0,
            &discovery,
            &config,
            &budget,
            &cancel,
        )
        .unwrap();

        assert_eq!(prepared.topology_generation, 42);
        assert_eq!(prepared.outputs.len(), 2);
        assert_eq!(prepared.presentations.len(), 2);
        assert_eq!(
            prepared.imported_image.as_ref().unwrap().target_output_name,
            "DP-1"
        );
        assert_eq!(
            prepared.implicit_region().unwrap(),
            Rect::from_xywh(0.0, 0.0, 3.0, 2.0).unwrap()
        );
        assert_eq!(prepared.outputs[0].image, source);
        assert!(prepared.outputs[0].image.shared_frame_fd().is_some());
        assert!(!prepared.outputs[0].image.known_opaque());
        assert_eq!(
            prepared.presentations[0].logical_rect,
            Rect::from_xywh(0.0, 0.0, 1_920.0, 1_080.0).unwrap()
        );
        assert_eq!(
            prepared.presentations[0].document_rect,
            prepared.implicit_region()
        );
        assert!(prepared.presentations[1].document_rect.is_none());
        assert!(prepared.outputs[1].snapshot.logical_rect.min.x < -1_000_000_000.0);
        assert!(budget.in_use() > 0);
        drop(prepared);
        assert_eq!(budget.in_use(), 0);

        let tiny_budget = ImageMemoryBudget::new(4);
        assert!(matches!(
            prepare_imported_image_budgeted_cancellable(
                CaptureBackend::WlrScreencopy,
                &file.0,
                &discovery,
                &config,
                &tiny_budget,
                &cancel,
            ),
            Err(CapturePreparationError::Core(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                ..
            }))
        ));
        assert_eq!(tiny_budget.in_use(), 0);
    }

    #[test]
    fn rgb_import_ignores_row_padding_and_shares_opaque_pixels() {
        // The last row has no trailing padding.
        let pixbuf = gdk_pixbuf::Pixbuf::from_mut_slice(
            vec![1_u8, 2, 3, 99, 4, 5, 6],
            Colorspace::Rgb,
            false,
            8,
            1,
            2,
            4,
        );
        let image = pixbuf_to_rgba(&pixbuf, 1, 2, &AtomicBool::new(false)).unwrap();
        assert_eq!(image.as_rgba(), &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(image.known_opaque());
        assert!(image.shared_frame_fd().is_some());
        assert!(matches!(
            pixbuf_to_rgba(&pixbuf, 1, 2, &AtomicBool::new(true)),
            Err(CapturePreparationError::Cancelled)
        ));
    }

    fn multi_output_transaction() -> CaptureTransaction {
        let frames = (0..7)
            .map(|index| {
                let mut bytes = Vec::new();
                bytes.extend_from_slice(&(0x0401_0203_u32 + index).to_ne_bytes());
                bytes.extend_from_slice(&0x280a_141e_u32.to_ne_bytes());
                bytes.extend_from_slice(&[99; 4]);
                let mut frame = frame(ShmPixelFormat::Argb8888, bytes);
                frame.output.name = Some(format!("DP-{index}"));
                frame
            })
            .collect();
        CaptureTransaction {
            backend: CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            frames,
        }
    }

    fn borrowed(frames: &[CaptureFrame]) -> Vec<Cow<'_, CaptureFrame>> {
        frames.iter().map(Cow::Borrowed).collect()
    }

    #[test]
    fn parallel_conversion_preserves_order_pixels_and_shared_storage() {
        let transaction = multi_output_transaction();
        let serial = prepare_frames(&mut borrowed(&transaction.frames), None, 1).unwrap();
        for workers in [2, 3, 4, usize::MAX] {
            let parallel =
                prepare_frames(&mut borrowed(&transaction.frames), None, workers).unwrap();
            assert_eq!(parallel.len(), serial.len());
            for (actual, expected) in parallel.iter().zip(&serial) {
                assert_eq!(actual.snapshot, expected.snapshot);
                assert_eq!(actual.image, expected.image);
                assert!(actual.image.shared_frame_fd().is_some());
            }
        }
        assert!(prepare_frames(&mut [], None, 4).unwrap().is_empty());
        assert_eq!(conversion_workers(32, 64), 4);
        assert_eq!(conversion_workers(3, 64), 3);
        assert_eq!(conversion_workers(3, 2), 2);
        assert_eq!(conversion_workers(3, 1), 1);
    }

    #[test]
    fn parallel_conversion_rejects_the_first_bad_frame_without_partial_results() {
        let mut transaction = multi_output_transaction();
        // Errors in separate worker groups must retain transaction ordering.
        transaction.frames[2].layout.stride = 1;
        transaction.frames[6].layout.stride = 1;
        assert!(matches!(
            prepare_frames(&mut borrowed(&transaction.frames), None, 4),
            Err(CapturePreparationError::FrameLength { output, .. }) if output == "DP-2"
        ));
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            prepare_frames(&mut borrowed(&transaction.frames), Some(&cancel), 4),
            Err(CapturePreparationError::Cancelled)
        ));
    }

    #[test]
    fn multi_output_conversion_keeps_the_raw_and_shared_memory_ceiling() {
        let bytes = 7 * 65_536;
        let budget = ImageMemoryBudget::new(2 * bytes);
        let charged =
            BudgetedCaptureTransaction::try_new(multi_output_transaction(), &budget).unwrap();
        let capture = prepare_capture_budgeted(charged, &budget).unwrap();
        assert_eq!(budget.in_use(), bytes);
        assert_eq!(capture.image_bytes(), bytes);
        drop(capture);
        assert_eq!(budget.in_use(), 0);

        let mut transaction = multi_output_transaction();
        transaction.frames[6].layout.stride = 1;
        let charged = BudgetedCaptureTransaction::try_new(transaction, &budget).unwrap();
        assert!(prepare_capture_budgeted(charged, &budget).is_err());
        assert_eq!(budget.in_use(), 0);

        let retained = budget.try_reserve(1).unwrap();
        let charged =
            BudgetedCaptureTransaction::try_new(multi_output_transaction(), &budget).unwrap();
        assert!(prepare_capture_budgeted(charged, &budget).is_err());
        assert_eq!(budget.in_use(), 1);
        drop(retained);
    }

    #[test]
    fn argb_rows_become_tightly_packed_rgba_without_padding() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x0401_0203_u32.to_ne_bytes());
        bytes.extend_from_slice(&0x280a_141e_u32.to_ne_bytes());
        bytes.extend_from_slice(&[99; 4]);
        let frame = frame(ShmPixelFormat::Argb8888, bytes);
        let output = prepare_frame(&mut Cow::Borrowed(&frame), None).unwrap();
        assert_eq!(output.image.as_rgba(), &[1, 2, 3, 4, 10, 20, 30, 40]);
        assert_eq!(output.snapshot.stable_id, "DP-1");
        assert_eq!(output.snapshot.fractional_scale_120, 120);
        assert_eq!(
            output.snapshot.logical_rect.min.x.to_bits(),
            (-100.0_f64).to_bits()
        );
    }

    #[test]
    fn raw_and_packed_capture_bytes_share_the_process_budget_during_conversion() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x0401_0203_u32.to_ne_bytes());
        bytes.extend_from_slice(&0x280a_141e_u32.to_ne_bytes());
        bytes.extend_from_slice(&[99; 4]);
        let transaction = CaptureTransaction {
            backend: CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            frames: vec![frame(ShmPixelFormat::Argb8888, bytes.clone())],
        };
        let budget = ImageMemoryBudget::new(131_072);
        let charged = BudgetedCaptureTransaction::try_new(transaction, &budget).unwrap();
        assert_eq!(budget.in_use(), 65_536);
        let prepared = prepare_capture_budgeted(charged, &budget).unwrap();
        assert_eq!(budget.in_use(), 65_536);
        assert_eq!(prepared.image_bytes(), 65_536);
        drop(prepared);
        assert_eq!(budget.in_use(), 0);

        let retained = budget.try_reserve(1).unwrap();
        let transaction = CaptureTransaction {
            backend: CaptureBackend::WlrScreencopy,
            topology_generation: 2,
            frames: vec![frame(ShmPixelFormat::Argb8888, bytes)],
        };
        let charged = BudgetedCaptureTransaction::try_new(transaction, &budget).unwrap();
        assert!(matches!(
            prepare_capture_budgeted(charged, &budget),
            Err(CapturePreparationError::Core(CoreError::ResourceLimit {
                resource: "image_memory_bytes",
                required,
                limit: 131_072,
            })) if required > 131_072
        ));
        drop(retained);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn charged_capture_cannot_be_converted_against_a_different_budget() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x0401_0203_u32.to_ne_bytes());
        bytes.extend_from_slice(&0x280a_141e_u32.to_ne_bytes());
        bytes.extend_from_slice(&[99; 4]);
        let transaction = CaptureTransaction {
            backend: CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            frames: vec![frame(ShmPixelFormat::Argb8888, bytes)],
        };
        let raw_budget = ImageMemoryBudget::new(65_536);
        let supplied_budget = ImageMemoryBudget::new(65_536);
        let charged = BudgetedCaptureTransaction::try_new(transaction, &raw_budget).unwrap();
        assert_eq!(raw_budget.in_use(), 65_536);

        assert!(matches!(
            prepare_capture_budgeted(charged, &supplied_budget),
            Err(CapturePreparationError::MismatchedImageMemoryBudget)
        ));
        assert_eq!(supplied_budget.in_use(), 0);
        assert_eq!(supplied_budget.high_water(), 0);
        assert_eq!(raw_budget.in_use(), 0);
    }

    #[test]
    fn cancelled_budgeted_conversion_releases_raw_capture_memory() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x0401_0203_u32.to_ne_bytes());
        bytes.extend_from_slice(&0x280a_141e_u32.to_ne_bytes());
        bytes.extend_from_slice(&[99; 4]);
        let transaction = CaptureTransaction {
            backend: CaptureBackend::WlrScreencopy,
            topology_generation: 1,
            frames: vec![frame(ShmPixelFormat::Argb8888, bytes)],
        };
        let budget = ImageMemoryBudget::new(65_536);
        let charged = BudgetedCaptureTransaction::try_new(transaction, &budget).unwrap();
        assert!(budget.in_use() > 0);
        let cancel = AtomicBool::new(true);

        assert!(matches!(
            prepare_capture_budgeted_cancellable(charged, &budget, &cancel),
            Err(CapturePreparationError::Cancelled)
        ));
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn private_readback_is_reused_only_for_owned_tightly_packed_frames() {
        for format in [
            ShmPixelFormat::Xrgb8888,
            ShmPixelFormat::Xbgr8888,
            ShmPixelFormat::Argb8888,
            ShmPixelFormat::Abgr8888,
            ShmPixelFormat::Rgba8888,
            ShmPixelFormat::Rgbx8888,
            ShmPixelFormat::Bgra8888,
            ShmPixelFormat::Bgrx8888,
        ] {
            for stride in [8_u32, 12] {
                let mut input = frame(format, vec![]);
                input.layout.stride = stride;
                input.bytes = cookie_cutter_wayland::CaptureBytes::zeroed(stride as usize);
                input.bytes[..8].copy_from_slice(&[21, 3, 9, 128, 123, 4, 5, 255]);
                let original = input.bytes.to_vec();
                let borrowed = prepare_frame(&mut Cow::Borrowed(&input), None).unwrap();
                assert_eq!(&*input.bytes, original);
                let mut owned = Cow::Owned(input);
                let output = prepare_frame(&mut owned, None).unwrap();
                assert_eq!(owned.bytes.is_empty(), stride == 8);
                assert_eq!(output.image, borrowed.image);
                assert_eq!(output.image.known_opaque(), borrowed.image.known_opaque());
                assert!(output.image.shared_frame_fd().is_some());
                for (source, actual) in original[..8]
                    .chunks_exact(4)
                    .zip(output.image.as_rgba().chunks_exact(4))
                {
                    assert_eq!(actual, decode_pixel(format, source));
                }
            }
        }
    }

    #[test]
    fn conversion_proves_opacity_for_both_opaque_and_alpha_capable_formats() {
        for (format, opaque) in [
            (ShmPixelFormat::Xrgb8888, true),
            (ShmPixelFormat::Xbgr8888, true),
            (ShmPixelFormat::Rgbx8888, true),
            (ShmPixelFormat::Bgrx8888, true),
            (ShmPixelFormat::Argb8888, false),
            (ShmPixelFormat::Abgr8888, false),
            (ShmPixelFormat::Rgba8888, false),
            (ShmPixelFormat::Bgra8888, false),
        ] {
            for value in [0, 255] {
                let image =
                    prepare_frame(&mut Cow::Borrowed(&frame(format, vec![value; 12])), None)
                        .unwrap()
                        .image;
                assert_eq!(image.known_opaque(), opaque || value == 255, "{format:?}");
                assert_eq!(
                    image.pixel(0, 0).unwrap()[3],
                    if opaque { 255 } else { value }
                );
            }
        }
    }

    #[test]
    fn opacity_ignores_padding_but_checks_every_pixel_and_row() {
        let mut capture = frame(ShmPixelFormat::Abgr8888, vec![0; 24]);
        capture.layout.width = 2;
        capture.layout.height = 2;
        capture.layout.stride = 12;
        let mut bytes = vec![0; 24];
        for offset in [0, 4, 12, 16] {
            bytes[offset..offset + 4].copy_from_slice(&0xff03_0201_u32.to_ne_bytes());
        }
        capture.bytes = bytes.clone().into();
        assert!(
            convert_to_rgba(&mut Cow::Borrowed(&capture), "test", None)
                .unwrap()
                .known_opaque()
        );
        bytes[16..20].copy_from_slice(&0xfe03_0201_u32.to_ne_bytes());
        capture.bytes = bytes.into();
        let image = convert_to_rgba(&mut Cow::Borrowed(&capture), "test", None).unwrap();
        assert!(!image.known_opaque());
        assert_eq!(image.pixel(1, 1).unwrap(), [1, 2, 3, 254]);
    }

    #[test]
    fn opaque_and_alpha_format_channel_orders_are_explicit() {
        let cases: [(ShmPixelFormat, u32, [u8; 4]); 7] = [
            (ShmPixelFormat::Xrgb8888, 0x0901_0203, [1, 2, 3, 255]),
            (ShmPixelFormat::Abgr8888, 0x0403_0201, [1, 2, 3, 4]),
            (ShmPixelFormat::Xbgr8888, 0x0903_0201, [1, 2, 3, 255]),
            (ShmPixelFormat::Rgba8888, 0x0102_0304, [1, 2, 3, 4]),
            (ShmPixelFormat::Rgbx8888, 0x0102_0309, [1, 2, 3, 255]),
            (ShmPixelFormat::Bgra8888, 0x0302_0104, [1, 2, 3, 4]),
            (ShmPixelFormat::Bgrx8888, 0x0302_0109, [1, 2, 3, 255]),
        ];
        for (format, packed, expected) in cases {
            assert_eq!(
                decode_pixel(format, &packed.to_ne_bytes()),
                expected,
                "{format:?}"
            );
        }
    }

    #[test]
    fn fractional_and_rotated_scale_is_derived_from_capture_geometry() {
        let mut frame = frame(ShmPixelFormat::Argb8888, vec![0; 12]);
        frame.output.logical_size = Some((800, 1_000));
        frame.output.transform = cookie_cutter_wayland::OutputTransform::Rotate180;
        frame.buffer_transform = cookie_cutter_wayland::OutputTransform::Rotate90;
        frame.layout = CaptureFrameLayout {
            width: 1_250,
            height: 1_000,
            stride: 5_000,
            format: ShmPixelFormat::Argb8888,
        };
        frame.bytes = vec![0; 5_000_000].into();
        let prepared = prepare_frame(&mut Cow::Borrowed(&frame), None).unwrap();
        assert_eq!(prepared.snapshot.fractional_scale_120, 150);
        assert_eq!(prepared.snapshot.transform, OutputTransform::Rotate90);
    }

    #[test]
    fn incomplete_or_inconsistent_output_metadata_fails_closed() {
        let mut missing = frame(ShmPixelFormat::Argb8888, vec![0; 12]);
        missing.output.logical_position = None;
        assert!(matches!(
            prepare_frame(&mut Cow::Borrowed(&missing), None),
            Err(CapturePreparationError::MissingLogicalPosition { .. })
        ));

        let mut inconsistent = frame(ShmPixelFormat::Argb8888, vec![0; 12]);
        inconsistent.output.logical_size = Some((2, 2));
        assert!(matches!(
            prepare_frame(&mut Cow::Borrowed(&inconsistent), None),
            Err(CapturePreparationError::InconsistentScale { .. })
        ));
    }

    #[test]
    fn short_frames_are_rejected_before_row_access() {
        let short = frame(ShmPixelFormat::Argb8888, vec![0; 7]);
        assert!(matches!(
            prepare_frame(&mut Cow::Borrowed(&short), None),
            Err(CapturePreparationError::FrameLength { .. })
        ));
    }

    #[test]
    fn capture_options_project_configured_deadlines_and_resource_limits() {
        let mut config = Config::default();
        config.capture.include_cursor = true;
        config.capture.capture_timeout_ms = 2_345;
        config.limits.maximum_capture_megapixels = 77;
        config.limits.maximum_image_dimension = 12_345;
        config.limits.maximum_image_memory_mib = 700;

        let options = capture_options(&config);
        assert!(options.overlay_cursor);
        assert_eq!(options.timeout, Duration::from_millis(2_345));
        assert_eq!(options.max_total_pixels, 77_000_000);
        assert_eq!(options.max_dimension, 12_345);
        assert_eq!(options.max_frame_bytes, 700 * 1_024 * 1_024);
        assert_eq!(options.max_transaction_bytes, 700 * 1_024 * 1_024);
    }
}
