//! Real QR pixels for the private-compositor acceptance test; no user capture.
use std::{error::Error, path::PathBuf};
fn main() -> Result<(), Box<dyn Error>> {
    let directory = PathBuf::from(std::env::args().nth(1).ok_or("directory required")?);
    let scale: f64 = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "1.25".into())
        .parse()?;
    let width = (1280. * scale).round() as usize;
    let height = (720. * scale).round() as usize;
    let mut pixels = [40, 80, 120, 255_u8].repeat(width * height);
    for (left, text) in [
        (220., "https://example.com/menu"),
        (850., "Hello, QR! Привет"),
    ] {
        let code = qrcode::QrCode::new(text)?;
        let cell = (6. * scale).round() as usize;
        let side = (code.width() + 8) * cell;
        let x = (left * scale).round() as usize;
        let y = (300. * scale).round() as usize;
        for v in 0..side {
            for u in 0..side {
                let dark = u / cell >= 4
                    && v / cell >= 4
                    && u / cell < code.width() + 4
                    && v / cell < code.width() + 4
                    && code[(u / cell - 4, v / cell - 4)] == qrcode::Color::Dark;
                let rgb = if dark {
                    [0, 0, 0, 255]
                } else {
                    [255, 255, 255, 255]
                };
                pixels[((y + v) * width + x + u) * 4..((y + v) * width + x + u) * 4 + 4]
                    .copy_from_slice(&rgb);
            }
        }
    }
    std::fs::create_dir_all(&directory)?;
    std::fs::write(directory.join("qr-source.rgba"), pixels)?;
    Ok(())
}
