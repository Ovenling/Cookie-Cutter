//! Tile the shared scene graph into an export without editor chrome or dimming.
use crate::*;
use cookie_cutter_editor_protocol::ExportRequest;

use cookie_cutter_shared_memory::{FrameBuilder, SharedPixels};
use std::os::fd::AsFd;

pub enum ExportPixels {
    Shared(SharedPixels),
    Inline(Vec<u8>),
}

pub fn render(
    canvases: &mut [Canvas],
    gpu: &graphics::Graphics,
    request: &ExportRequest,
) -> Result<ExportPixels> {
    let length = u64::from(request.width)
        .checked_mul(u64::from(request.height))
        .and_then(|n| n.checked_mul(4))
        .ok_or("export dimensions overflow")?;
    if length == 0
        || !request.scale.is_finite()
        || request.scale <= 0.
        || !request.origin.x.is_finite()
        || !request.origin.y.is_finite()
        || length > 1024 * 1024 * 1024
    {
        return Err("invalid export dimensions or scale".into());
    }
    if request.output_names.iter().any(|name| {
        !canvases
            .iter()
            .any(|c| &c.name == name && c.source.is_some())
    }) {
        return Err("export source output is unavailable".into());
    }
    let first = canvases
        .first()
        .and_then(|c| c.window.as_ref())
        .ok_or("no export renderer")?;
    gpu.current(first)?;
    for canvas in canvases.iter_mut() {
        canvas.content.set_native_preview(false);
        if let Some(painter) = canvas.painter.as_mut() {
            canvas.content.clear_gpu_blur(painter);
        }
    }
    let budget = canvases
        .first()
        .ok_or("missing export output")?
        .content
        .budget
        .clone();
    let _memory = budget.try_reserve(
        length
            .checked_add(2048 * 2048 * 12)
            .ok_or("export scratch overflow")?,
    )?;
    let length = usize::try_from(length)?;
    // Keep the byte stream for older controllers or unavailable memfd storage.
    let mut shared = request
        .allow_shared
        .then(|| FrameBuilder::new(length).ok())
        .flatten();
    let mut inline = Vec::new();
    let pixels = if let Some(frame) = &mut shared {
        frame.as_mut_slice()
    } else {
        inline.resize(length, 0);
        &mut inline
    };
    let mut prepared = Vec::new();
    // Rasterization depends on the document and scale, never the tile origin.
    for canvas in canvases
        .iter_mut()
        .filter(|c| request.output_names.contains(&c.name))
    {
        let document = canvas
            .placement
            .document_rect
            .ok_or("missing export document")?;
        let source = canvas.source.as_ref().ok_or("missing export source")?;
        canvas.content.prepare(
            &canvas.context,
            &request.objects,
            source,
            document,
            request.scale,
        )?;
        prepared.push((canvas, document));
    }
    // Tiles keep the temporary framebuffer below driver limits. Output positions
    // remain relative to the one aligned export origin, including negative origins.
    const TILE: u32 = 2048;
    for top in (0..request.height).step_by(TILE as usize) {
        for left in (0..request.width).step_by(TILE as usize) {
            let size = [
                TILE.min(request.width - left),
                TILE.min(request.height - top),
            ];
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(size[0] as f32, size[1] as f32));
            let mut visible = prepared
                .iter_mut()
                .filter_map(|(canvas, document)| {
                    tile_target(request, *document, [left, top], screen)
                        .map(|target| (&mut **canvas, *document, target))
                })
                .peekable();
            // A gap between monitors is already transparent in the output.
            if visible.peek().is_none() {
                continue;
            }
            let tile = gpu.offscreen(size, || {
                for (canvas, document, target) in visible {
                    let shapes = canvas.content.shapes(
                        canvas.texture.unwrap(),
                        &request.objects,
                        document,
                        target,
                        screen,
                        None,
                    );
                    let primitives = canvas.context.tessellate(shapes, 1.0);
                    let delta = canvas.context.tex_manager().write().take_delta();
                    canvas.painter.as_mut().unwrap().paint_and_update_textures(
                        size,
                        1.,
                        &primitives,
                        &delta,
                    );
                }
                Ok(())
            })?;
            tile.copy_to(pixels, [request.width, request.height], [left, top])?;
        }
    }
    for canvas in canvases {
        canvas.dirty = true;
    }
    match shared {
        Some(frame) => Ok(ExportPixels::Shared(frame.finish()?)),
        None => Ok(ExportPixels::Inline(inline)),
    }
}

pub fn write(request: &ExportRequest, pixels: &ExportPixels) -> Result<()> {
    let mut output = std::io::stdout().lock();
    let mut header = serde_json::to_vec(&EditorCommand::ExportReady {
        shared: matches!(pixels, ExportPixels::Shared(_)),
        request_id: request.request_id,
        width: request.width,
        height: request.height,
    })?;
    header.push(b'\n');
    match pixels {
        ExportPixels::Shared(frame) => {
            output.flush()?;
            cookie_cutter_editor_protocol::frame_transport::send_frame(
                &mut output,
                &header,
                frame.as_fd(),
            )?;
        }
        ExportPixels::Inline(bytes) => {
            output.write_all(&header)?;
            output.write_all(bytes)?;
        }
    }
    output.flush()?;
    Ok(())
}

fn tile_target(
    request: &ExportRequest,
    document: cookie_cutter_core::Rect<cookie_cutter_core::GlobalLogical>,
    [left, top]: [u32; 2],
    screen: Rect,
) -> Option<Rect> {
    let target = Rect::from_min_size(
        Pos2::new(
            ((document.min.x - request.origin.x) * request.scale - f64::from(left)) as f32,
            ((document.min.y - request.origin.y) * request.scale - f64::from(top)) as f32,
        ),
        Vec2::new(
            (document.width() * request.scale) as f32,
            (document.height() * request.scale) as f32,
        ),
    );

    // Keep the full target for UV mapping even when only a sliver is visible.
    target.intersect(screen).is_positive().then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::{Point, Rect as LogicalRect};

    #[test]
    fn tile_culling_preserves_fractional_edges_and_full_texture_coordinates() {
        let request = ExportRequest {
            allow_shared: true,
            request_id: 1,
            width: 4096,
            height: 512,
            origin: Point::new(-2048., -100.),
            scale: 1.25,
            output_names: vec![],
            objects: vec![],
        };
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(2048., 512.));
        let target = |width| {
            tile_target(
                &request,
                LogicalRect::from_xywh(-2048., -100., width, 400.).unwrap(),
                [2048, 0],
                screen,
            )
        };
        assert!(target(1200.).is_none());
        assert!(target(1638.4).is_none());
        let edge = target(1638.8).unwrap();
        assert_eq!(edge.min, Pos2::new(-2048., 0.));
        assert_eq!(edge.max, Pos2::new(0.5, 500.));
    }
}
