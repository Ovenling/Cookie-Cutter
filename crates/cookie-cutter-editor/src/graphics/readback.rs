//! Raw bottom-up premultiplied GL pixels, converted while placing an export tile.
use crate::Result;

pub struct Readback {
    pixels: Vec<u8>,
    size: [u32; 2],
}

fn byte_len(size: [u32; 2]) -> Result<usize> {
    if size.contains(&0) {
        return Err("empty readback dimensions".into());
    }
    (size[0] as usize)
        .checked_mul(size[1] as usize)
        .and_then(|length| length.checked_mul(4))
        .ok_or_else(|| "readback dimensions overflow".into())
}

impl Readback {
    pub(super) fn new(pixels: Vec<u8>, size: [u32; 2]) -> Result<Self> {
        if pixels.len() != byte_len(size)? {
            return Err("invalid readback length".into());
        }
        Ok(Self { pixels, size })
    }

    pub fn copy_to(&self, destination: &mut [u8], size: [u32; 2], origin: [u32; 2]) -> Result<()> {
        // Check the entire destination before writing any pixel.
        if destination.len() != byte_len(size)?
            || origin[0]
                .checked_add(self.size[0])
                .is_none_or(|end| end > size[0])
            || origin[1]
                .checked_add(self.size[1])
                .is_none_or(|end| end > size[1])
        {
            return Err("readback does not fit export".into());
        }
        let row = self.size[0] as usize * 4;
        for (y, source) in self.pixels.chunks_exact(row).rev().enumerate() {
            let start = ((origin[1] as usize + y) * size[0] as usize + origin[0] as usize) * 4;
            for (pixel, output) in source
                .chunks_exact(4)
                .zip(destination[start..start + row].chunks_exact_mut(4))
            {
                let alpha = u32::from(pixel[3]);
                match alpha {
                    0 => output.fill(0),
                    255 => output.copy_from_slice(pixel),
                    _ => {
                        for (channel, value) in output[..3].iter_mut().zip(&pixel[..3]) {
                            *channel =
                                ((u32::from(*value) * 255 + alpha / 2) / alpha).min(255) as u8;
                        }
                        output[3] = pixel[3];
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottom_up_premultiplied_tiles_are_placed_as_straight_rgba() {
        let pixels = vec![
            10, 20, 30, 255, 200, 20, 5, 0, 64, 32, 0, 128, 7, 11, 13, 255, 1, 1, 1, 1, 200, 75,
            25, 100,
        ];
        let tile = Readback::new(pixels, [2, 3]).unwrap();
        let mut actual = vec![77; 5 * 5 * 4];
        tile.copy_to(&mut actual, [5, 5], [1, 1]).unwrap();
        let mut expected = vec![77; 5 * 5 * 4];
        for (y, row) in [
            [255, 255, 255, 1, 255, 191, 64, 100],
            [128, 64, 0, 128, 7, 11, 13, 255],
            [10, 20, 30, 255, 0, 0, 0, 0],
        ]
        .iter()
        .enumerate()
        {
            let start = ((y + 1) * 5 + 1) * 4;
            expected[start..start + 8].copy_from_slice(row);
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn all_channel_alpha_pairs_match_the_original_conversion() {
        let mut pixels = Vec::new();
        for alpha in 0_u8..=255 {
            for channel in 0_u8..=255 {
                pixels.extend_from_slice(&[
                    channel,
                    channel.wrapping_mul(17),
                    255 - channel,
                    alpha,
                ]);
            }
        }
        let mut expected = pixels.clone();
        // Frozen original graphics.rs flip followed by unpremultiplication.
        let row = 256 * 4;
        for y in 0..256 / 2 {
            let opposite = 256 - 1 - y;
            let (before, after) = expected.split_at_mut(opposite * row);
            before[y * row..y * row + row].swap_with_slice(&mut after[..row]);
        }
        for pixel in expected.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha > 0 && alpha < 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
            if alpha == 0 {
                pixel[..3].fill(0);
            }
        }
        let tile = Readback::new(pixels, [256, 256]).unwrap();
        let mut actual = vec![0; expected.len()];
        tile.copy_to(&mut actual, [256, 256], [0, 0]).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn invalid_lengths_and_placements_fail_before_writing() {
        assert!(Readback::new(vec![0; 15], [2, 2]).is_err());
        assert!(Readback::new(vec![], [0, 2]).is_err());
        assert!(Readback::new(vec![], [u32::MAX, u32::MAX]).is_err());
        let tile = Readback::new(vec![0; 2 * 3 * 4], [2, 3]).unwrap();
        for (size, origin) in [
            ([5, 5], [4, 1]),
            ([5, 5], [1, 3]),
            ([5, 5], [u32::MAX, 0]),
            ([5, 4], [1, 1]),
            ([0, 0], [0, 0]),
            ([u32::MAX, u32::MAX], [0, 0]),
        ] {
            let mut destination = vec![77; 5 * 5 * 4];
            assert!(tile.copy_to(&mut destination, size, origin).is_err());
            assert_eq!(destination, vec![77; 5 * 5 * 4]);
        }
    }
}
