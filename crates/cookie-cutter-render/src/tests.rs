#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use std::sync::atomic::AtomicBool;

use cookie_cutter_core::{
    Affine, ColorDescription, Config, ExportPlan, ExportPlanner, GlobalLogical, Local,
    OutputSnapshot, OutputTransform, Point, Rect,
    scene::{
        ArrowObject, BrushObject, CapStyle, EditorDocument, PencilObject, Rgba, SceneObject,
        SceneObjectPayload, ShapeStyle, StrokeSample, TextObject,
    },
};

use crate::{CapturedOutput, Image, ReferenceRenderer, RenderError, encode_png};

fn rgba(red: u8, green: u8, blue: u8) -> [u8; 4] {
    [red, green, blue, 255]
}

fn color(red: f32, green: f32, blue: f32) -> Rgba {
    Rgba {
        red,
        green,
        blue,
        alpha: 1.0,
    }
}

fn transform(x: f64, y: f64) -> Affine<Local, GlobalLogical> {
    Affine::new(1.0, 0.0, 0.0, 1.0, x, y)
}

fn document_with_regions(regions: &[(f64, f64, f64, f64)]) -> EditorDocument {
    let mut document = EditorDocument::new(1, 100, 100, 64 * 1024);
    for &(x, y, width, height) in regions {
        document
            .add_region(Rect::from_xywh(x, y, width, height).unwrap())
            .unwrap();
    }
    document
}

fn output(
    logical_width: u32,
    logical_height: u32,
    physical_width: u32,
    physical_height: u32,
    transform: OutputTransform,
    scale_120: u32,
) -> OutputSnapshot {
    OutputSnapshot::new(
        "fixture",
        Rect::from_xywh(
            0.0,
            0.0,
            f64::from(logical_width),
            f64::from(logical_height),
        )
        .unwrap(),
        physical_width,
        physical_height,
        transform,
        scale_120,
        ColorDescription::Srgb,
    )
    .unwrap()
}

fn plan(document: &EditorDocument, output: &OutputSnapshot) -> ExportPlan {
    let config = Config::default();
    ExportPlanner::new(&config.limits)
        .plan(&document.capture_regions, std::slice::from_ref(output))
        .unwrap()
}

fn capture(output: &OutputSnapshot, pixels: Vec<[u8; 4]>) -> CapturedOutput {
    let bytes = pixels.into_iter().flatten().collect();
    CapturedOutput::new(
        output.clone(),
        Image::from_rgba(
            output.physical_size.width as u32,
            output.physical_size.height as u32,
            bytes,
        )
        .unwrap(),
    )
    .unwrap()
}

fn solid_capture(output: &OutputSnapshot, pixel: [u8; 4]) -> CapturedOutput {
    let count = (output.physical_size.width * output.physical_size.height) as usize;
    capture(output, vec![pixel; count])
}

fn add_object(
    document: &mut EditorDocument,
    object_transform: Affine<Local, GlobalLogical>,
    local_bounds: Rect<Local>,
    payload: SceneObjectPayload,
) {
    document
        .add_object(SceneObject::new(object_transform, local_bounds, payload).unwrap())
        .unwrap();
}

fn filled_rectangle(fill: Rgba) -> SceneObjectPayload {
    SceneObjectPayload::Rectangle(ShapeStyle {
        shape: cookie_cutter_core::config::ShapeKind::Rectangle,
        sides: 5.,
        stroke_color: fill,
        stroke_width: 0.1,
        fill_color: fill,
        corner_radius: 0.0,
    })
}

#[test]
fn step_pointer_exports_beyond_its_circle_and_obeys_the_region_mask() {
    use cookie_cutter_core::scene::StepObject;
    let output = output(128, 96, 128, 96, OutputTransform::Normal, 120);
    let capture = solid_capture(&output, rgba(0, 0, 0));
    let mut document = document_with_regions(&[(0.0, 0.0, 128.0, 96.0)]);
    let mut step = StepObject {
        profile: 0,
        label: 1,
        fill_color: color(1.0, 0.0, 0.0),
        text_color: Rgba::WHITE,
        start: None,
    };
    let id = document
        .add_object(
            SceneObject::new(
                transform(10.0, 10.0),
                Rect::from_xywh(0.0, 0.0, 20.0, 20.0).unwrap(),
                SceneObjectPayload::Step(step.clone()),
            )
            .unwrap(),
        )
        .unwrap();
    let initial = ReferenceRenderer
        .render(
            &plan(&document, &output),
            std::slice::from_ref(&capture),
            &document,
        )
        .unwrap();
    assert_eq!(initial.pixel(60, 45), Some(rgba(0, 0, 0)));
    step.start = Some(Point::new(90.0, 60.0));
    document
        .replace_object_payload(id, SceneObjectPayload::Step(step))
        .unwrap();
    let pointed = ReferenceRenderer
        .render(
            &plan(&document, &output),
            std::slice::from_ref(&capture),
            &document,
        )
        .unwrap();
    assert_eq!(pointed.pixel(60, 45), Some(rgba(255, 0, 0)));
    assert_eq!(pointed.pixel(90, 64), Some(rgba(255, 0, 0)));
    assert_eq!(
        pointed.pixel(102, 70),
        Some(rgba(0, 0, 0)),
        "editor handle must not be exported"
    );

    let mut masked = document_with_regions(&[(0.0, 0.0, 50.0, 96.0), (80.0, 0.0, 48.0, 96.0)]);
    masked
        .add_object(document.object(id).unwrap().clone())
        .unwrap();
    let rendered = ReferenceRenderer
        .render(&plan(&masked, &output), &[capture], &masked)
        .unwrap();
    assert_eq!(rendered.pixel(60, 45), Some([0; 4]));
    assert_eq!(rendered.pixel(90, 64), Some(rgba(255, 0, 0)));
}

#[test]
fn pre_cancelled_render_returns_the_typed_error() {
    let output = output(2, 2, 2, 2, OutputTransform::Normal, 120);
    let document = document_with_regions(&[(0.0, 0.0, 2.0, 2.0)]);
    let plan = plan(&document, &output);
    let capture = solid_capture(&output, rgba(1, 2, 3));
    let cancel = AtomicBool::new(true);

    assert!(matches!(
        ReferenceRenderer.render_cancellable(&plan, &[capture], &document, &cancel),
        Err(RenderError::Cancelled)
    ));
}

#[test]
fn cancellation_after_started_work_is_deterministic_without_timing() {
    let output = output(16, 16, 16, 16, OutputTransform::Normal, 120);
    let document = document_with_regions(&[(0.0, 0.0, 16.0, 16.0)]);
    let plan = plan(&document, &output);
    let capture = solid_capture(&output, rgba(1, 2, 3));
    let cancel = AtomicBool::new(false);

    assert!(matches!(
        ReferenceRenderer::render_cancelling_after_checks(&plan, &[capture], &document, &cancel, 8,),
        Err(RenderError::Cancelled)
    ));
    assert!(cancel.into_inner());
}

#[test]
fn uncancelled_entry_point_preserves_reference_bytes() {
    let output = output(3, 2, 3, 2, OutputTransform::Normal, 120);
    let document = document_with_regions(&[(0.0, 0.0, 3.0, 2.0)]);
    let plan = plan(&document, &output);
    let capture = solid_capture(&output, rgba(7, 8, 9));
    let expected = ReferenceRenderer
        .render(&plan, std::slice::from_ref(&capture), &document)
        .unwrap();
    let cancel = AtomicBool::new(false);
    let actual = ReferenceRenderer
        .render_cancellable(&plan, &[capture], &document, &cancel)
        .unwrap();

    assert_eq!(actual, expected);
}

#[test]
fn union_gaps_are_transparent_with_zero_rgb() {
    let output = output(5, 1, 5, 1, OutputTransform::Normal, 120);
    let document = document_with_regions(&[(0.0, 0.0, 1.0, 1.0), (3.0, 0.0, 2.0, 1.0)]);
    let plan = plan(&document, &output);
    let capture = capture(
        &output,
        vec![
            rgba(1, 2, 3),
            rgba(20, 21, 22),
            rgba(30, 31, 32),
            rgba(4, 5, 6),
            rgba(7, 8, 9),
        ],
    );

    let rendered = ReferenceRenderer
        .render(&plan, &[capture], &document)
        .unwrap();
    assert_eq!(rendered.pixel(0, 0), Some(rgba(1, 2, 3)));
    assert_eq!(rendered.pixel(1, 0), Some([0; 4]));
    assert_eq!(rendered.pixel(2, 0), Some([0; 4]));
    assert_eq!(rendered.pixel(3, 0), Some(rgba(4, 5, 6)));
    assert_eq!(rendered.pixel(4, 0), Some(rgba(7, 8, 9)));
}

#[test]
fn rotated_capture_uses_the_snapshot_transform() {
    let output = output(3, 2, 2, 3, OutputTransform::Rotate90, 120);
    let document = document_with_regions(&[(0.0, 0.0, 3.0, 2.0)]);
    let plan = plan(&document, &output);
    let capture = capture(
        &output,
        vec![
            rgba(1, 0, 0),
            rgba(2, 0, 0),
            rgba(3, 0, 0),
            rgba(4, 0, 0),
            rgba(5, 0, 0),
            rgba(6, 0, 0),
        ],
    );

    let rendered = ReferenceRenderer
        .render(&plan, &[capture], &document)
        .unwrap();
    let mut reds = Vec::new();
    for y in 0..2 {
        for x in 0..3 {
            reds.push(rendered.pixel(x, y).unwrap()[0]);
        }
    }
    assert_eq!(reds, vec![5, 3, 1, 6, 4, 2]);
}

#[test]
fn ordinary_filters_cannot_read_excluded_gap_pixels() {
    let output = output(3, 1, 3, 1, OutputTransform::Normal, 120);
    for payload in [
        SceneObjectPayload::Blur { radius: 1.0 },
        SceneObjectPayload::Pixelate {
            block_size: 3.0,
            phase_x: 0.0,
            phase_y: 0.0,
        },
    ] {
        let mut document = document_with_regions(&[(0.0, 0.0, 1.0, 1.0), (2.0, 0.0, 1.0, 1.0)]);
        add_object(
            &mut document,
            transform(0.0, 0.0),
            Rect::from_xywh(0.0, 0.0, 3.0, 1.0).unwrap(),
            payload,
        );
        let plan = plan(&document, &output);
        let first = capture(
            &output,
            vec![rgba(255, 0, 0), rgba(0, 255, 0), rgba(0, 0, 255)],
        );
        let second = capture(
            &output,
            vec![rgba(255, 0, 0), rgba(255, 0, 255), rgba(0, 0, 255)],
        );
        let a = ReferenceRenderer
            .render(&plan, &[first], &document)
            .unwrap();
        let b = ReferenceRenderer
            .render(&plan, &[second], &document)
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.pixel(1, 0), Some([0; 4]));
    }
}

#[test]
fn annotation_transform_layer_order_and_eraser_are_retained() {
    let output = output(6, 3, 6, 3, OutputTransform::Normal, 120);
    let mut document = document_with_regions(&[(0.0, 0.0, 6.0, 3.0)]);
    add_object(
        &mut document,
        transform(0.0, 0.0),
        Rect::from_xywh(0.0, 0.0, 6.0, 3.0).unwrap(),
        filled_rectangle(color(1.0, 0.0, 0.0)),
    );
    add_object(
        &mut document,
        transform(0.0, 0.0),
        Rect::from_xywh(2.0, 0.0, 1.0, 3.0).unwrap(),
        SceneObjectPayload::Eraser {
            samples: vec![
                StrokeSample {
                    position: Point::new(2.5, 0.5),
                    pressure: 1.0,
                    opacity: 1.0,
                },
                StrokeSample {
                    position: Point::new(2.5, 2.5),
                    pressure: 1.0,
                    opacity: 1.0,
                },
            ],
            width: 1.5,
            hardness: 1.0,
        },
    );
    // This transformed annotation is above the eraser and must survive it.
    add_object(
        &mut document,
        transform(2.0, 1.0),
        Rect::from_xywh(0.0, 0.0, 1.0, 1.0).unwrap(),
        filled_rectangle(color(0.0, 0.0, 1.0)),
    );
    let plan = plan(&document, &output);
    let rendered = ReferenceRenderer
        .render(&plan, &[solid_capture(&output, rgba(9, 10, 11))], &document)
        .unwrap();

    assert_eq!(rendered.pixel(1, 1), Some(rgba(255, 0, 0)));
    assert_eq!(rendered.pixel(2, 0), Some(rgba(9, 10, 11)));
    assert_eq!(rendered.pixel(2, 1), Some(rgba(0, 0, 255)));
}

#[test]
fn smart_censor_prefers_the_surrounding_background_over_foreground_text() {
    let output = output(8, 4, 8, 4, OutputTransform::Normal, 120);
    let mut document = document_with_regions(&[(0.0, 0.0, 8.0, 4.0)]);
    add_object(
        &mut document,
        transform(2.0, 1.0),
        Rect::from_xywh(0.0, 0.0, 4.0, 2.0).unwrap(),
        SceneObjectPayload::SmartCensor,
    );
    let plan = plan(&document, &output);
    let background = rgba(34, 66, 98);
    let foreground = rgba(245, 112, 24);
    let mut pixels = vec![background; 32];
    for y in 1..3 {
        for x in 2..6 {
            pixels[y * 8 + x] = foreground;
        }
    }
    let capture = capture(&output, pixels);

    let rendered = ReferenceRenderer
        .render(&plan, &[capture], &document)
        .unwrap();
    for y in 1..3 {
        for x in 2..6 {
            assert_eq!(
                rendered.pixel(x, y),
                Some(background),
                "foreground pixels must not overpower the surrounding monotone background"
            );
        }
    }
    assert_eq!(rendered.pixel(0, 0), Some(background));
    assert_eq!(rendered.pixel(7, 3), Some(background));
}

#[test]
fn smart_censor_ignores_a_nearby_control_beyond_the_immediate_edge() {
    let output = output(80, 50, 80, 50, OutputTransform::Normal, 120);
    let mut document = document_with_regions(&[(0.0, 0.0, 80.0, 50.0)]);
    add_object(
        &mut document,
        transform(20.0, 15.0),
        Rect::from_xywh(0.0, 0.0, 40.0, 20.0).unwrap(),
        SceneObjectPayload::SmartCensor,
    );
    let plan = plan(&document, &output);
    let local_background = rgba(82, 81, 88);
    let neighboring_control = rgba(40, 39, 44);
    let foreground = rgba(245, 112, 24);
    let mut pixels = vec![local_background; 80 * 50];

    // Model a darker neighboring control in the outer part of the old broad
    // sampling halo while preserving two pixels of the true local background
    // immediately around the selected username.
    for y in 10..40 {
        for x in 15..65 {
            if !(13..37).contains(&y) || !(18..62).contains(&x) {
                pixels[y * 80 + x] = neighboring_control;
            }
        }
    }
    for y in 15..35 {
        for x in 20..60 {
            pixels[y * 80 + x] = foreground;
        }
    }

    let rendered = ReferenceRenderer
        .render(&plan, &[capture(&output, pixels)], &document)
        .unwrap();
    assert_eq!(rendered.pixel(40, 25), Some(local_background));
}

#[test]
fn every_annotation_kind_has_deterministic_output() {
    let output = output(30, 12, 30, 12, OutputTransform::Normal, 120);
    let mut document = document_with_regions(&[(0.0, 0.0, 30.0, 12.0)]);
    let samples = vec![
        StrokeSample {
            position: Point::new(1.0, 1.0),
            pressure: 1.0,
            opacity: 1.0,
        },
        StrokeSample {
            position: Point::new(5.0, 4.0),
            pressure: 0.8,
            opacity: 0.7,
        },
    ];
    add_object(
        &mut document,
        transform(0.0, 0.0),
        Rect::from_xywh(0.0, 0.0, 6.0, 5.0).unwrap(),
        SceneObjectPayload::Pencil(PencilObject {
            samples: samples.clone(),
            width: 1.5,
            color: color(1.0, 0.0, 0.0),
            smoothing: 0.0,
            cap: CapStyle::Round,
        }),
    );
    add_object(
        &mut document,
        transform(6.0, 0.0),
        Rect::from_xywh(0.0, 0.0, 6.0, 5.0).unwrap(),
        SceneObjectPayload::Brush(BrushObject {
            samples,
            size: 3.0,
            hardness: 0.5,
            color: color(0.0, 1.0, 0.0),
        }),
    );
    add_object(
        &mut document,
        transform(13.0, 0.0),
        Rect::from_xywh(0.0, 0.0, 5.0, 5.0).unwrap(),
        SceneObjectPayload::Ellipse(ShapeStyle {
            shape: cookie_cutter_core::config::ShapeKind::Rectangle,
            sides: 5.,
            stroke_color: color(1.0, 1.0, 0.0),
            stroke_width: 1.0,
            fill_color: color(0.0, 0.0, 1.0),
            corner_radius: 0.0,
        }),
    );
    add_object(
        &mut document,
        transform(19.0, 0.0),
        Rect::from_xywh(0.0, 0.0, 9.0, 5.0).unwrap(),
        SceneObjectPayload::Arrow(ArrowObject {
            end_color: None,
            end_head_size: None,
            end_stroke_width: 1.0,
            start_head: cookie_cutter_core::config::ArrowHead::None,
            end_head: cookie_cutter_core::config::ArrowHead::Filled,
            start: Point::new(0.5, 2.5),
            end: Point::new(8.0, 2.5),
            stroke_color: color(1.0, 0.0, 1.0),
            stroke_width: 1.0,
            head_size: 3.0,
        }),
    );
    document
        .allocate_step(
            transform(1.0, 6.0),
            Rect::from_xywh(0.0, 0.0, 5.0, 5.0).unwrap(),
            color(1.0, 0.2, 0.2),
            color(1.0, 1.0, 1.0),
        )
        .unwrap();
    add_object(
        &mut document,
        transform(8.0, 6.0),
        Rect::from_xywh(0.0, 0.0, 20.0, 5.0).unwrap(),
        SceneObjectPayload::Text(TextObject {
            vertical_alignment: cookie_cutter_core::config::VerticalAlignment::Top,
            box_height: None,
            text: "Text Ω".to_owned(),
            font_family: "fallback".to_owned(),
            resolved_faces: Vec::new(),
            font_size: 5.0,
            wrap_width: Some(20.0),
            alignment: cookie_cutter_core::TextAlignment::Left,
            weight: cookie_cutter_core::TextWeight::Normal,
            color: color(1.0, 1.0, 1.0),
        }),
    );
    add_object(
        &mut document,
        transform(27.0, 9.0),
        Rect::from_xywh(0.0, 0.0, 3.0, 3.0).unwrap(),
        SceneObjectPayload::SmartCensor,
    );
    let plan = plan(&document, &output);
    let capture = solid_capture(&output, rgba(0, 0, 0));
    let first = ReferenceRenderer
        .render(&plan, std::slice::from_ref(&capture), &document)
        .unwrap();
    let second = ReferenceRenderer
        .render(&plan, &[capture], &document)
        .unwrap();
    assert_eq!(first, second);
    assert!(
        first
            .as_rgba()
            .chunks_exact(4)
            .filter(|pixel| pixel[..3] != [0, 0, 0])
            .count()
            > 40
    );
}

#[test]
fn strong_effects_are_source_derived_and_deterministic_through_png() {
    let strong_payloads = [
        SceneObjectPayload::StrongBlur {
            radius: 2.0,
            seed: 0x1234_5678,
        },
        SceneObjectPayload::StrongPixelate {
            block_size: 2.0,
            seed: 0x8765_4321,
        },
    ];
    let topologies = [
        (12, 9, OutputTransform::Normal),
        (9, 12, OutputTransform::Rotate90),
    ];

    for payload in strong_payloads {
        for (physical_width, physical_height, output_transform) in topologies {
            let output = output(8, 6, physical_width, physical_height, output_transform, 180);
            let mut document = document_with_regions(&[(0.0, 0.0, 8.0, 6.0)]);
            let protected = Rect::<GlobalLogical>::from_xywh(2.0, 1.0, 4.0, 3.0).unwrap();
            add_object(
                &mut document,
                transform(2.0, 1.0),
                Rect::from_xywh(0.0, 0.0, 4.0, 3.0).unwrap(),
                payload.clone(),
            );
            // Exercise later ordinary filtering over the strong effect.
            add_object(
                &mut document,
                transform(0.0, 0.0),
                Rect::from_xywh(0.0, 0.0, 8.0, 6.0).unwrap(),
                SceneObjectPayload::Blur { radius: 1.0 },
            );
            add_object(
                &mut document,
                transform(2.0, 1.0),
                Rect::from_xywh(0.0, 0.0, 4.0, 3.0).unwrap(),
                filled_rectangle(color(1.0, 0.0, 0.0)),
            );
            add_object(
                &mut document,
                transform(2.0, 1.0),
                Rect::from_xywh(0.0, 0.0, 4.0, 3.0).unwrap(),
                SceneObjectPayload::Eraser {
                    samples: vec![
                        StrokeSample {
                            position: Point::new(0.0, 1.5),
                            pressure: 1.0,
                            opacity: 1.0,
                        },
                        StrokeSample {
                            position: Point::new(4.0, 1.5),
                            pressure: 1.0,
                            opacity: 1.0,
                        },
                    ],
                    width: 1.0,
                    hardness: 1.0,
                },
            );
            let plan = plan(&document, &output);
            let mut a = Vec::new();
            let mut b = Vec::new();
            for y in 0..physical_height {
                for x in 0..physical_width {
                    let base = rgba(
                        (x * 17 + y * 3) as u8,
                        (x * 5 + y * 19) as u8,
                        (x * 11 + y * 7) as u8,
                    );
                    a.push(base);
                    let global = output
                        .capture_to_global
                        .transform_point(Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5));
                    b.push(if protected.contains(global) {
                        rgba(255 - base[0], 255 - base[1], 255 - base[2])
                    } else {
                        base
                    });
                }
            }
            let first = ReferenceRenderer
                .render(&plan, &[capture(&output, a.clone())], &document)
                .unwrap();
            let first_again = ReferenceRenderer
                .render(&plan, &[capture(&output, a)], &document)
                .unwrap();
            let second = ReferenceRenderer
                .render(&plan, &[capture(&output, b)], &document)
                .unwrap();
            assert_eq!(first, first_again, "failed for {output_transform:?}");
            assert_ne!(
                first, second,
                "source pixels were ignored for {output_transform:?}"
            );
            assert_eq!(
                encode_png(&first).unwrap(),
                encode_png(&first_again).unwrap(),
                "deterministic encoded bytes failed for {output_transform:?}"
            );
            for y in 2..6 {
                for x in 3..9 {
                    assert!(first.pixel(x, y).unwrap()[3] > 0);
                }
            }
        }
    }
}

#[test]
fn strong_blur_retains_box_filter_while_pixelation_matches_ordinary_effects() {
    let output = output(8, 6, 8, 6, OutputTransform::Normal, 120);
    let pixels = (0..6)
        .flat_map(|y| {
            (0..8).map(move |x| {
                rgba(
                    (x * 29 + y * 7) as u8,
                    (x * 11 + y * 31) as u8,
                    (x * 17 + y * 13) as u8,
                )
            })
        })
        .collect::<Vec<_>>();
    let payload_pairs = [
        (
            SceneObjectPayload::Blur { radius: 2.0 },
            SceneObjectPayload::StrongBlur {
                radius: 2.0,
                seed: 0x1234,
            },
        ),
        (
            SceneObjectPayload::Pixelate {
                block_size: 3.0,
                phase_x: 0.0,
                phase_y: 0.0,
            },
            SceneObjectPayload::StrongPixelate {
                block_size: 3.0,
                seed: 0x5678,
            },
        ),
    ];

    for (ordinary, strong) in payload_pairs {
        let blur = matches!(ordinary, SceneObjectPayload::Blur { .. });
        let mut ordinary_document = document_with_regions(&[(0.0, 0.0, 8.0, 6.0)]);
        add_object(
            &mut ordinary_document,
            transform(1.0, 1.0),
            Rect::from_xywh(0.0, 0.0, 6.0, 4.0).unwrap(),
            ordinary,
        );
        let mut strong_document = document_with_regions(&[(0.0, 0.0, 8.0, 6.0)]);
        add_object(
            &mut strong_document,
            transform(1.0, 1.0),
            Rect::from_xywh(0.0, 0.0, 6.0, 4.0).unwrap(),
            strong,
        );
        let plan = plan(&ordinary_document, &output);
        let ordinary_image = ReferenceRenderer
            .render(
                &plan,
                &[capture(&output, pixels.clone())],
                &ordinary_document,
            )
            .unwrap();
        let strong_image = ReferenceRenderer
            .render(&plan, &[capture(&output, pixels.clone())], &strong_document)
            .unwrap();
        if blur {
            let source = capture(&output, pixels.clone());
            let expected = crate::effects::box_blur_region(
                &source.image,
                2,
                crate::pipeline::PixelBounds::full(&plan),
                &crate::reference::RenderCancellation::new(&AtomicBool::new(false)),
            )
            .unwrap();
            for y in 1..5 {
                for x in 1..7 {
                    assert_eq!(strong_image.pixel(x, y), expected.pixel(x, y));
                }
            }
            assert_ne!(ordinary_image, strong_image);
        } else {
            assert_eq!(ordinary_image, strong_image);
        }
    }
}

#[test]
fn strong_effect_matrix_tracks_source_across_every_output_transform_and_scale() {
    let transforms = [
        OutputTransform::Normal,
        OutputTransform::Rotate90,
        OutputTransform::Rotate180,
        OutputTransform::Rotate270,
        OutputTransform::Flipped,
        OutputTransform::Flipped90,
        OutputTransform::Flipped180,
        OutputTransform::Flipped270,
    ];
    // Both cases describe the same 8x6 logical output. The fractional case
    // deliberately exercises non-integral GLS boundaries in native texels.
    let scales = [(120, 8, 6), (180, 12, 9)];
    let blur_bounds = Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 5.0, 3.5).unwrap();
    let pixelate_bounds = Rect::<GlobalLogical>::from_xywh(3.0, 2.0, 5.0, 4.0).unwrap();
    assert!(blur_bounds.intersects(pixelate_bounds));

    for output_transform in transforms {
        for (scale_120, oriented_width, oriented_height) in scales {
            let (physical_width, physical_height) = if output_transform.swaps_axes() {
                (oriented_height, oriented_width)
            } else {
                (oriented_width, oriented_height)
            };
            let output = output(
                8,
                6,
                physical_width,
                physical_height,
                output_transform,
                scale_120,
            );
            // The union reaches every output edge while retaining transparent
            // gaps at the top-right and bottom-right. This makes strong-effect
            // bounds cross both export edges and internal region-mask boundaries.
            let mut document = document_with_regions(&[(0.0, 0.0, 4.5, 6.0), (4.5, 1.0, 3.5, 4.0)]);
            add_object(
                &mut document,
                transform(0.0, 0.0),
                Rect::from_xywh(0.0, 0.0, 5.0, 3.5).unwrap(),
                SceneObjectPayload::StrongBlur {
                    radius: 1.75,
                    seed: 0x73f1_9a52_b6c4_08ed,
                },
            );
            add_object(
                &mut document,
                transform(3.0, 2.0),
                Rect::from_xywh(0.0, 0.0, 5.0, 4.0).unwrap(),
                SceneObjectPayload::StrongPixelate {
                    block_size: 1.25,
                    seed: 0xd093_ea74_15bc_62f8,
                },
            );
            // Force a later source-reading pass across the strong-effect overlap and
            // the non-rectangular region boundary.
            add_object(
                &mut document,
                transform(0.0, 0.0),
                Rect::from_xywh(0.0, 0.0, 8.0, 6.0).unwrap(),
                SceneObjectPayload::Blur { radius: 0.75 },
            );

            let plan = plan(&document, &output);
            assert!(plan.mask.as_bytes().contains(&0));
            assert!(plan.mask.as_bytes().contains(&255));
            let mut protected_included = false;
            let mut protected_excluded = false;
            for export_y in 0..plan.height {
                for export_x in 0..plan.width {
                    let global = Point::new(
                        plan.bounds_gls.min.x + (f64::from(export_x) + 0.5) / plan.export_scale(),
                        plan.bounds_gls.min.y + (f64::from(export_y) + 0.5) / plan.export_scale(),
                    );
                    if blur_bounds.contains(global) || pixelate_bounds.contains(global) {
                        if plan.mask.value(export_x, export_y) == Some(0) {
                            protected_excluded = true;
                        } else {
                            protected_included = true;
                        }
                    }
                }
            }
            assert!(
                protected_included && protected_excluded,
                "fixture did not cross a region-mask boundary for {output_transform:?} at scale {scale_120}/120"
            );

            let mut first_source = Vec::new();
            let mut second_source = Vec::new();
            let mut changed_protected_texels = 0_u32;
            for y in 0..physical_height {
                for x in 0..physical_width {
                    let texel = Rect::from_xywh(f64::from(x), f64::from(y), 1.0, 1.0).unwrap();
                    let footprint = output.capture_to_global.transform_rect_bounds(texel);
                    let protected =
                        blur_bounds.intersects(footprint) || pixelate_bounds.intersects(footprint);
                    let first = [
                        (x.wrapping_mul(31) + y.wrapping_mul(17) + 3) as u8,
                        (x.wrapping_mul(11) + y.wrapping_mul(43) + 7) as u8,
                        (x.wrapping_mul(47) + y.wrapping_mul(5) + 13) as u8,
                        (x.wrapping_mul(19) + y.wrapping_mul(23) + 97) as u8,
                    ];
                    first_source.push(first);
                    if protected {
                        changed_protected_texels += 1;
                        second_source.push([
                            first[2].wrapping_add(89),
                            first[0].wrapping_add(137),
                            first[1].wrapping_add(211),
                            first[3].wrapping_add(53),
                        ]);
                    } else {
                        second_source.push(first);
                    }
                }
            }
            assert!(changed_protected_texels > 0);

            let first = ReferenceRenderer
                .render(&plan, &[capture(&output, first_source.clone())], &document)
                .unwrap();
            let first_again = ReferenceRenderer
                .render(&plan, &[capture(&output, first_source)], &document)
                .unwrap();
            let second = ReferenceRenderer
                .render(&plan, &[capture(&output, second_source)], &document)
                .unwrap();
            assert_eq!(
                first.as_rgba(),
                first_again.as_rgba(),
                "RGBA determinism failed for {output_transform:?} at scale {scale_120}/120"
            );
            assert_ne!(
                first.as_rgba(),
                second.as_rgba(),
                "source changes were lost for {output_transform:?} at scale {scale_120}/120"
            );
            assert_eq!(
                encode_png(&first).unwrap(),
                encode_png(&first_again).unwrap(),
                "PNG determinism failed for {output_transform:?} at scale {scale_120}/120"
            );
        }
    }
}

#[test]
fn spotlight_union_rounded_corners_and_zero_opacity() {
    let output = output(12, 6, 12, 6, OutputTransform::Normal, 120);
    let capture = solid_capture(&output, [200, 100, 50, 128]);
    let mut document = document_with_regions(&[(0., 0., 12., 6.)]);
    add_object(
        &mut document,
        transform(1., 1.),
        Rect::from_xywh(0., 0., 4., 4.).unwrap(),
        SceneObjectPayload::Highlight {
            opacity: 0.6,
            corner_radius: 2.,
        },
    );
    add_object(
        &mut document,
        transform(7., 1.),
        Rect::from_xywh(0., 0., 4., 4.).unwrap(),
        SceneObjectPayload::BlurHighlight {
            radius: 1.,
            corner_radius: 0.,
        },
    );
    let image = ReferenceRenderer
        .render(&plan(&document, &output), &[capture], &document)
        .unwrap();
    assert_eq!(image.pixel(3, 3), Some([200, 100, 50, 128]));
    assert_eq!(image.pixel(8, 3), Some([200, 100, 50, 128]));
    assert_eq!(image.pixel(1, 1).unwrap()[0], 80);
    assert_eq!(image.pixel(0, 0).unwrap()[3], 128);
    document.scene_objects.truncate(1);
    document.scene_objects[0].payload = SceneObjectPayload::Highlight {
        opacity: 0.,
        corner_radius: 2.,
    };
    let capture = solid_capture(&output, rgba(200, 100, 50));
    let image = ReferenceRenderer
        .render(&plan(&document, &output), &[capture], &document)
        .unwrap();
    assert_eq!(image.pixel(0, 0), Some(rgba(200, 100, 50)));
}

#[test]
fn spotlight_clear_region_keeps_flattened_redaction_and_crop_mask() {
    let output = output(12, 8, 24, 16, OutputTransform::Normal, 240);
    let capture = capture(
        &output,
        (0..384).map(|i| rgba((i % 255) as u8, 80, 30)).collect(),
    );
    let mut document = document_with_regions(&[(2., 1., 4., 4.), (8., 1., 2., 4.)]);
    let bounds = Rect::from_xywh(0., 0., 4., 4.).unwrap();
    add_object(
        &mut document,
        transform(2., 1.),
        bounds,
        SceneObjectPayload::StrongPixelate {
            block_size: 4.,
            seed: 42,
        },
    );
    let baseline = ReferenceRenderer
        .render(
            &plan(&document, &output),
            std::slice::from_ref(&capture),
            &document,
        )
        .unwrap();
    add_object(
        &mut document,
        transform(2., 1.),
        bounds,
        SceneObjectPayload::Highlight {
            opacity: 0.6,
            corner_radius: 0.,
        },
    );
    let image = ReferenceRenderer
        .render(&plan(&document, &output), &[capture], &document)
        .unwrap();
    assert_eq!(image.pixel(2, 2), baseline.pixel(2, 2));
    assert_eq!(image.pixel(9, 2), Some([0; 4]));
}

#[test]
fn spotlight_rotation_and_padding_keep_global_pixel_geometry() {
    let output = output(12, 8, 18, 12, OutputTransform::Normal, 180);
    let capture = solid_capture(&output, rgba(200, 100, 50));
    let mut document = document_with_regions(&[(3., 2., 5., 4.)]);
    // Ninety degrees about a translated origin, with a rectangular local cutout.
    add_object(
        &mut document,
        Affine::new(0., -1., 1., 0., 7., 2.),
        Rect::from_xywh(0., 0., 3., 3.).unwrap(),
        SceneObjectPayload::Highlight {
            opacity: 0.6,
            corner_radius: 0.,
        },
    );
    let config = Config::default();
    let plan = ExportPlanner::new(&config.limits)
        .plan_with_padding(&document.capture_regions, std::slice::from_ref(&output), 2)
        .unwrap();
    let image = ReferenceRenderer
        .render(&plan, &[capture], &document)
        .unwrap();
    for y in 0..plan.height {
        for x in 0..plan.width {
            let point = crate::pipeline::export_pixel_center(&plan, x, y);
            let clear = point.x > 4.0 && point.x <= 7.0 && (2.0..5.0).contains(&point.y);
            assert_eq!(
                image.pixel(x, y),
                Some(if clear {
                    rgba(200, 100, 50)
                } else {
                    rgba(80, 40, 20)
                })
            );
        }
    }
}

#[test]
fn spotlight_filter_and_union_scanning_observe_cancellation() {
    let output = output(64, 32, 64, 32, OutputTransform::Normal, 120);
    let mut document = document_with_regions(&[(0., 0., 64., 32.)]);
    add_object(
        &mut document,
        transform(20., 10.),
        Rect::from_xywh(0., 0., 10., 10.).unwrap(),
        SceneObjectPayload::BlurHighlight {
            radius: 12.,
            corner_radius: 3.,
        },
    );
    let plan = plan(&document, &output);
    let mut image = Image::from_rgba(64, 32, vec![255; 64 * 32 * 4]).unwrap();
    let flag = AtomicBool::new(false);
    let cancellation = crate::reference::RenderCancellation::cancelling_after(&flag, 20);
    assert!(matches!(
        crate::spotlight::apply(&plan, &document, &mut image, &cancellation),
        Err(RenderError::Cancelled)
    ));
    document.scene_objects[0].payload = SceneObjectPayload::Highlight {
        opacity: 0.6,
        corner_radius: 0.,
    };
    document.scene_objects[0].local_bounds = Rect::from_xywh(0., 0., 64., 32.).unwrap();
    let flag = AtomicBool::new(false);
    let cancellation = crate::reference::RenderCancellation::cancelling_after(&flag, 10);
    assert!(matches!(
        crate::spotlight::apply(&plan, &document, &mut image, &cancellation),
        Err(RenderError::Cancelled)
    ));
}

#[test]
fn spotlight_blurs_only_outside_the_combined_clear_union_using_maximum_radius() {
    let output = output(16, 8, 16, 8, OutputTransform::Normal, 120);
    let pixels: Vec<_> = (0..128)
        .map(|index| {
            if index % 16 == 8 {
                rgba(255, 255, 255)
            } else {
                rgba(0, 0, 0)
            }
        })
        .collect();
    let capture = capture(&output, pixels);
    let mut document = document_with_regions(&[(0., 0., 16., 8.)]);
    add_object(
        &mut document,
        transform(7., 0.),
        Rect::from_xywh(0., 0., 3., 2.).unwrap(),
        SceneObjectPayload::BlurHighlight {
            radius: 1.,
            corner_radius: 0.,
        },
    );
    add_object(
        &mut document,
        transform(7., 6.),
        Rect::from_xywh(0., 0., 3., 2.).unwrap(),
        SceneObjectPayload::BlurHighlight {
            radius: 2.,
            corner_radius: 0.,
        },
    );
    let image = ReferenceRenderer
        .render(
            &plan(&document, &output),
            std::slice::from_ref(&capture),
            &document,
        )
        .unwrap();
    assert_eq!(image.pixel(8, 1), Some(rgba(255, 255, 255)));
    assert_eq!(image.pixel(8, 6), Some(rgba(255, 255, 255)));
    assert_eq!(image.pixel(8, 4), Some(rgba(85, 85, 85)));
    assert_eq!(image.pixel(7, 4), Some(rgba(64, 64, 64)));
    assert_eq!(image.pixel(5, 4), Some(rgba(0, 0, 0)));
}

#[test]
fn budgeted_renderer_checks_the_remaining_limit_before_rendering_small_crops() {
    let output = output(160, 120, 160, 120, OutputTransform::Normal, 120);
    let document = document_with_regions(&[(20., 10., 42., 39.)]);
    let plan = plan(&document, &output);
    let captures = [solid_capture(&output, rgba(1, 2, 3))];
    let required = plan.estimated_peak_image_memory_bytes;
    assert!(matches!(
        ReferenceRenderer.render_with_budget(&plan, &captures, &document, required - 1),
        Err(RenderError::Core(
            cookie_cutter_core::CoreError::ResourceLimit { .. }
        ))
    ));
    let exact = ReferenceRenderer
        .render_with_budget(&plan, &captures, &document, required)
        .unwrap();
    assert_eq!(
        exact,
        ReferenceRenderer
            .render(&plan, &captures, &document)
            .unwrap()
    );
}

#[test]
fn native_desktop_path_matches_atlas_including_transparency_and_never_skips_effects() {
    let output = OutputSnapshot::new(
        "desktop",
        Rect::from_xywh(-10., -8., 20., 16.).unwrap(),
        20,
        16,
        OutputTransform::Normal,
        120,
        ColorDescription::Srgb,
    )
    .unwrap();
    let mut pixels = vec![rgba(12, 34, 56); 20 * 16];
    pixels[0] = [255, 9, 33, 0];
    pixels[104] = [120, 70, 90, 22];
    let captures = [capture(&output, pixels)];
    let mut doc = document_with_regions(&[(-10., -8., 20., 16.)]);
    let mut translucent = color(0.4, 0.8, 0.7);
    translucent.alpha = 0.5;
    add_object(
        &mut doc,
        transform(-9., -7.),
        Rect::from_xywh(0., 0., 10., 8.).unwrap(),
        filled_rectangle(translucent),
    );
    let assert_equivalent = |document: &EditorDocument, direct: bool| {
        let plan = plan(document, &output);
        assert_eq!(
            super::pipeline::can_render_direct(&plan, &captures[0], document),
            direct
        );
        let budgeted = ReferenceRenderer
            .render_with_budget(
                &plan,
                &captures,
                document,
                plan.estimated_peak_image_memory_bytes,
            )
            .unwrap();
        let standard = ReferenceRenderer
            .render(&plan, &captures, document)
            .unwrap();
        assert_eq!(budgeted.as_rgba(), standard.as_rgba());
        assert_eq!(budgeted.pixel(0, 0), Some([0; 4]));
    };
    assert_equivalent(&doc, true);
    let gaps = document_with_regions(&[(-10., -8., 3., 16.), (7., -8., 3., 16.)]);
    assert_equivalent(&gaps, false);
    add_object(
        &mut doc,
        transform(-1., -2.),
        Rect::from_xywh(0., 0., 4., 6.).unwrap(),
        SceneObjectPayload::StrongPixelate {
            block_size: 12.,
            seed: 42,
        },
    );
    assert_equivalent(&doc, false);
}

#[test]
fn incremental_preview_matches_full_render_across_edits() {
    use std::sync::Arc;
    let output = output(128, 96, 128, 96, OutputTransform::Normal, 120);
    let capture = Arc::new(capture(
        &output,
        (0..128 * 96)
            .map(|i| {
                [
                    i as u8,
                    (i / 11) as u8,
                    (i / 53) as u8,
                    if i % 5 == 0 { 107 } else { 255 },
                ]
            })
            .collect(),
    ));
    let mut doc = document_with_regions(&[(0., 0., 128., 96.)]);
    let plan = plan(&doc, &output);
    let mut preview =
        crate::preview::Preview::new(capture.clone(), &Config::default().limits).unwrap();
    let mut displayed = capture.image.clone();
    let mut previous = Vec::new();
    let mut update = |doc: &EditorDocument| {
        let dirty = preview.damage(&previous, doc).unwrap();
        for area in &dirty {
            let patch = preview.render(doc, *area).unwrap();
            area.blit(&patch, &mut displayed).unwrap();
        }
        previous.clone_from(&doc.scene_objects);
        let expected = ReferenceRenderer
            .render(&plan, std::slice::from_ref(&capture), doc)
            .unwrap();
        assert_eq!(displayed, expected, "dirty regions {dirty:?}");
        dirty.iter().map(|p| p.width() * p.height()).sum::<u32>()
    };
    let rect = |w, h| Rect::from_xywh(0., 0., w, h).unwrap();
    for payload in [
        SceneObjectPayload::Highlight {
            opacity: 0.45,
            corner_radius: 6.,
        },
        SceneObjectPayload::BlurHighlight {
            radius: 5.,
            corner_radius: 6.,
        },
    ] {
        add_object(&mut doc, transform(12., 9.), rect(96., 71.), payload);
        assert_eq!(update(&doc), 128 * 96);
        doc.scene_objects[0].transform = transform(15.5, 10.);
        assert!(update(&doc) < 3500);
        doc.scene_objects[0].local_bounds = rect(98., 74.);
        assert!(update(&doc) < 3500);
        doc.scene_objects[0].transform = Affine::new(0.8, 0.6, -0.6, 0.8, 18., -10.);
        update(&doc);
        doc.scene_objects.clear();
        assert_eq!(update(&doc), 128 * 96);
    }
    let sample = |x, y| StrokeSample {
        position: Point::new(x, y),
        pressure: 0.9,
        opacity: 0.75,
    };
    add_object(
        &mut doc,
        transform(3., 4.),
        rect(100., 70.),
        SceneObjectPayload::Pencil(PencilObject {
            width: 7.,
            samples: vec![sample(0., 0.), sample(97., 68.)],
            color: color(1., 0., 0.),
            smoothing: 0.,
            cap: CapStyle::Round,
        }),
    );
    update(&doc);
    for point in [sample(99., 69.), sample(99., 65.)] {
        let SceneObjectPayload::Pencil(p) = &mut doc.scene_objects[0].payload else {
            unreachable!()
        };
        p.samples.truncate(2);
        p.samples.push(point);
        assert!(update(&doc) < 256);
    }
    add_object(
        &mut doc,
        transform(-6., 4.),
        rect(112., 82.),
        SceneObjectPayload::Blur { radius: 5. },
    );
    update(&doc);
    doc.scene_objects[1].local_bounds = rect(117., 85.);
    assert!(update(&doc) < 2_500);
    add_object(
        &mut doc,
        transform(13.25, 12.5),
        rect(85., 48.),
        filled_rectangle(color(0., 1., 0.)),
    );
    update(&doc);
    doc.scene_objects[2].transform = transform(20., 15.);
    update(&doc);
    add_object(
        &mut doc,
        transform(1., 1.),
        rect(103., 72.),
        SceneObjectPayload::Eraser {
            samples: vec![sample(0., 3.), sample(102., 72.)],
            width: 10.,
            hardness: 0.7,
        },
    );
    update(&doc);
    add_object(
        &mut doc,
        transform(71., 17.),
        rect(49., 57.),
        SceneObjectPayload::StrongPixelate {
            block_size: 12.,
            seed: 2,
        },
    );
    update(&doc);
    add_object(
        &mut doc,
        transform(51., 30.),
        rect(43., 18.),
        SceneObjectPayload::SmartCensor,
    );
    update(&doc);
    add_object(
        &mut doc,
        transform(30., 20.),
        rect(47., 25.),
        SceneObjectPayload::Highlight {
            opacity: 0.5,
            corner_radius: 4.,
        },
    );
    add_object(
        &mut doc,
        transform(64., 22.),
        rect(32., 37.),
        SceneObjectPayload::BlurHighlight {
            radius: 4.,
            corner_radius: 8.,
        },
    );
    update(&doc);
    doc.scene_objects[6].transform = transform(37., 24.);
    assert_eq!(update(&doc), 128 * 96);
    doc.scene_objects[5].visible = false;
    update(&doc);
    doc.scene_objects[7].transform = transform(57., 21.);
    assert!(update(&doc) < 2000);
    doc.scene_objects[7].payload = SceneObjectPayload::BlurHighlight {
        radius: 8.,
        corner_radius: 8.,
    };
    assert_eq!(update(&doc), 128 * 96);
    doc.scene_objects[5].visible = true;
    update(&doc);
    doc.scene_objects[4].transform = transform(60., 4.);
    update(&doc);
    doc.scene_objects[1].visible = false;
    update(&doc);
    doc.scene_objects.swap(2, 3);
    update(&doc);
    while doc.scene_objects.pop().is_some() {
        update(&doc);
    }
    assert_eq!(update(&doc), 0);
}

#[test]
fn display_matte_does_not_change_the_export_or_accumulate_on_redraw() {
    let original = Image::from_rgba(
        3,
        1,
        vec![250, 240, 230, 0, 8, 9, 10, 255, 240, 120, 60, 128],
    )
    .unwrap();
    let mut patch = original.clone();
    crate::preview::flatten(&mut patch, [24, 24, 28]);
    assert_eq!(patch.pixel(0, 0), Some([24, 24, 28, 255]));
    assert_eq!(patch.pixel(1, 0), Some([8, 9, 10, 255]));
    assert_eq!(patch.pixel(2, 0), Some([132, 72, 44, 255]));
    let once = patch.clone();
    crate::preview::flatten(&mut patch, [24, 24, 28]);
    assert_eq!(patch, once);
    assert_eq!(original.pixel(2, 0), Some([240, 120, 60, 128]));
}

#[test]
fn blur_and_spotlight_share_a_round_falloff_without_a_square_plateau() {
    let out = output(64, 64, 64, 64, OutputTransform::Normal, 120);
    let mut pixels = vec![rgba(0, 0, 0); 4096];
    for y in 29..36 {
        for x in 29..36 {
            pixels[y * 64 + x] = rgba(255, 255, 255);
        }
    }
    let desktop = capture(&out, pixels);
    let draw = |size: f64, payload| {
        let mut doc = document_with_regions(&[(0., 0., 64., 64.)]);
        add_object(
            &mut doc,
            transform(0., 0.),
            Rect::from_xywh(0., 0., size, size).unwrap(),
            payload,
        );
        ReferenceRenderer
            .render(&plan(&doc, &out), std::slice::from_ref(&desktop), &doc)
            .unwrap()
    };
    let blur = draw(64., SceneObjectPayload::Blur { radius: 12. });
    let highlight = draw(
        8.,
        SceneObjectPayload::BlurHighlight {
            radius: 12.,
            corner_radius: 0.,
        },
    );
    let red = |x, y| blur.pixel(x, y).unwrap()[0];
    assert!(red(32, 32) > red(36, 32) && red(36, 32) > red(40, 32));
    assert!(red(37, 32).abs_diff(red(35, 36)) <= 3);
    for y in 16..48 {
        for x in 16..48 {
            assert_eq!(blur.pixel(x, y), highlight.pixel(x, y));
        }
    }
}

#[test]
#[ignore = "manual native desktop preview timing probe"]
fn highlight_drag_cost() {
    use std::{sync::Arc, time::Instant};
    let output = output(1920, 1080, 1920, 1080, OutputTransform::Normal, 120);
    let capture = Arc::new(solid_capture(&output, rgba(100, 160, 210)));
    for payload in [
        SceneObjectPayload::Highlight {
            opacity: 0.5,
            corner_radius: 8.,
        },
        SceneObjectPayload::BlurHighlight {
            radius: 16.,
            corner_radius: 8.,
        },
    ] {
        let mut preview =
            crate::preview::Preview::new(capture.clone(), &Config::default().limits).unwrap();
        let mut doc = document_with_regions(&[(0., 0., 1920., 1080.)]);
        add_object(
            &mut doc,
            transform(100., 100.),
            Rect::from_xywh(0., 0., 800., 500.).unwrap(),
            payload,
        );
        let start = Instant::now();
        let mut displayed = preview.render(&doc, preview.full()).unwrap();
        let initial = start.elapsed();
        let start = Instant::now();
        let mut pixels = 0;
        for i in 1..=60 {
            let old = doc.scene_objects.clone();
            doc.scene_objects[0].transform = transform(100. + f64::from(i) * 4., 100.);
            for area in preview.damage(&old, &doc).unwrap() {
                let mut patch = preview.render(&doc, area).unwrap();
                crate::preview::flatten(&mut patch, [24, 24, 28]);
                area.blit(&patch, &mut displayed).unwrap();
                pixels += area.width() * area.height();
            }
        }
        eprintln!(
            "{:?} initial {initial:?}, mean drag {:?}, {} pixels/frame",
            doc.scene_objects[0].payload,
            start.elapsed() / 60,
            pixels / 60
        );
        assert!(pixels / 60 < 40_000);
        assert_eq!(displayed, preview.render(&doc, preview.full()).unwrap());
    }
}

#[test]
fn aligned_atlas_clips_negative_origins_and_keeps_first_output_even_when_transparent() {
    let left = OutputSnapshot::new(
        "left",
        Rect::from_xywh(-3., -1., 5., 3.).unwrap(),
        5,
        3,
        OutputTransform::Normal,
        120,
        ColorDescription::Srgb,
    )
    .unwrap();
    let right = output(5, 3, 5, 3, OutputTransform::Normal, 120);
    let document = document_with_regions(&[(-2., 0., 3., 2.), (2., 0., 2., 2.)]);
    let plan = ExportPlanner::new(&Config::default().limits)
        .plan(&document.capture_regions, &[left.clone(), right.clone()])
        .unwrap();
    let mut first = solid_capture(&left, rgba(1, 2, 3));
    first.image.set_pixel(1, 1, rgba(7, 8, 9));
    first.image.set_pixel(3, 1, [10, 20, 30, 0]);
    let second = solid_capture(&right, rgba(4, 5, 6));
    let result = ReferenceRenderer
        .render(&plan, &[first, second], &document)
        .unwrap();
    assert_eq!(result.pixel(0, 0), Some(rgba(7, 8, 9)));
    assert_eq!(result.pixel(2, 0), Some([0; 4]));
    assert_eq!(result.pixel(2, 1), Some(rgba(1, 2, 3)));
    assert_eq!(result.pixel(3, 1), Some([0; 4]));
    assert_eq!(result.pixel(4, 1), Some(rgba(4, 5, 6)));
}
