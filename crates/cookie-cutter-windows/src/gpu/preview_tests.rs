use super::*;
use cookie_cutter_core::{
    Affine, Config, Local, OutputSnapshot, Rect, SceneObject,
    config::ShapeKind,
    scene::{
        ArrowObject, BrushObject, PencilObject, Rgba, SceneObjectPayload as Payload, ShapeStyle,
        StrokeSample,
    },
};
use std::sync::Arc;

fn readback(gpu: &Desktop) -> Vec<u8> {
    let size = gpu.display.size();
    let stride = size.width * 4;
    assert_eq!(stride % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT, 0);
    let bytes = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(stride) * u64::from(size.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        gpu.display.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &bytes,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        size,
    );
    gpu.queue.submit([encoder.finish()]);
    bytes
        .slice(..)
        .map_async(wgpu::MapMode::Read, |result| result.unwrap());
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    bytes.slice(..).get_mapped_range().to_vec()
}

// Runnable on a physical adapter or DX12 WARP in a display-less Windows VM.
#[test]
#[ignore = "requires a wgpu adapter"]
fn preview_matches_reference() {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    println!("Preview test adapter {:?}", adapter.get_info());
    let snapshot = OutputSnapshot::new(
        "test",
        Rect::from_xywh(-95., -65., 192., 128.).unwrap(),
        192,
        128,
        Default::default(),
        120,
        Default::default(),
    )
    .unwrap();
    let pixels = (0..192 * 128)
        .flat_map(|i| {
            [
                i as u8,
                (i / 3) as u8,
                (i / 67) as u8,
                if i % 9 == 0 { 131 } else { 255 },
            ]
        })
        .collect();
    let capture = Arc::new(
        CapturedOutput::new(snapshot, Image::from_rgba(192, 128, pixels).unwrap()).unwrap(),
    );
    let mut gpu = Desktop::new(&device, &queue, &capture);
    let mut preview = Preview::new(capture, &Config::default().limits).unwrap();
    let mut doc = EditorDocument::new(1, 100, 100, 65536);
    let mut previous = Vec::new();
    let mut check = |doc: &EditorDocument, accelerated: bool| {
        let areas = preview.damage(&previous, doc).unwrap();
        for &area in &areas {
            assert_eq!(
                Commands::for_patch(gpu.origin, &preview, &doc.scene_objects, area).is_some(),
                accelerated
            );
            gpu.update(&mut preview, doc, area).unwrap();
        }
        previous.clone_from(&doc.scene_objects);
        let expected = preview.render(doc, preview.full()).unwrap();
        let bytes = readback(&gpu);
        for (i, (actual, src)) in bytes
            .chunks_exact(4)
            .zip(expected.as_rgba().chunks_exact(4))
            .enumerate()
        {
            let mut rgba = [src[0], src[1], src[2], src[3]];
            let a = u16::from(src[3]);
            for (c, bg) in rgba[..3].iter_mut().zip([24, 24, 28]) {
                *c = ((u16::from(*c) * a + bg * (255 - a) + 127) / 255) as u8;
            }
            rgba[3] = 255;
            assert!(
                actual.iter().zip(rgba).all(|(a, b)| a.abs_diff(b) <= 1),
                "objects {} pixel ({},{}) expected {:?} actual {:?}, dirty {:?}",
                doc.scene_objects.len(),
                i % 192,
                i / 192,
                rgba,
                actual,
                areas
            );
        }
    };
    let ink = Rgba {
        red: 0.9,
        green: 0.3,
        blue: 0.2,
        alpha: 0.8,
    };
    let style = ShapeStyle {
        shape: ShapeKind::Rectangle,
        sides: 5.,
        stroke_color: ink,
        stroke_width: 4.,
        fill_color: Rgba { alpha: 0.4, ..ink },
        corner_radius: 7.,
    };
    let sample = |x, y| StrokeSample {
        position: Point::new(x, y),
        pressure: 0.9,
        opacity: 0.76,
    };
    let samples = vec![sample(0., 0.), sample(68., 56.), sample(92., 16.)];
    let object = |x, y, payload| {
        SceneObject::new(
            Affine::new(1., 0., 0., 1., x, y),
            Rect::<Local>::from_xywh(0., 0., 101., 72.).unwrap(),
            payload,
        )
        .unwrap()
    };
    check(&doc, true);
    doc.scene_objects
        .push(object(-97., -68., Payload::Blur { radius: 6. }));
    check(&doc, true);
    for radius in [1., 2., 7., 12., 64., 6.] {
        doc.scene_objects[0].payload = Payload::Blur { radius };
        check(&doc, true);
    }
    doc.scene_objects[0].local_bounds = Rect::from_xywh(0., 0., 119., 99.).unwrap();
    check(&doc, true);
    doc.scene_objects
        .push(object(-79., -54., Payload::Rectangle(style.clone())));
    check(&doc, true);
    doc.scene_objects
        .push(object(-65., -40., Payload::Ellipse(style.clone())));
    check(&doc, true);
    doc.scene_objects.push(object(
        -20.,
        -45.,
        Payload::Rectangle(ShapeStyle {
            shape: ShapeKind::Hexagon,
            ..style
        }),
    ));
    check(&doc, true);
    doc.scene_objects.push(object(
        -48.,
        -37.,
        Payload::Arrow(ArrowObject {
            start: Point::new(2., 3.),
            end: Point::new(87., 52.),
            stroke_color: ink,
            stroke_width: 5.,
            end_stroke_width: 3.,
            start_head: Default::default(),
            end_head: Default::default(),
            head_size: 14.,
            end_head_size: None,
            end_color: None,
        }),
    ));
    check(&doc, true);
    doc.scene_objects.push(object(
        -57.,
        -34.,
        Payload::Pencil(PencilObject {
            samples: samples.clone(),
            width: 5.,
            color: ink,
            smoothing: 0.,
            cap: Default::default(),
        }),
    ));
    check(&doc, true);
    doc.scene_objects.push(object(
        -43.,
        -27.,
        Payload::Brush(BrushObject {
            samples: samples.clone(),
            size: 15.,
            color: ink,
            hardness: 0.5,
        }),
    ));
    check(&doc, true);
    doc.scene_objects.push(object(
        -61.,
        -37.,
        Payload::Eraser {
            samples,
            width: 11.,
            hardness: 0.75,
        },
    ));
    check(&doc, true);
    doc.scene_objects.push(object(
        -48.,
        -39.,
        Payload::StrongBlur {
            radius: 19.,
            seed: 1,
        },
    ));
    check(&doc, false);
    doc.scene_objects.pop();
    check(&doc, true);
    doc.scene_objects.clear();
    check(&doc, true);
}
