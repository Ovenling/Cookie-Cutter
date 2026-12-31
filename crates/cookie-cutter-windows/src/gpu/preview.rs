//! Persistent desktop and display textures. A successful dispatch transfers
//! only the changed geometry to the GPU. No readback is needed for display.
#[path = "commands.rs"]
mod commands;

use commands::{CAPACITY, Commands};
use cookie_cutter_core::{EditorDocument, GlobalLogical, Point};
use cookie_cutter_render::{
    CapturedOutput, Image, RenderError,
    preview::{PixelBounds, Preview},
};

pub(super) struct Desktop {
    device: wgpu::Device,
    queue: wgpu::Queue,
    origin: Point<GlobalLogical>,
    source: wgpu::TextureView,
    pub(super) display: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    compose: wgpu::ComputePipeline,
    blur: wgpu::ComputePipeline,
    parameters: wgpu::Buffer,
    bindings: Bindings,
}

struct Bindings {
    scratch_bytes: u64,
    compose: wgpu::BindGroup,
    blur: wgpu::BindGroup,
}

impl Desktop {
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        capture: &CapturedOutput,
    ) -> Self {
        use wgpu::TextureUsages as Uses;
        let image = &capture.image;
        let size = wgpu::Extent3d {
            width: image.width(),
            height: image.height(),
            depth_or_array_layers: 1,
        };
        let texture = |label, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
            })
        };
        let source = texture("Capture source", Uses::TEXTURE_BINDING | Uses::COPY_DST);
        let display = texture(
            "Editor preview",
            Uses::STORAGE_BINDING | Uses::TEXTURE_BINDING | Uses::COPY_DST | Uses::COPY_SRC,
        );
        let view = display.create_view(&Default::default());
        write(queue, &source, image, [0, 0]);
        let source = source.create_view(&Default::default());
        let shader = device.create_shader_module(wgpu::include_wgsl!("preview.wgsl"));
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let compose = pipeline("compose");
        let blur = pipeline("blur_rows");
        let parameters = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Preview commands"),
            size: (CAPACITY * 16) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bindings = Bindings::new(device, &source, &view, &parameters, &compose, &blur, 4);
        let origin = capture.snapshot.logical_rect.min;
        let mut desktop = Self {
            device: device.clone(),
            queue: queue.clone(),
            origin,
            source,
            display,
            view,
            compose,
            blur,
            parameters,
            bindings,
        };
        let full = PixelBounds {
            min_x: 0,
            min_y: 0,
            max_x: size.width,
            max_y: size.height,
        };
        desktop.dispatch(full, &Commands::empty(origin, full));
        desktop
    }

    pub(super) fn update(
        &mut self,
        preview: &mut Preview,
        doc: &EditorDocument,
        area: PixelBounds,
    ) -> Result<(), RenderError> {
        if let Some(commands) = Commands::for_patch(self.origin, preview, &doc.scene_objects, area)
        {
            // A transformed long stroke can cross the whole desktop. Split
            // costly dispatches and cull segments again for each half instead
            // of walking thousands of segments for every desktop pixel.
            let work = (commands.data.len() - 3) as u64
                * u64::from(area.width())
                * u64::from(area.height());
            if work > 64 * 1024 * 1024 {
                let (first, second) = if area.width() >= area.height() {
                    let mid = area.min_x.midpoint(area.max_x);
                    (
                        PixelBounds { max_x: mid, ..area },
                        PixelBounds { min_x: mid, ..area },
                    )
                } else {
                    let mid = area.min_y.midpoint(area.max_y);
                    (
                        PixelBounds { max_y: mid, ..area },
                        PixelBounds { min_y: mid, ..area },
                    )
                };
                self.update(preview, doc, first)?;
                return self.update(preview, doc, second);
            }
            if self.dispatch(area, &commands) {
                return Ok(());
            }
        }
        // Preserve privacy effects, font layout and unsupported combinations
        // exactly. The patch is already clipped in capture coordinates.
        let mut patch = preview.render(doc, area)?;
        cookie_cutter_render::preview::flatten(&mut patch, [24, 24, 28]);
        write(&self.queue, &self.display, &patch, [area.min_x, area.min_y]);
        Ok(())
    }

    fn dispatch(&mut self, area: PixelBounds, cmds: &Commands) -> bool {
        let w = area.width();
        let h = area.height();
        let rows = h + 2 * cmds.radius;
        if cmds.radius > 0 {
            // Round up to avoid reallocating as the selection grows. Large
            // effects can always fall back to the bounded reference path.
            let bytes = (4 * u64::from(w) * u64::from(rows)).next_power_of_two();
            if bytes > 64 * 1024 * 1024
                || bytes > u64::from(self.device.limits().max_storage_buffer_binding_size)
            {
                return false;
            }
            if bytes > self.bindings.scratch_bytes {
                self.bindings = Bindings::new(
                    &self.device,
                    &self.source,
                    &self.view,
                    &self.parameters,
                    &self.compose,
                    &self.blur,
                    bytes,
                );
            }
        }
        self.queue
            .write_buffer(&self.parameters, 0, bytemuck::cast_slice(&cmds.data));
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut dispatch =
            |pipeline: &wgpu::ComputePipeline, group: &wgpu::BindGroup, height: u32| {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, group, &[]);
                pass.dispatch_workgroups(w.div_ceil(8), height.div_ceil(8), 1);
            };
        if cmds.radius != 0 {
            dispatch(&self.blur, &self.bindings.blur, rows);
        }
        dispatch(&self.compose, &self.bindings.compose, h);
        self.queue.submit([encoder.finish()]);
        true
    }
}

impl Bindings {
    fn new(
        device: &wgpu::Device,
        source: &wgpu::TextureView,
        display: &wgpu::TextureView,
        parameters: &wgpu::Buffer,
        compose: &wgpu::ComputePipeline,
        blur: &wgpu::ComputePipeline,
        scratch_bytes: u64,
    ) -> Self {
        let scratch = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Preview blur rows"),
            size: scratch_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(source),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: parameters.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: scratch.as_entire_binding(),
            },
        ];
        let blur = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Preview blur"),
            layout: &blur.get_bind_group_layout(0),
            entries: &entries,
        });
        entries.push(wgpu::BindGroupEntry {
            binding: 1,
            resource: wgpu::BindingResource::TextureView(display),
        });
        let compose = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Preview composition"),
            layout: &compose.get_bind_group_layout(0),
            entries: &entries,
        });
        Self {
            scratch_bytes,
            compose,
            blur,
        }
    }
}

fn write(queue: &wgpu::Queue, texture: &wgpu::Texture, image: &Image, [x, y]: [u32; 2]) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            origin: wgpu::Origin3d { x, y, z: 0 },
            ..texture.as_image_copy()
        },
        image.as_rgba(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(image.width() * 4),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: image.width(),
            height: image.height(),
            depth_or_array_layers: 1,
        },
    );
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
