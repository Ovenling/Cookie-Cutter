#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

#[cfg(test)]
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use cookie_cutter_core::{EditorDocument, ExportPlan, OutputSnapshot};
use thiserror::Error;

use crate::{Image, ImageError};

#[derive(Debug, Clone)]
pub struct CapturedOutput {
    pub snapshot: OutputSnapshot,
    pub image: Image,
}

impl CapturedOutput {
    /// Validates capture metadata and dimensions before retaining the image.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid output metadata or mismatched image size.
    pub fn new(snapshot: OutputSnapshot, image: Image) -> Result<Self, RenderError> {
        snapshot.validate().map_err(RenderError::Core)?;
        let expected_width = snapshot.physical_size.width as u32;
        let expected_height = snapshot.physical_size.height as u32;
        if image.width() != expected_width || image.height() != expected_height {
            return Err(RenderError::CaptureDimensions {
                output: snapshot.stable_id,
                expected_width,
                expected_height,
                actual_width: image.width(),
                actual_height: image.height(),
            });
        }
        Ok(Self { snapshot, image })
    }
}

#[derive(Debug, Default)]
pub struct ReferenceRenderer;

pub(crate) static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
pub(crate) struct RenderCancellation<'a> {
    flag: &'a AtomicBool,
    #[cfg(test)]
    remaining_checks: Cell<Option<usize>>,
}

impl<'a> RenderCancellation<'a> {
    pub(crate) const fn new(flag: &'a AtomicBool) -> Self {
        Self {
            flag,
            #[cfg(test)]
            remaining_checks: Cell::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) const fn cancelling_after(flag: &'a AtomicBool, checks: usize) -> Self {
        Self {
            flag,
            remaining_checks: Cell::new(Some(checks)),
        }
    }

    pub(crate) fn checkpoint(&self) -> Result<(), RenderError> {
        #[cfg(test)]
        if let Some(remaining) = self.remaining_checks.get() {
            if remaining == 0 {
                self.flag.store(true, Ordering::Release);
                self.remaining_checks.set(None);
            } else {
                self.remaining_checks.set(Some(remaining - 1));
            }
        }
        if self.flag.load(Ordering::Acquire) {
            Err(RenderError::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub(crate) fn text_budget(plan: &ExportPlan, remaining_bytes: u64) -> Result<u64, RenderError> {
    let extra = remaining_bytes
        .checked_sub(plan.estimated_peak_image_memory_bytes)
        .ok_or(cookie_cutter_core::CoreError::ResourceLimit {
            resource: "image_memory_bytes",
            required: plan.estimated_peak_image_memory_bytes,
            limit: remaining_bytes,
        })?;
    // Match the planner's three allowances for a dense text raster,
    // uncached Swash glyph working set and allocator overhead. Cap the
    // additional scratch even when the configured ceiling is very high.
    let per_raster = plan
        .maximum_text_raster_bytes()
        .saturating_add((extra / 3).min(32 * 1024 * 1024));
    Ok(per_raster)
}

impl ReferenceRenderer {
    /// Flattens the authoritative deterministic export graph.
    ///
    /// # Errors
    ///
    /// Returns an error when capture/scene metadata is invalid, dimensions do
    /// not agree, an allocation fails, or an effect footprint is unsupported.
    pub fn render(
        &self,
        plan: &ExportPlan,
        captures: &[CapturedOutput],
        document: &EditorDocument,
    ) -> Result<Image, RenderError> {
        self.render_cancellable(plan, captures, document, &NEVER_CANCELLED)
    }

    /// Use the unreserved portion of the Windows image budget for text.
    /// The default export-sized scratch space can be too small for even one
    /// shaped glyph in an otherwise small crop.
    ///
    /// # Errors
    /// Rejects a plan larger than the remaining budget, or propagates the
    /// same errors as [`Self::render`].
    #[cfg(any(windows, test))]
    pub fn render_with_budget(
        &self,
        plan: &ExportPlan,
        captures: &[CapturedOutput],
        document: &EditorDocument,
        remaining_bytes: u64,
    ) -> Result<Image, RenderError> {
        let per_raster = text_budget(plan, remaining_bytes)?;
        let cancel = RenderCancellation::new(&NEVER_CANCELLED);
        if let [capture] = captures
            && crate::pipeline::can_render_direct(plan, capture, document)
        {
            return crate::pipeline::render_direct(plan, capture, document, per_raster, &cancel);
        }
        crate::pipeline::render(plan, captures, document, per_raster, &cancel)
    }

    /// Flattens the authoritative export graph while cooperatively observing
    /// `cancel` between bounded rendering work units.
    ///
    /// # Errors
    ///
    /// Returns [`RenderError::Cancelled`] when cancellation is observed, or
    /// the same validation/allocation errors as [`Self::render`].
    pub fn render_cancellable(
        &self,
        plan: &ExportPlan,
        captures: &[CapturedOutput],
        document: &EditorDocument,
        cancel: &AtomicBool,
    ) -> Result<Image, RenderError> {
        crate::pipeline::render(
            plan,
            captures,
            document,
            plan.maximum_text_raster_bytes(),
            &RenderCancellation::new(cancel),
        )
    }

    #[cfg(test)]
    pub(crate) fn render_cancelling_after_checks(
        plan: &ExportPlan,
        captures: &[CapturedOutput],
        document: &EditorDocument,
        cancel: &AtomicBool,
        checks: usize,
    ) -> Result<Image, RenderError> {
        crate::pipeline::render(
            plan,
            captures,
            document,
            plan.maximum_text_raster_bytes(),
            &RenderCancellation::cancelling_after(cancel, checks),
        )
    }
}

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("rendering was cancelled before completion")]
    Cancelled,
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Core(#[from] cookie_cutter_core::CoreError),
    #[error(
        "capture {output} dimensions are {actual_width}x{actual_height}; expected {expected_width}x{expected_height}"
    )]
    CaptureDimensions {
        output: String,
        expected_width: u32,
        expected_height: u32,
        actual_width: u32,
        actual_height: u32,
    },
    #[error(
        "export plan is {plan_width}x{plan_height}, but its mask is {mask_width}x{mask_height}"
    )]
    PlanMaskDimensions {
        plan_width: u32,
        plan_height: u32,
        mask_width: u32,
        mask_height: u32,
    },
    #[error("invalid export plan: {0}")]
    InvalidPlan(&'static str),
    #[error("effect filter footprint exceeds the supported integer range")]
    EffectFootprint,
}
