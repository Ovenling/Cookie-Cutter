//! D3D12 presentation for the two native windows. No other wgpu backend is built.
mod preview;

use cookie_cutter_core::EditorDocument;
use cookie_cutter_render::{
    CapturedOutput, RenderError,
    preview::{PixelBounds, Preview},
};
use egui::{ClippedPrimitive, Context, TexturesDelta};
use ovenling_windows::dx12_27::{self, Presenter, ScreenDescriptor, Target};
use std::{
    num::NonZeroU32,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use winit::window::Window;

pub struct Gpu {
    presenter: Presenter,
    capture: Option<(egui::TextureId, wgpu::Texture)>,
    pub copied: bool,
    retries: ovenling_windows::Retries<2>,
}

pub use ovenling_windows::Frame;

impl Gpu {
    pub fn desktop(&mut self, capture: &CapturedOutput) -> Option<CanvasTexture> {
        let created = catch_unwind(AssertUnwindSafe(|| {
            let desktop =
                preview::Desktop::new(&self.presenter.device, &self.presenter.queue, capture);
            let id = self.presenter.renderer.register_native_texture(
                &self.presenter.device,
                &desktop.view,
                wgpu::FilterMode::Nearest,
            );
            self.capture = Some((id, desktop.display.clone()));
            CanvasTexture {
                desktop,
                id,
                failed: self.presenter.failed.clone(),
            }
        }))
        .ok();
        if created.is_none() {
            self.presenter.failed.store(true, Ordering::Release);
        }
        created
    }

    pub fn open(ctx: &Context, window: &Arc<Window>, image_side: u32) -> Option<Self> {
        let policy = std::env::var("COOKIE_CUTTER_RENDERER").unwrap_or_default();
        if policy == "cpu" {
            return None;
        }
        let size = window.inner_size();
        let required = image_side.max(size.width).max(size.height);
        // A driver or surface failure must not take down a capture session.
        catch_unwind(AssertUnwindSafe(|| {
            let instance = dx12_27::instance();
            let surface = instance.create_surface(window.clone()).ok()?;
            let target = Target::Canvas {
                minimum_side: required,
                copy: image_side > 0,
            };
            let repaint = ctx.clone();
            let presenter = pollster::block_on(Presenter::open(
                &instance,
                surface,
                target,
                policy == "dx12",
                move |_| repaint.request_repaint(),
            ))?;
            if !policy.is_empty() || std::env::var_os("COOKIE_CUTTER_FRAME_PROFILE").is_some() {
                eprintln!("Cookie Cutter renderer: DX12 ({})", presenter.adapter_name);
            }
            Some(Self {
                presenter,
                capture: None,
                copied: false,
                retries: Default::default(),
            })
        }))
        .ok()
        .flatten()
    }

    pub fn paint(
        &mut self,
        w: NonZeroU32,
        h: NonZeroU32,
        scale: f32,
        shapes: &[ClippedPrimitive],
        delta: &TexturesDelta,
    ) -> Frame {
        let size = [w.get(), h.get()];
        if !self.presenter.supports(size) {
            return Frame::Fallback;
        }
        let result = catch_unwind(AssertUnwindSafe(|| self.draw(size, scale, shapes, delta)));
        self.retries.record(
            result.unwrap_or(Frame::Fallback),
            self.presenter.failed.load(Ordering::Acquire),
        )
    }

    fn draw(
        &mut self,
        size: [u32; 2],
        scale: f32,
        mut shapes: &[ClippedPrimitive],
        delta: &TexturesDelta,
    ) -> Frame {
        if self.presenter.needs_configure(size) {
            self.presenter.configure(size);
        }
        // Even a skipped frame must keep egui's texture deltas in order.
        self.presenter.upload(delta);
        let result = match self.presenter.surface.get_current_texture() {
            Ok(frame) => {
                let screen = ScreenDescriptor {
                    size_in_pixels: size,
                    pixels_per_point: scale,
                };
                let mut encoder = self
                    .presenter
                    .device
                    .create_command_encoder(&Default::default());
                self.copied = false;
                let mut load = wgpu::LoadOp::Clear(wgpu::Color {
                    r: 24. / 255.,
                    g: 24. / 255.,
                    b: 28. / 255.,
                    a: 1.,
                });
                // A native desktop already has exactly the back buffer's pixels.
                // Replace only that first quad with a GPU copy and paint the dim
                // mask, selection, toolbar and cursor on top. Fitted imports
                // retain egui's normal clipping and texture sampling.
                if let Some((id, texture)) = &self.capture
                    && self
                        .presenter
                        .config
                        .usage
                        .contains(wgpu::TextureUsages::COPY_DST)
                    && [texture.width(), texture.height()] == size
                    && let Some((first, rest)) = shapes.split_first()
                    && let egui::epaint::Primitive::Mesh(mesh) = &first.primitive
                    && mesh.texture_id == *id
                    && mesh.vertices.len() == 4
                    && first.clip_rect.contains_rect(mesh.calc_bounds())
                {
                    encoder.copy_texture_to_texture(
                        texture.as_image_copy(),
                        frame.texture.as_image_copy(),
                        texture.size(),
                    );
                    self.copied = true;
                    shapes = rest;
                    load = wgpu::LoadOp::Load;
                }
                self.presenter.present(frame, encoder, screen, shapes, load);
                Frame::Presented
            }
            Err(wgpu::SurfaceError::Timeout) => Frame::Retry,
            Err(wgpu::SurfaceError::Outdated) => {
                self.presenter.configured = false;
                Frame::Retry
            }
            Err(_) => Frame::Fallback,
        };
        self.presenter.free(delta);
        result
    }
}

pub struct CanvasTexture {
    desktop: preview::Desktop,
    pub id: egui::TextureId,
    failed: Arc<AtomicBool>,
}

impl CanvasTexture {
    /// Update the same texture the pending egui frame references. A driver
    /// failure switches the entire host to the retained software path.
    pub fn update(
        &mut self,
        preview: &mut Preview,
        doc: &EditorDocument,
        damage: Vec<PixelBounds>,
    ) -> Result<(), RenderError> {
        match catch_unwind(AssertUnwindSafe(|| {
            for area in damage {
                self.desktop.update(preview, doc, area)?;
            }
            Ok(())
        })) {
            Ok(result) => result,
            Err(_) => {
                self.failed.store(true, Ordering::Release);
                Ok(())
            }
        }
    }
}
