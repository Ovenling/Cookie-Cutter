//! Opt-in synthetic performance diagnostic for the authoritative CPU renderer.
//!
//! This deliberately does not run as a test or enforce performance thresholds.
//! It exercises three retained 2560x1440 captures, a non-rectangular export
//! mask, representative annotations/effects, and the deterministic final PNG
//! path without connecting to Wayland.

#![allow(
    clippy::cast_precision_loss,
    reason = "human-readable diagnostic output converts byte counts to MiB"
)]

use std::{
    error::Error,
    hint::black_box,
    io,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use cookie_cutter_core::{
    Affine, ColorDescription, Config, EditorDocument, ExportPlan, ExportPlanner, GlobalLogical,
    Local, OutputSnapshot, OutputTransform, Point, Rect, SceneObject,
    scene::{
        ArrowObject, BrushObject, Rgba, SceneObjectPayload, ShapeStyle, StrokeSample, TextObject,
    },
};
use cookie_cutter_render::{CapturedOutput, Image, ReferenceRenderer, encode_png_cancellable};

const OUTPUT_WIDTH: u32 = 2_560;
const OUTPUT_HEIGHT: u32 = 1_440;
const OUTPUT_COUNT: u32 = 3;
const DEFAULT_MEASURED_ITERATIONS: usize = 5;
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn main() {
    if let Err(error) = run() {
        eprintln!("synthetic reference diagnostic failed: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let iterations = measured_iterations()?;
    println!("Cookie Cutter synthetic reference-renderer diagnostic");
    println!(
        "scope: non-live CPU finalization; no Wayland, compositor, input, clipboard, files, or GPU"
    );
    println!(
        "topology: {OUTPUT_COUNT} synthetic {OUTPUT_WIDTH}x{OUTPUT_HEIGHT} RGBA8 captures, horizontal at scale 1"
    );
    println!("samples: 1 warmup + {iterations} measured (no timing thresholds)");

    let setup_started = Instant::now();
    let fixture = Fixture::new()?;
    let setup_elapsed = setup_started.elapsed();
    print_fixture(&fixture, setup_elapsed);

    let baseline_memory = process_memory();
    let cancel = AtomicBool::new(false);
    let renderer = ReferenceRenderer;

    let warmup = render_once(&renderer, &fixture, &cancel)?;
    println!("warmup: {}", warmup.timings);
    let expected_fingerprint = warmup.png_fingerprint;
    let expected_png_bytes = warmup.png_bytes;

    let mut samples = Vec::with_capacity(iterations);
    for index in 0..iterations {
        let sample = render_once(&renderer, &fixture, &cancel)?;
        if sample.png_fingerprint != expected_fingerprint || sample.png_bytes != expected_png_bytes
        {
            return Err(
                io::Error::other("final PNG output changed between identical passes").into(),
            );
        }
        println!("sample {:>2}: {}", index + 1, sample.timings);
        samples.push(sample.timings);
    }

    print_summary(&samples);
    println!(
        "output: {} ({:.2} MiB), full-stream fingerprint {expected_fingerprint:016x}",
        format_bytes(expected_png_bytes),
        bytes_to_mib(u64::try_from(expected_png_bytes)?)
    );
    print_process_memory("process before warmup", baseline_memory);
    print_process_memory("process after samples", process_memory());
    println!(
        "interpretation: synthetic final render/encode throughput only; this cannot prove 60 FPS or pointer-to-frame latency"
    );
    Ok(())
}

fn measured_iterations() -> Result<usize, Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let Some(first) = arguments.next() else {
        return Ok(DEFAULT_MEASURED_ITERATIONS);
    };
    if first == "--help" || first == "-h" {
        println!(
            "Usage: cargo run --release -p cookie-cutter-render --example synthetic_reference_profile --offline -- [MEASURED_ITERATIONS]"
        );
        println!(
            "Default measured iterations: {DEFAULT_MEASURED_ITERATIONS}; one warmup is always run."
        );
        std::process::exit(0);
    }
    if arguments.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected at most one measured-iteration argument",
        )
        .into());
    }
    let parsed = first.parse::<usize>().map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid measured-iteration count {first:?}: {error}"),
        )
    })?;
    if parsed == 0 || parsed > 100 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "measured iterations must be between 1 and 100",
        )
        .into());
    }
    Ok(parsed)
}

struct Fixture {
    captures: Vec<CapturedOutput>,
    document: EditorDocument,
    plan: ExportPlan,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let outputs = make_outputs()?;
        let captures = outputs
            .iter()
            .enumerate()
            .map(|(index, output)| synthetic_capture(index, output))
            .collect::<Result<Vec<_>, _>>()?;
        let document = representative_document()?;
        let plan = ExportPlanner::new(&Config::default().limits)
            .plan(&document.capture_regions, &outputs)?;
        Ok(Self {
            captures,
            document,
            plan,
        })
    }
}

fn make_outputs() -> Result<Vec<OutputSnapshot>, Box<dyn Error>> {
    (0..OUTPUT_COUNT)
        .map(|index| {
            OutputSnapshot::new(
                format!("synthetic-{index}"),
                Rect::from_xywh(
                    f64::from(index * OUTPUT_WIDTH),
                    0.0,
                    f64::from(OUTPUT_WIDTH),
                    f64::from(OUTPUT_HEIGHT),
                )?,
                OUTPUT_WIDTH,
                OUTPUT_HEIGHT,
                OutputTransform::Normal,
                120,
                ColorDescription::Srgb,
            )
            .map_err(Into::into)
        })
        .collect()
}

fn synthetic_capture(
    output_index: usize,
    output: &OutputSnapshot,
) -> Result<CapturedOutput, Box<dyn Error>> {
    let mut image = Image::transparent(OUTPUT_WIDTH, OUTPUT_HEIGHT)?;
    for (y, row) in image
        .as_rgba_mut()
        .chunks_exact_mut(usize::try_from(OUTPUT_WIDTH)? * 4)
        .enumerate()
    {
        let y = u32::try_from(y)?;
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let x = u32::try_from(x)?;
            let output_bias = u32::try_from(output_index)? * 53;
            pixel.copy_from_slice(&[
                ((x / 8 + output_bias) & 0xff) as u8,
                ((y / 6 + output_bias * 2) & 0xff) as u8,
                (((x + y) / 10 + output_bias * 3) & 0xff) as u8,
                255,
            ]);
        }
    }
    Ok(CapturedOutput::new(output.clone(), image)?)
}

fn representative_document() -> Result<EditorDocument, Box<dyn Error>> {
    let config = Config::default();
    let mut document = EditorDocument::from_config(&config)?;

    // The bounding canvas covers the entire three-output topology, while the
    // gaps between these regions force a real non-rectangular export mask.
    document.add_region(Rect::from_xywh(0.0, 0.0, 5_000.0, 1_440.0)?)?;
    document.add_region(Rect::from_xywh(5_120.0, 120.0, 2_000.0, 1_200.0)?)?;
    document.add_region(Rect::from_xywh(7_360.0, 260.0, 320.0, 900.0)?)?;

    add_object(
        &mut document,
        420.0,
        180.0,
        900.0,
        460.0,
        SceneObjectPayload::Rectangle(ShapeStyle {
            shape: cookie_cutter_core::config::ShapeKind::Rectangle,
            sides: 5.,
            stroke_color: color(1.0, 0.23, 0.19, 1.0),
            stroke_width: 8.0,
            fill_color: color(0.08, 0.12, 0.18, 0.28),
            corner_radius: 24.0,
        }),
    )?;
    add_object(
        &mut document,
        1_520.0,
        300.0,
        920.0,
        360.0,
        SceneObjectPayload::Arrow(ArrowObject {
            end_color: None,
            end_head_size: None,
            end_stroke_width: 12.0,
            start_head: cookie_cutter_core::config::ArrowHead::None,
            end_head: cookie_cutter_core::config::ArrowHead::Filled,
            start: Point::new(30.0, 320.0),
            end: Point::new(880.0, 30.0),
            stroke_color: color(1.0, 0.85, 0.15, 1.0),
            stroke_width: 12.0,
            head_size: 38.0,
        }),
    )?;
    add_object(
        &mut document,
        2_650.0,
        190.0,
        1_020.0,
        150.0,
        SceneObjectPayload::Text(TextObject {
            vertical_alignment: cookie_cutter_core::config::VerticalAlignment::Top,
            box_height: None,
            text: "Cookie Cutter · synthetic reference path".to_owned(),
            font_family: "sans-serif".to_owned(),
            resolved_faces: Vec::new(),
            font_size: 54.0,
            wrap_width: Some(1_000.0),
            alignment: cookie_cutter_core::TextAlignment::Left,
            weight: cookie_cutter_core::TextWeight::Normal,
            color: color(0.96, 0.98, 1.0, 1.0),
        }),
    )?;
    add_object(
        &mut document,
        3_100.0,
        760.0,
        1_100.0,
        320.0,
        SceneObjectPayload::Brush(BrushObject {
            samples: vec![
                stroke_sample(30.0, 220.0, 0.65),
                stroke_sample(260.0, 90.0, 0.82),
                stroke_sample(540.0, 250.0, 1.0),
                stroke_sample(820.0, 80.0, 0.9),
                stroke_sample(1_070.0, 210.0, 0.72),
            ],
            size: 42.0,
            hardness: 0.7,
            color: color(0.12, 0.78, 1.0, 0.88),
        }),
    )?;

    add_object(
        &mut document,
        720.0,
        790.0,
        720.0,
        420.0,
        SceneObjectPayload::Blur { radius: 10.0 },
    )?;
    add_object(
        &mut document,
        4_080.0,
        460.0,
        620.0,
        400.0,
        SceneObjectPayload::Pixelate {
            block_size: 18.0,
            phase_x: 3.0,
            phase_y: 7.0,
        },
    )?;
    add_object(
        &mut document,
        5_480.0,
        360.0,
        520.0,
        330.0,
        SceneObjectPayload::StrongBlur {
            radius: 12.0,
            seed: 0x5eec_0a11,
        },
    )?;
    add_object(
        &mut document,
        6_340.0,
        740.0,
        480.0,
        300.0,
        SceneObjectPayload::StrongPixelate {
            block_size: 16.0,
            seed: 0x51a7_0a11,
        },
    )?;
    Ok(document)
}

fn add_object(
    document: &mut EditorDocument,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    payload: SceneObjectPayload,
) -> Result<(), Box<dyn Error>> {
    let object = SceneObject::new(
        translation(x, y)?,
        Rect::from_xywh(0.0, 0.0, width, height)?,
        payload,
    )?;
    document.add_object(object)?;
    Ok(())
}

fn translation(x: f64, y: f64) -> Result<Affine<Local, GlobalLogical>, Box<dyn Error>> {
    Ok(Affine::new(1.0, 0.0, 0.0, 1.0, x, y).validate()?)
}

const fn color(red: f32, green: f32, blue: f32, alpha: f32) -> Rgba {
    Rgba {
        red,
        green,
        blue,
        alpha,
    }
}

const fn stroke_sample(x: f64, y: f64, pressure: f32) -> StrokeSample {
    StrokeSample {
        position: Point::new(x, y),
        pressure,
        opacity: 1.0,
    }
}

#[derive(Clone, Copy)]
struct Timings {
    render: Duration,
    encode: Duration,
    total: Duration,
}

impl std::fmt::Display for Timings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "render {:>9.3} ms | PNG {:>9.3} ms | total {:>9.3} ms",
            duration_ms(self.render),
            duration_ms(self.encode),
            duration_ms(self.total)
        )
    }
}

struct Sample {
    timings: Timings,
    png_bytes: usize,
    png_fingerprint: u64,
}

fn render_once(
    renderer: &ReferenceRenderer,
    fixture: &Fixture,
    cancel: &AtomicBool,
) -> Result<Sample, Box<dyn Error>> {
    let total_started = Instant::now();
    let render_started = Instant::now();
    let image = black_box(renderer.render_cancellable(
        &fixture.plan,
        &fixture.captures,
        &fixture.document,
        cancel,
    )?);
    let render = render_started.elapsed();

    let encode_started = Instant::now();
    let png = black_box(encode_png_cancellable(&image, cancel)?);
    let encode = encode_started.elapsed();
    let total = total_started.elapsed();
    let png_fingerprint = full_stream_fingerprint(&png);
    let png_bytes = png.len();
    drop(png);
    drop(image);

    Ok(Sample {
        timings: Timings {
            render,
            encode,
            total,
        },
        png_bytes,
        png_fingerprint,
    })
}

fn full_stream_fingerprint(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash ^ u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

fn print_fixture(fixture: &Fixture, setup_elapsed: Duration) {
    let capture_payload = fixture
        .captures
        .iter()
        .map(|capture| capture.image.as_rgba().len())
        .sum::<usize>();
    let capture_allocation = fixture
        .captures
        .iter()
        .map(|capture| capture.image.allocation_bytes())
        .sum::<usize>();
    println!(
        "fixture: {}x{} export, {} mask regions, {} scene objects, {:.3} ms setup",
        fixture.plan.width,
        fixture.plan.height,
        fixture.plan.clipped_regions_gls.len(),
        fixture.document.scene_objects.len(),
        duration_ms(setup_elapsed)
    );
    println!(
        "memory estimate: captures {:.2} MiB payload / {:.2} MiB retained allocation; mask {:.2} MiB; final RGBA {:.2} MiB; PNG {:.2} MiB; conservative peak image memory {:.2} MiB",
        bytes_to_mib(u64::try_from(capture_payload).unwrap_or(u64::MAX)),
        bytes_to_mib(u64::try_from(capture_allocation).unwrap_or(u64::MAX)),
        bytes_to_mib(u64::try_from(fixture.plan.mask.allocation_bytes()).unwrap_or(u64::MAX)),
        bytes_to_mib(fixture.plan.estimated_rgba_bytes),
        bytes_to_mib(fixture.plan.estimated_png_bytes),
        bytes_to_mib(fixture.plan.estimated_peak_image_memory_bytes)
    );
}

fn print_summary(samples: &[Timings]) {
    let render = samples
        .iter()
        .map(|sample| sample.render)
        .collect::<Vec<_>>();
    let encode = samples
        .iter()
        .map(|sample| sample.encode)
        .collect::<Vec<_>>();
    let total = samples
        .iter()
        .map(|sample| sample.total)
        .collect::<Vec<_>>();
    println!("summary (measured passes only):");
    println!(
        "  render median {:>9.3} ms | p95 {:>9.3} ms",
        duration_ms(median(&render)),
        duration_ms(p95(&render))
    );
    println!(
        "  PNG    median {:>9.3} ms | p95 {:>9.3} ms",
        duration_ms(median(&encode)),
        duration_ms(p95(&encode))
    );
    println!(
        "  total  median {:>9.3} ms | p95 {:>9.3} ms",
        duration_ms(median(&total)),
        duration_ms(p95(&total))
    );
}

fn median(values: &[Duration]) -> Duration {
    let mut nanoseconds = values.iter().map(Duration::as_nanos).collect::<Vec<_>>();
    nanoseconds.sort_unstable();
    let middle = nanoseconds.len() / 2;
    let value = if nanoseconds.len() % 2 == 0 {
        nanoseconds[middle - 1].saturating_add(nanoseconds[middle]) / 2
    } else {
        nanoseconds[middle]
    };
    duration_from_nanos(value)
}

fn p95(values: &[Duration]) -> Duration {
    let mut nanoseconds = values.iter().map(Duration::as_nanos).collect::<Vec<_>>();
    nanoseconds.sort_unstable();
    let rank = nanoseconds.len().saturating_mul(95).div_ceil(100);
    duration_from_nanos(nanoseconds[rank.saturating_sub(1)])
}

fn duration_from_nanos(nanoseconds: u128) -> Duration {
    Duration::from_nanos(u64::try_from(nanoseconds).unwrap_or(u64::MAX))
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

const fn bytes_to_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn format_bytes(bytes: usize) -> String {
    let mut value = bytes.to_string();
    let mut index = value.len();
    while index > 3 {
        index -= 3;
        value.insert(index, ',');
    }
    format!("{value} bytes")
}

#[derive(Clone, Copy)]
struct ProcessMemory {
    resident_kib: Option<u64>,
    high_water_kib: Option<u64>,
}

fn process_memory() -> ProcessMemory {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return ProcessMemory {
            resident_kib: None,
            high_water_kib: None,
        };
    };
    ProcessMemory {
        resident_kib: status_value_kib(&status, "VmRSS:"),
        high_water_kib: status_value_kib(&status, "VmHWM:"),
    }
}

fn status_value_kib(status: &str, label: &str) -> Option<u64> {
    status
        .lines()
        .find(|line| line.starts_with(label))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn print_process_memory(label: &str, memory: ProcessMemory) {
    match (memory.resident_kib, memory.high_water_kib) {
        (Some(resident), Some(high_water)) => println!(
            "{label}: VmRSS {:.2} MiB, VmHWM {:.2} MiB (observed whole process, not an allocation attribution)",
            bytes_to_mib(resident.saturating_mul(1024)),
            bytes_to_mib(high_water.saturating_mul(1024))
        ),
        _ => println!("{label}: /proc memory counters unavailable"),
    }
}
