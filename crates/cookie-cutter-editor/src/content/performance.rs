//! Pixel oracle and opt-in component probe. Instrumentation is test-only.
use super::*;
use cookie_cutter_shared_memory::{SharedPixels, seal_pixels};
use std::{cell::Cell, hint::black_box, time::Instant};

#[derive(Clone, Copy, Default)]
struct Metrics {
    original_pointer: usize,
    pixel_capacity: usize,
    average_calls: u64,
    cache_bytes: usize,
    generated_rows: u32,
    weighted_samples: u64,
    sample_bounds: u64,
}
thread_local! {
    static METRICS: Cell<Metrics> = const { Cell::new(Metrics {
        original_pointer: 0, pixel_capacity: 0, average_calls: 0, cache_bytes: 0,
        generated_rows: 0, weighted_samples: 0, sample_bounds: 0,
    }) };
}

pub(super) fn reset() {
    METRICS.set(Metrics::default());
}

pub(super) fn record_sample_bounds(count: u64) {
    METRICS.set(Metrics {
        sample_bounds: METRICS.get().sample_bounds + count,
        ..METRICS.get()
    });
}

pub(super) fn record_weighted_samples(count: u64) {
    METRICS.set(Metrics {
        weighted_samples: METRICS.get().weighted_samples + count,
        ..METRICS.get()
    });
}

pub(super) fn record(
    original_pointer: usize,
    pixel_capacity: usize,
    average_calls: u64,
    cache_bytes: usize,
    generated_rows: u32,
) {
    METRICS.set(Metrics {
        original_pointer,
        pixel_capacity,
        average_calls,
        cache_bytes,
        generated_rows,
        weighted_samples: METRICS.get().weighted_samples,
        sample_bounds: METRICS.get().sample_bounds,
    });
}

fn source(width: u32, height: u32, alpha_mode: u32) -> SourceFrame {
    let pixels: Vec<_> = (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                let alpha = match alpha_mode {
                    1 => ((x * 17 + y * 7) % 256) as u8,
                    2 => 0,
                    _ => 255,
                };
                [
                    ((x * 13 + y * 3) % 256) as u8,
                    ((x * 3 + y * 29) % 256) as u8,
                    ((x * 31 + y * 11) % 256) as u8,
                    alpha,
                ]
            })
        })
        .collect();
    let fd = seal_pixels(&pixels).unwrap();
    SourceFrame {
        output_name: "pixelation-fixture".into(),
        width,
        height,
        pixels: SharedPixels::from_fd(fd, pixels.len(), pixels.len()).unwrap(),
        known_opaque: alpha_mode == 0,
    }
}

fn object(payload: SceneObjectPayload) -> SceneObject {
    SceneObject::new(
        Affine::new(1., 0., 0., 1., 0., 0.),
        Rect::from_xywh(0., 0., 32., 32.).unwrap(),
        payload,
    )
    .unwrap()
}

#[test]
fn no_halo_effect_reuses_the_generated_pixel_allocation() {
    let frame = source(512, 128, 1);
    let document = Rect::from_xywh(0., 0., 512., 128.).unwrap();
    for payload in [
        SceneObjectPayload::Pixelate {
            block_size: 12.,
            phase_x: 0.25,
            phase_y: -0.75,
        },
        SceneObjectPayload::StrongPixelate {
            block_size: 12.,
            seed: 17,
        },
    ] {
        let image = effect(&object(payload), &frame, document, document, 1., [512, 128]).unwrap();
        assert_eq!(
            image.pixels.as_ptr() as usize,
            METRICS.get().original_pointer,
            "a zero-halo effect must return the existing pixel allocation"
        );
    }
}

#[test]
fn wide_pixelation_computes_each_retained_block_once() {
    for (width, height, block_size) in [(768, 48, 3.), (3840, 48, 12.)] {
        let frame = source(width, height, 1);
        let document = Rect::from_xywh(0., 0., f64::from(width), f64::from(height)).unwrap();
        for payload in [
            SceneObjectPayload::Pixelate {
                block_size,
                phase_x: 0.,
                phase_y: 0.,
            },
            SceneObjectPayload::StrongPixelate {
                block_size,
                seed: 17,
            },
        ] {
            let image = effect(
                &object(payload),
                &frame,
                document,
                document,
                1.,
                [width, height],
            )
            .unwrap();
            assert_eq!(image.pixels.len(), (width * height) as usize);
            let blocks = (f64::from(width) / block_size).ceil() as u64
                * (f64::from(height) / block_size).ceil() as u64;
            assert_eq!(
                METRICS.get().average_calls,
                blocks,
                "a block row that fits the bounded row cache must be averaged only once"
            );
        }
    }
}

#[test]
fn sampling_bounds_are_reused_across_columns_and_rows() {
    let frame = source(768, 48, 1);
    let document = Rect::from_xywh(0., 0., 768., 48.).unwrap();
    let object = object(SceneObjectPayload::Pixelate {
        block_size: 3.,
        phase_x: 0.,
        phase_y: 0.,
    });
    let image = effect(&object, &frame, document, document, 1., [768, 48]).unwrap();
    assert_eq!(
        image.pixels,
        legacy_effect(&object, &frame, document, document, 1., [768, 48])
            .unwrap()
            .pixels
    );
    // 768 / 3 distinct columns and 48 / 3 distinct rows. These bounds
    // are independent of the renderer's cache and block traversal.
    assert_eq!(METRICS.get().sample_bounds, 256 + 16);
}

#[test]
fn pixelation_generates_only_distinct_block_rows() {
    // Expected row counts are independent of the renderer: 48/3, 48/12,
    // and partial rows at fractional scale/phase, including a one-column tile.
    for (width, height, block_size, scale, phase_y, normal_rows, strong_rows) in [
        (768, 48, 3., 1., 0., 16, 16),
        (512, 48, 12., 1., 0., 4, 4),
        (3840, 48, 12., 1., 0., 4, 4),
        (768, 48, 3., 1.25, 0.5, 14, 13),
        (1, 17, 1., 2., 0., 9, 9),
    ] {
        let frame = source(width, height, 1);
        let document = Rect::from_xywh(
            -211.4,
            -17.2,
            f64::from(width) / scale,
            f64::from(height) / scale,
        )
        .unwrap();
        for (payload, expected_rows) in [
            (
                SceneObjectPayload::Pixelate {
                    block_size,
                    phase_x: -0.25,
                    phase_y,
                },
                normal_rows,
            ),
            (
                SceneObjectPayload::StrongPixelate {
                    block_size,
                    seed: 17,
                },
                strong_rows,
            ),
        ] {
            let object = object(payload);
            let image =
                effect(&object, &frame, document, document, scale, [width, height]).unwrap();
            assert_eq!(
                image.pixels,
                legacy_effect(&object, &frame, document, document, scale, [width, height],)
                    .unwrap()
                    .pixels
            );
            assert_eq!(
                METRICS.get().generated_rows,
                expected_rows,
                "identical pixelation rows must reuse generated pixels"
            );
        }
    }
}

#[test]
fn known_opaque_averages_skip_alpha_weighting_with_exact_integer_rounding() {
    let pixels = [0, 7, 254, 255, 1, 8, 255, 255, 255, 9, 0, 255];
    let fd = seal_pixels(&pixels).unwrap();
    let mut frame = SourceFrame {
        output_name: "opaque-average".into(),
        width: 3,
        height: 1,
        pixels: SharedPixels::from_fd(fd, pixels.len(), pixels.len()).unwrap(),
        known_opaque: true,
    };
    let document = Rect::from_xywh(0., 0., 3., 1.).unwrap();
    reset();
    assert_eq!(
        average_block(&frame, document, 0., 0., 3.),
        [85, 8, 169, 255]
    );
    assert_eq!(
        METRICS.get().weighted_samples,
        0,
        "guaranteed-opaque samples need no alpha-weighted arithmetic"
    );
    frame.known_opaque = false;
    reset();
    assert_eq!(
        average_block(&frame, document, 0., 0., 3.),
        [85, 8, 169, 255]
    );
    assert_eq!(METRICS.get().weighted_samples, 3);
}

#[test]
fn opaque_averages_match_the_frozen_weighted_reference_at_clipped_edges() {
    for (width, height) in [(1, 17), (17, 1), (31, 23), (257, 19)] {
        let mut frame = source(width, height, 0);
        for scale in [0.75, 1., 1.25] {
            let document = Rect::from_xywh(
                -13.25,
                -7.5,
                f64::from(width) / scale,
                f64::from(height) / scale,
            )
            .unwrap();
            for size in [1., 1.1, 3.5, 64., 4096.] {
                for (dx, dy) in [
                    (-19.25, -3.5),
                    (0., 0.),
                    (0.25, 0.75),
                    (13.5, 5.25),
                    (10_000., 10_000.),
                ] {
                    let x = document.min.x + dx;
                    let y = document.min.y + dy;
                    let expected = legacy_average_block(&frame, document, x, y, size);
                    for known_opaque in [true, false] {
                        frame.known_opaque = known_opaque;
                        assert_eq!(average_block(&frame, document, x, y, size), expected);
                    }
                }
            }
        }
    }
}

#[test]
fn effects_match_the_frozen_pixel_oracle_for_scale_phase_alpha_and_clipping() {
    for alpha in [0, 1, 2] {
        let frame = source(769, 53, alpha);
        for scale in [0.75, 1., 1.25, 2.] {
            let document = Rect::from_xywh(-211.4, -17.2, 769. / scale, 53. / scale).unwrap();
            for block_size in [1., 3.5, 12., 1024.] {
                for payload in [
                    SceneObjectPayload::Pixelate {
                        block_size,
                        phase_x: -2.25,
                        phase_y: 0.75,
                    },
                    SceneObjectPayload::StrongPixelate {
                        block_size,
                        seed: 17,
                    },
                ] {
                    let object = object(payload);
                    for bounds in [
                        document,
                        Rect::from_xywh(
                            document.min.x + 3.2 / scale,
                            document.min.y + 1.5 / scale,
                            743. / scale,
                            47. / scale,
                        )
                        .unwrap(),
                    ] {
                        let bounds = align(bounds, scale);
                        let size = [
                            (bounds.width() * scale).round() as u32,
                            (bounds.height() * scale).round() as u32,
                        ];
                        let expected =
                            legacy_effect(&object, &frame, document, bounds, scale, size).unwrap();
                        let actual =
                            effect(&object, &frame, document, bounds, scale, size).unwrap();
                        assert_eq!(actual.size, expected.size);
                        assert_eq!(
                            actual.pixels, expected.pixels,
                            "alpha={alpha} scale={scale} block={block_size} bounds={bounds:?}"
                        );
                    }
                }
            }
        }
    }
    for (width, height, block_size) in [
        (16384, 1, 1.),
        (8193, 5, 3.),
        (16384, 2, 2.),
        (1, 17, 1.),
        (17, 1, 1.),
    ] {
        let frame = source(width, height, 1);
        let document = Rect::from_xywh(-5., 3., f64::from(width), f64::from(height)).unwrap();
        let object = object(SceneObjectPayload::Pixelate {
            block_size,
            phase_x: 0.5,
            phase_y: -0.5,
        });
        assert_eq!(
            effect(&object, &frame, document, document, 1., [width, height])
                .unwrap()
                .pixels,
            legacy_effect(&object, &frame, document, document, 1., [width, height])
                .unwrap()
                .pixels
        );
    }
    let frame = source(31, 23, 1);
    let document = Rect::from_xywh(-8., 4., 31., 23.).unwrap();
    for radius in [0.0_f64, 2., 7.] {
        let mut object = object(SceneObjectPayload::Blur {
            radius: radius.max(1.),
        });
        object.payload = SceneObjectPayload::Blur { radius };
        assert_eq!(
            effect(&object, &frame, document, document, 1., [31, 23])
                .unwrap()
                .pixels,
            legacy_effect(&object, &frame, document, document, 1., [31, 23])
                .unwrap()
                .pixels
        );
    }
}

/// Run in a fresh process. Fixture setup, output checking and RSS reads are
/// outside the effect timer. The local average counter is present in all probes.
#[test]
#[ignore = "opt-in pixelation component measurement"]
fn pixelation_performance_probe() {
    let fixture: serde_json::Value = serde_json::from_slice(
        &std::fs::read(std::env::var("COOKIE_CUTTER_PIXELATION_FIXTURE").unwrap()).unwrap(),
    )
    .unwrap();
    let width = fixture["width"].as_u64().unwrap() as u32;
    let height = fixture["height"].as_u64().unwrap() as u32;
    let scale = fixture["scale"].as_f64().unwrap_or(1.);
    let alpha = fixture["alpha"].as_u64().unwrap_or(0) as u32;
    let block_size = fixture["block"].as_f64().unwrap();
    let strong = fixture["strong"].as_bool().unwrap_or(false);
    let iterations = fixture["iterations"].as_u64().unwrap_or(5);
    let frame = source(width, height, alpha);
    let document = Rect::from_xywh(
        -211.4,
        -17.2,
        f64::from(width) / scale,
        f64::from(height) / scale,
    )
    .unwrap();
    let object = object(if strong {
        SceneObjectPayload::StrongPixelate {
            block_size,
            seed: 17,
        }
    } else {
        SceneObjectPayload::Pixelate {
            block_size,
            phase_x: 0.25,
            phase_y: -0.75,
        }
    });
    let mut samples = Vec::new();
    let mut checksum = None;
    let mut last = Metrics::default();
    let mut reused = false;
    for _ in 0..iterations {
        let start = Instant::now();
        let image = black_box(
            effect(
                black_box(&object),
                black_box(&frame),
                document,
                document,
                scale,
                [width, height],
            )
            .unwrap(),
        );
        samples.push(start.elapsed().as_secs_f64() * 1000.);
        last = METRICS.get();
        reused = image.pixels.as_ptr() as usize == last.original_pointer;
        let hash = image
            .pixels
            .iter()
            .flat_map(|p| p.to_array())
            .fold(0xcbf29ce484222325_u64, |h, byte| {
                (h ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            });
        if let Some(previous) = checksum {
            assert_eq!(previous, hash);
        }
        checksum = Some(hash);
    }
    let memory = std::fs::read_to_string("/proc/self/status").unwrap();
    let peak_rss_kib: u64 = memory
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let output = serde_json::json!({"samples_ms":samples,"pixel_checksum_fnv64":checksum,
        "average_calls":last.average_calls,"generated_pixel_capacity_bytes":last.pixel_capacity * size_of::<Color32>(),
        "reuses_generated_pixels":reused,"peak_rss_kib":peak_rss_kib,"fixture":fixture,
        "pixelation_cache_bytes":last.cache_bytes,
        "generated_rows":last.generated_rows,"weighted_samples":last.weighted_samples,
        "sample_bounds":last.sample_bounds});
    std::fs::write(
        std::env::var("COOKIE_CUTTER_PIXELATION_REPORT").unwrap(),
        serde_json::to_vec_pretty(&output).unwrap(),
    )
    .unwrap();
}

// Frozen bbcae998 effect implementation: pixel oracle, not the optimized path.
fn legacy_effect(
    object: &SceneObject,
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    bounds: Rect<GlobalLogical>,
    scale: f64,
    size: [u32; 2],
) -> Result<egui::ColorImage> {
    let (block, radius, phase_x, phase_y) = match object.payload {
        SceneObjectPayload::Blur { radius } => (0., radius.min(96.), 0., 0.),
        SceneObjectPayload::StrongBlur { radius, .. } => {
            (0., (radius * 2.5).clamp(24., 96.), 0., 0.)
        }
        SceneObjectPayload::Pixelate {
            block_size,
            phase_x,
            phase_y,
        } => (block_size.max(1.), 0., phase_x, phase_y),
        SceneObjectPayload::StrongPixelate { block_size, .. } => (block_size.max(1.), 0., 0., 0.),
        _ => return Err("invalid effect".into()),
    };
    let halo = if radius > 0. {
        (radius * scale).ceil().clamp(1., 512.) as u32
    } else {
        0
    };
    let expanded = [
        size[0]
            .checked_add(halo * 2)
            .ok_or("effect width overflow")?,
        size[1]
            .checked_add(halo * 2)
            .ok_or("effect height overflow")?,
    ];
    let count = u64::from(expanded[0]) * u64::from(expanded[1]);
    // The helper's per-scene budget additionally checks retained tiles.
    if count > 128 * 1024 * 1024 {
        return Err("effect scratch budget exceeded".into());
    }
    let mut pixels = Vec::with_capacity(count as usize);
    let mut blocks = [None; 128];
    for y in 0..expanded[1] {
        for x in 0..expanded[0] {
            let gx = bounds.min.x + (f64::from(x) - f64::from(halo) + 0.5) / scale;
            let gy = bounds.min.y + (f64::from(y) - f64::from(halo) + 0.5) / scale;
            let p = if block > 0. {
                let bx = ((gx - document.min.x - phase_x) / block).floor() as i64;
                let by = ((gy - document.min.y - phase_y) / block).floor() as i64;
                let slot = (bx.wrapping_add(by.wrapping_mul(131)) as u64 % 128) as usize;
                if let Some((cx, cy, color)) =
                    blocks[slot].filter(|(cx, cy, _)| *cx == bx && *cy == by)
                {
                    let _ = (cx, cy);
                    color
                } else {
                    let color = legacy_average_block(
                        source,
                        document,
                        document.min.x + phase_x + bx as f64 * block,
                        document.min.y + phase_y + by as f64 * block,
                        block,
                    );
                    blocks[slot] = Some((bx, by, color));
                    color
                }
            } else {
                sample(source, document, gx, gy)
            };
            pixels.push(Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]));
        }
    }
    if halo > 0 && matches!(object.payload, SceneObjectPayload::Blur { .. }) {
        // Slow direct convolution to check the rolling implementation.
        let weights = cookie_cutter_render::BlurKernel::new(halo)?.weights();
        let divisor = weights.iter().sum::<u64>();
        let sample = |buf: &[Color32], start: usize, stride: usize| {
            let mut sums = [0; 4];
            for (i, weight) in weights.iter().enumerate() {
                for (sum, channel) in sums.iter_mut().zip(buf[start + i * stride].to_array()) {
                    *sum += weight * u64::from(channel);
                }
            }
            let [r, g, b, a] = sums.map(|v| ((v + divisor / 2) / divisor) as u8);
            Color32::from_rgba_premultiplied(r, g, b, a)
        };
        let w = expanded[0] as usize;
        let r = halo as usize;
        let mut rows = pixels.clone();
        for y in 0..expanded[1] as usize {
            for x in r..w - r {
                rows[y * w + x] = sample(&pixels, y * w + x - r, 1);
            }
        }
        for y in r..expanded[1] as usize - r {
            for x in r..w - r {
                pixels[y * w + x] = sample(&rows, (y - r) * w + x, w);
            }
        }
    } else if halo > 0 {
        blur(&mut pixels, expanded, halo as usize);
    }
    let mut cropped = Vec::with_capacity(size[0] as usize * size[1] as usize);
    for y in halo..halo + size[1] {
        let start = (y as usize * expanded[0] as usize) + halo as usize;
        cropped.extend_from_slice(&pixels[start..start + size[0] as usize]);
    }
    Ok(egui::ColorImage::new(
        [size[0] as usize, size[1] as usize],
        cropped,
    ))
}

// Frozen alpha-weighted average; independent of the optimized production path.
fn legacy_average_block(
    source: &SourceFrame,
    document: Rect<GlobalLogical>,
    x: f64,
    y: f64,
    size: f64,
) -> [u8; 4] {
    let sx = f64::from(source.width) / document.width();
    let sy = f64::from(source.height) / document.height();
    let x0 = ((x - document.min.x) * sx)
        .floor()
        .clamp(0., f64::from(source.width - 1)) as u32;
    let y0 = ((y - document.min.y) * sy)
        .floor()
        .clamp(0., f64::from(source.height - 1)) as u32;
    let x1 = ((x + size - document.min.x) * sx)
        .ceil()
        .clamp(f64::from(x0 + 1), f64::from(source.width)) as u32;
    let y1 = ((y + size - document.min.y) * sy)
        .ceil()
        .clamp(f64::from(y0 + 1), f64::from(source.height)) as u32;
    let mut sums = [0_u64; 4];
    for py in y0..y1 {
        for px in x0..x1 {
            let offset = (py as usize * source.width as usize + px as usize) * 4;
            let p = &source.pixels.as_ref()[offset..offset + 4];
            for c in 0..3 {
                sums[c] += u64::from(p[c]) * u64::from(p[3]);
            }
            sums[3] += u64::from(p[3]);
        }
    }
    let alpha = sums[3];
    if alpha == 0 {
        [0; 4]
    } else {
        [
            sums[0].checked_div(alpha).unwrap_or(0) as u8,
            sums[1].checked_div(alpha).unwrap_or(0) as u8,
            sums[2].checked_div(alpha).unwrap_or(0) as u8,
            (alpha / (u64::from(x1 - x0) * u64::from(y1 - y0))) as u8,
        ]
    }
}
