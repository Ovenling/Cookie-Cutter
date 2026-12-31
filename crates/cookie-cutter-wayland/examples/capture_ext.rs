use std::{error::Error, io};

use cookie_cutter_wayland::{CaptureOptions, WaylandDiscovery};

fn main() -> Result<(), Box<dyn Error>> {
    let mut discovery = WaylandDiscovery::connect_to_env()?;
    let snapshot = discovery.snapshot();
    eprintln!(
        "capturing {} output(s) at topology generation {} with ext-image-copy",
        snapshot.outputs.len(),
        snapshot.generation
    );
    let repetitions = std::env::args()
        .nth(1)
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(1);
    if !(1..=100).contains(&repetitions) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "optional capture count must be between 1 and 100",
        )
        .into());
    }

    for capture_number in 1..=repetitions {
        let transaction = discovery.capture_all_outputs_ext(CaptureOptions::default())?;
        println!(
            "capture {capture_number}/{repetitions}: {} output(s), generation {}, presentation skew {:?}",
            transaction.frames.len(),
            transaction.topology_generation,
            transaction.presentation_skew()
        );
        for frame in transaction.frames {
            println!(
                "[{}] output={} name={} {}x{} stride={} format=0x{:08x} bytes={} buffer_transform={:?} damage_rects={} timestamp={}.{:09}",
                frame.transaction_index,
                frame.output.registry_name,
                frame.output.name.as_deref().unwrap_or("<unnamed>"),
                frame.layout.width,
                frame.layout.height,
                frame.layout.stride,
                frame.layout.format.code(),
                frame.bytes.len(),
                frame.buffer_transform,
                frame.damage.len(),
                frame.presentation_timestamp.seconds,
                frame.presentation_timestamp.nanoseconds,
            );
        }
    }
    Ok(())
}
