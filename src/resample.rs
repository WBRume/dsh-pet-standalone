//! Pre-multiplied BGRA area resampling for the layered pet window.
//! Build the two filters only when the clip size, DPI or window size changes.

#[derive(Default)]
struct Axis {
    input: usize,
    spans: Vec<Span>,
    weights: Vec<u16>,
}

struct Span {
    first: usize,
    offset: usize,
    count: usize,
}

impl Axis {
    fn prepare(&mut self, input: usize, output: usize) {
        if self.input == input && self.spans.len() == output {
            return;
        }
        self.input = input;
        self.spans.clear();
        self.weights.clear();
        for i in 0..output {
            // In units of 1/output source pixels the interval boundaries are integers.
            // Round cumulative coverage so every span sums to exactly 256, even at
            // fractional DPI. No rounding of colors until both axes are processed.
            let left = i * input;
            let right = left + input;
            let first = left / output;
            let offset = self.weights.len();
            let mut prev = 0;
            for x in first..right.div_ceil(output) {
                let covered = ((x + 1) * output).min(right) - left;
                let cumulative = ((covered * 256 + input / 2) / input) as u16;
                self.weights.push(cumulative - prev);
                prev = cumulative;
            }
            self.spans.push(Span {
                first,
                offset,
                count: self.weights.len() - offset,
            });
        }
    }

    fn weights(&self, span: &Span) -> &[u16] {
        &self.weights[span.offset..span.offset + span.count]
    }
}

#[derive(Default)]
pub struct Scaler {
    x: Axis,
    y: Axis,
    row: Vec<[u16; 4]>,
    luma: Vec<u8>,
}

impl Scaler {
    /// The top padding is transparent and virtual, so it needs no full-frame buffer.
    /// Colors and alpha use identical weights. Mirror after filtering so the two
    /// directions are exact reflections, including the hit mask.
    #[allow(clippy::too_many_arguments)]
    pub fn scale(
        &mut self,
        src: &[u8],
        sw: usize,
        sh: usize,
        pad: usize,
        dst: &mut [u8],
        alpha: &mut [u8],
        dw: usize,
        dh: usize,
        mirror: bool,
        alpha_threshold: u8,
    ) -> Option<(usize, usize, usize, usize)> {
        if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
            return None;
        }
        self.x.prepare(sw, dw);
        self.y.prepare(sh + pad, dh);
        self.row.resize(sw, [0; 4]);
        let mut left = dw;
        let mut top = dh;
        let mut right = 0;
        let mut bottom = 0;
        dst.fill(0);
        alpha.fill(0);
        // Ease off at very small sizes to keep narrow strokes from breaking up.
        // Fade to zero as the window approaches the original video resolution.
        let strength = (96 + dw * 448 / sw)
            .min(192)
            .min(sw.saturating_sub(dw) * 192 / dw) as i32;
        self.luma.resize(dw * dh, 0);
        self.luma.fill(0);
        for (y, span) in self.y.spans.iter().enumerate() {
            let out = &mut dst[y * dw * 4..(y + 1) * dw * 4];
            let mask = &mut alpha[y * dw..(y + 1) * dw];
            self.row.fill([0; 4]);
            // Contiguous vertical pass. Each channel is at most 255 * 256.
            for (dy, &wy) in self.y.weights(span).iter().enumerate() {
                let Some(sy) = (span.first + dy).checked_sub(pad) else {
                    continue;
                };
                let input = &src[sy * sw * 4..(sy + 1) * sw * 4];
                for (sum, &value) in self.row.as_flattened_mut().iter_mut().zip(input) {
                    *sum += value as u16 * wy;
                }
            }
            // The transparent margins often cover most of a frame. Only filter
            // spans that intersect a nonzero pixel, including fractional edges.
            let Some(start) = self.row.iter().position(|p| p[3] != 0) else {
                continue;
            };
            let end = self.row.iter().rposition(|p| p[3] != 0).unwrap();
            let lo = self.x.spans.partition_point(|s| s.first + s.count <= start);
            let hi = self.x.spans.partition_point(|s| s.first <= end);
            for x in lo..hi {
                let span = &self.x.spans[x];
                let mut sum = [0u32; 4];
                let pixels = &self.row[span.first..span.first + span.count];
                for (pixel, &wx) in pixels.iter().zip(self.x.weights(span)) {
                    for c in 0..4 {
                        sum[c] += pixel[c] as u32 * wx as u32;
                    }
                }
                let dx = if mirror { dw - 1 - x } else { x };
                let bgra = sum.map(|channel| ((channel + 32768) >> 16) as u8);
                out[4 * dx..4 * dx + 4].copy_from_slice(&bgra);
                mask[dx] = bgra[3];
                self.luma[y * dw + dx] =
                    ((bgra[0] as u16 + 2 * bgra[1] as u16 + bgra[2] as u16 + 2) >> 2) as u8;
                if bgra[3] >= alpha_threshold {
                    left = left.min(dx);
                    top = top.min(y);
                    right = right.max(dx + 1);
                    bottom = y + 1;
                }
            }
        }
        let bounds = (left < right && top < bottom).then_some((left, top, right, bottom));
        if let Some(rect) = bounds {
            if strength > 0 {
                sharpen(dst, alpha, &self.luma, dw, rect, strength);
            }
        }
        bounds
    }
}

// Sharpen luminance, keeping the area-filtered opacity and hit mask unchanged.
// The cross products compare straight colors without dividing by tiny alpha:
// a fully transparent neighbor contributes zero, irrespective of the desktop.
fn sharpen(
    dst: &mut [u8],
    alpha: &[u8],
    luma: &[u8],
    width: usize,
    bounds: (usize, usize, usize, usize),
    strength: i32,
) {
    let (left, top, right, bottom) = bounds;
    let height = luma.len() / width;
    for y in top.max(1)..bottom.min(height - 1) {
        for x in left.max(1)..right.min(width - 1) {
            let i = y * width + x;
            let a = alpha[i] as i32;
            if a < 32 {
                continue;
            }
            let cross = |plane: &[u8]| {
                plane[i - 1] as i32
                    + plane[i + 1] as i32
                    + plane[i - width] as i32
                    + plane[i + width] as i32
            };
            let diff = luma[i] as i32 * cross(alpha) - a * cross(luma);
            // Ignore one level of rounding noise. Limit bright halos more
            // tightly than dark strokes, fading both limits with coverage.
            let amount = ((diff.abs() - 1024) * strength + 131072) >> 18;
            if amount <= 0 {
                continue;
            }
            let pixel = &mut dst[4 * i..4 * i + 3];
            let delta = if diff < 0 {
                -amount
                    .min((a * 26 + 127) >> 8)
                    .min(pixel[0].min(pixel[1]).min(pixel[2]) as i32)
            } else {
                amount
                    .min((a * 16 + 127) >> 8)
                    .min(a - pixel[0].max(pixel[1]).max(pixel[2]) as i32)
            };
            for c in pixel {
                *c = (*c as i32 + delta) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharpening_improves_line_contrast_without_changing_opacity() {
        // A thin dark stroke flanked by two transparent margins.
        let line = [
            [0, 0, 0, 0],
            [150, 160, 170, 255],
            [80, 90, 100, 255],
            [150, 160, 170, 255],
            [0, 0, 0, 0],
        ];
        let row: Vec<u8> = line.iter().flat_map(|p| p.repeat(2)).collect();
        let src = row.repeat(6);
        let (mut out, mut mask) = ([0u8; 60], [0u8; 15]);
        let mut scaler = Scaler::default();
        let bounds = scaler.scale(&src, 10, 6, 0, &mut out, &mut mask, 5, 3, false, 32);
        assert_eq!(bounds, Some((1, 0, 4, 3)));
        assert!(out[7 * 4 + 1] < 90);
        assert!(out[6 * 4 + 1] > 160);
        for (i, p) in out.chunks_exact(4).enumerate() {
            assert_eq!(p[3], line[i % 5][3]);
            assert_eq!(mask[i], p[3]);
            assert!(p[..3].iter().all(|&v| v <= p[3]));
            assert_eq!(p[1] - p[0], line[i % 5][1] - line[i % 5][0]);
        }
        // Native-size content must remain bit-exact.
        let original = line.as_flattened().repeat(3);
        scaler.scale(&original, 5, 3, 0, &mut out, &mut mask, 5, 3, false, 32);
        assert_eq!(out.as_slice(), original);
    }

    #[test]
    fn constant_color_at_a_transparent_boundary_has_no_halo() {
        let mut pixels = Vec::new();
        let mut alpha = Vec::new();
        let mut luma = Vec::new();
        for a in [0u8, 64, 128, 192, 128, 0, 0, 255, 0] {
            pixels.extend_from_slice(&[a / 2, a / 2, a / 2, a]);
            alpha.push(a);
            luma.push(a / 2);
        }
        let before = pixels.clone();
        sharpen(&mut pixels, &alpha, &luma, 3, (0, 0, 3, 3), 192);
        assert_eq!(pixels, before);
    }

    #[test]
    fn thin_edge_contributes_color_and_alpha_together() {
        let mut src = [0; 4 * 4 * 4];
        for row in src.chunks_exact_mut(16) {
            row[12..].copy_from_slice(&[240, 64, 4, 255]);
        }
        let (mut out, mut mask) = ([0; 4], [0; 1]);
        let bounds = Scaler::default().scale(&src, 4, 4, 0, &mut out, &mut mask, 1, 1, false, 32);
        assert_eq!(out, [60, 16, 1, 64]);
        assert_eq!(mask, [64]);
        assert_eq!(bounds, Some((0, 0, 1, 1)));
    }

    #[test]
    fn fractional_scale_preserves_coverage_padding_and_mirrored_hits() {
        let mut sc = Scaler::default();
        let src = [0, 0, 0, 0, 0, 0, 0, 0, 32, 96, 224, 255];
        let (mut out, mut mask) = ([0; 16], [0; 4]);
        for mirror in [false, true] {
            let bounds = sc.scale(&src, 3, 1, 1, &mut out, &mut mask, 2, 2, mirror, 32);
            let x = usize::from(!mirror);
            assert_eq!(bounds, Some((x, 1, x + 1, 2)));
            assert_eq!(mask[2 + x], 170);
            assert_eq!(mask[3 - x], 0);
            assert_eq!(&out[..8], &[0; 8]);
            assert_eq!(out[4 * (2 + x) + 3], mask[2 + x]);
        }
        assert_eq!(
            sc.scale(&[0; 12], 3, 1, 1, &mut out, &mut mask, 2, 2, false, 32),
            None
        );
        assert_eq!(out, [0; 16]);
        assert_eq!(mask, [0; 4]);
    }

    #[test]
    fn changing_dpi_or_clip_size_preserves_uniform_pixels() {
        let mut sc = Scaler::default();
        for (sw, sh, dw, dh) in [
            (37, 29, 9, 7),
            (37, 29, 13, 8),
            (13, 8, 13, 8),
            (7, 5, 13, 8),
        ] {
            let src = [17, 47, 127, 255].repeat(sw * sh);
            let mut out = vec![0; dw * dh * 4];
            let mut mask = vec![0; dw * dh];
            let bounds = sc.scale(&src, sw, sh, 0, &mut out, &mut mask, dw, dh, false, 32);
            assert_eq!(bounds, Some((0, 0, dw, dh)));
            assert_eq!(out, [17, 47, 127, 255].repeat(dw * dh));
            assert!(mask.iter().all(|&v| v == 255));
        }
    }
}
