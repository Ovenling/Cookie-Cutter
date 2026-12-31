//! A compact Gaussian approximation for the two ordinary screenshot blurs.
//! Three centered boxes have a bell-shaped convolution. Their combined
//! support is exactly the configured radius, including on cropped tiles.
use crate::{Image, RenderError, pipeline::PixelBounds, reference::RenderCancellation};

#[derive(Clone, Copy, Debug)]
pub struct BlurKernel {
    a: usize,
    b: usize,
    divisor: i64,
}
impl BlurKernel {
    /// # Errors
    /// Reject footprints too large for bounded accumulation.
    pub fn new(radius: u32) -> Result<Self, RenderError> {
        if radius > 131_072 {
            return Err(RenderError::EffectFootprint);
        }
        // Two widths are identical, the other differs by at most one.
        let sum = 2 * radius + 3;
        let a = (sum + 1) / 3;
        let b = sum - 2 * a;
        Ok(Self {
            a: a as usize,
            b: b as usize,
            divisor: i64::from(a) * i64::from(a) * i64::from(b),
        })
    }

    /// Integer taps for the Windows compute shader, from left to right.
    #[must_use]
    pub fn weights(self) -> Vec<u64> {
        let mut taps = vec![1_u64];
        for width in [self.a, self.a, self.b] {
            let mut sum = 0;
            taps = (0..taps.len() + width - 1)
                .map(|i| {
                    sum += taps.get(i).copied().unwrap_or(0);
                    if i >= width {
                        sum -= taps[i - width];
                    }
                    sum
                })
                .collect();
        }
        taps
    }

    /// Read a premultiplied line with a radius-wide halo at each end.
    /// The product of three moving sums has numerator
    /// (1-z^a)^2 (1-z^b). Integrating its six taps three times avoids
    /// rounding between stages and needs no intermediate frame buffers.
    // Positive weights sum to divisor, so a weighted byte remains in 0..=255.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    #[inline]
    pub fn line(
        self,
        count: usize,
        read: impl Fn(usize) -> [u8; 4],
        mut write: impl FnMut(usize, [u8; 4]),
    ) {
        let Self { a, b, divisor } = self;
        let halo = 2 * a + b - 3;
        let mut d2 = [0_i64; 4];
        let mut d1 = d2;
        let mut sum = d2;
        for i in 0..count + halo {
            let tap = |delay| i.checked_sub(delay).map_or([0; 4], &read).map(i64::from);
            let (now, once, twice, delayed, both, last) = (
                tap(0),
                tap(a),
                tap(2 * a),
                tap(b),
                tap(a + b),
                tap(2 * a + b),
            );
            for c in 0..4 {
                d2[c] += now[c] - 2 * once[c] + twice[c] - delayed[c] + 2 * both[c] - last[c];
                d1[c] += d2[c];
                sum[c] += d1[c];
            }
            if i >= halo {
                write(i - halo, sum.map(|v| ((v + divisor / 2) / divisor) as u8));
            }
        }
    }
}

pub(crate) fn region(
    source: &Image,
    radius: u32,
    bounds: PixelBounds,
    cancel: &RenderCancellation<'_>,
) -> Result<Image, RenderError> {
    let kernel = BlurKernel::new(radius)?;
    let top = bounds.min_y.saturating_sub(radius);
    let bottom = bounds.max_y.saturating_add(radius).min(source.height());
    let w = bounds.max_x - bounds.min_x;
    let h = bounds.max_y - bounds.min_y;
    let mut temp = Image::transparent(w, bottom - top)?;
    let stride = w as usize;
    let r = radius as usize;
    let pixels = source.as_rgba().as_chunks::<4>().0;
    let rows = temp.as_rgba_mut().as_chunks_mut::<4>().0;
    for (y, row) in (top..bottom).zip(rows.chunks_exact_mut(stride)) {
        cancel.checkpoint()?;
        let start = y as usize * source.width() as usize;
        let input = &pixels[start..start + source.width() as usize];
        kernel.line(
            stride,
            |i| {
                let x = (bounds.min_x as usize + i).wrapping_sub(r);
                let Some(&[red, green, blue, alpha]) = input.get(x) else {
                    return [0; 4];
                };
                #[allow(clippy::cast_possible_truncation)] // Product of two bytes divided by 255.
                let premul = |v| ((u16::from(v) * u16::from(alpha) + 127) / 255) as u8;
                [premul(red), premul(green), premul(blue), alpha]
            },
            |x, p| row[x] = p,
        );
    }
    let mut result = Image::transparent(w, h)?;
    let output = result.as_rgba_mut().as_chunks_mut::<4>().0;
    let skip = r - (bounds.min_y - top) as usize;
    for x in 0..stride {
        cancel.checkpoint()?;
        kernel.line(
            h as usize,
            |i| {
                let y = i.wrapping_sub(skip);
                if y < (bottom - top) as usize {
                    rows[y * stride + x]
                } else {
                    [0; 4]
                }
            },
            |y, [red, green, blue, a]| {
                if a != 0 {
                    let channel = |v| super::effects::unpremultiply(v, a);
                    output[y * stride + x] = [channel(red), channel(green), channel(blue), a];
                }
            },
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rolling_sums_match_shader_weights_and_preserve_flat_fields() {
        for radius in [0, 1, 2, 3, 4, 5, 6, 7, 12, 63, 64, 128, 512, 1024] {
            let kernel = BlurKernel::new(radius).unwrap();
            let taps = kernel.weights();
            assert_eq!(taps.len(), 2 * radius as usize + 1);
            assert!(taps.iter().eq(taps.iter().rev()));
            let input = |i: usize| [u8::try_from(i % 251).unwrap(), 77, 0, 255];
            let total = taps.iter().sum::<u64>();
            kernel.line(100, input, |i, p| {
                let weighted = taps
                    .iter()
                    .enumerate()
                    .map(|(j, w)| w * u64::from(input(i + j)[0]))
                    .sum::<u64>();
                assert_eq!(
                    p,
                    [
                        u8::try_from((weighted + total / 2) / total).unwrap(),
                        77,
                        0,
                        255
                    ]
                );
            });
        }
    }
}
