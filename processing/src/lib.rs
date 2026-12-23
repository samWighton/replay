//! Reference processing functions. No scheduling, device or storage ownership.
#![forbid(unsafe_code)]

use anyhow::{Result, ensure};

pub mod bands;
pub mod clf;
pub mod proxy;
pub mod rgb;
pub mod v210;

pub type Rgb = [f32; 3];
const POINTS: usize = 33 * 33 * 33;
const POINTS65: usize = 65 * 65 * 65;

/// CLF order: blue changes fastest. Samples are normalized code values,
/// not display-linear light. Preserve extended output until final clipping.
pub struct Cube {
    samples: Box<[Rgb]>,
    edge: u8,
}

impl Cube {
    pub fn new(samples: Box<[Rgb]>) -> Result<Self> {
        let edge = match samples.len() {
            POINTS => 33,
            POINTS65 => 65,
            _ => anyhow::bail!("expected 33³ or 65³ RGB samples"),
        };
        ensure!(
            samples.iter().flatten().all(|x| x.is_finite()),
            "non-finite LUT value"
        );
        Ok(Self { samples, edge })
    }

    /// Tetrahedral interpolation along the three largest-to-smallest
    /// fractional coordinates. At 1.0 use the last cell, fraction 1.
    #[inline(always)]
    pub fn apply(&self, rgb: Rgb) -> Rgb {
        let mut fraction = rgb;
        let low = std::array::from_fn(|i| self.coordinate(&mut fraction[i]));
        self.interpolate(low, fraction)
    }

    #[inline(always)]
    fn coordinate(&self, x: &mut f32) -> u8 {
        let p = x.clamp(0., 1.) * f32::from(self.edge - 1);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let low = (p as u8).min(self.edge - 2);
        *x = p - f32::from(low);
        low
    }

    fn apply_batch<const N: usize>(&self, pixels: &mut [Rgb; N]) {
        // Contiguous coordinates can be calculated independently of the
        // irregular vertex loads. Reuse the pixel buffer for fractions.
        let mut lows = [[0; 3]; N];
        for (x, low) in pixels
            .as_flattened_mut()
            .iter_mut()
            .zip(lows.as_flattened_mut())
        {
            *low = self.coordinate(x);
        }
        for (pixel, low) in pixels.iter_mut().zip(&lows) {
            *pixel = self.interpolate(*low, *pixel);
        }
    }

    #[inline(always)]
    fn interpolate(&self, low: [u8; 3], [rf, gf, bf]: Rgb) -> Rgb {
        let edge = usize::from(self.edge);
        let [ri, gi, bi] = low.map(usize::from);
        let base = (ri * edge + gi) * edge + bi;
        // The endpoints are opposite corners. The two interior
        // vertices are one step from each end, along the largest
        // and smallest fractional axes. Keep ties in RGB order.
        let red = edge * edge;
        let largest = if rf < gf { edge } else { red };
        let smallest = if rf < gf { red } else { edge };
        let hi = if rf < gf { gf } else { rf };
        let lo = if rf < gf { rf } else { gf };
        let x = if hi < bf { 1 } else { largest };
        let z = if lo < bf { smallest } else { 1 };
        let a = if hi < bf { bf } else { hi };
        let c = if lo < bf { lo } else { bf };
        let b = if lo < bf {
            if hi < bf { hi } else { bf }
        } else {
            lo
        };
        let high = base + edge * edge + edge + 1;
        let [p, q, r, s] = [base, base + x, high - z, high].map(|i| self.samples[i]);
        std::array::from_fn(|i| (1. - a) * p[i] + (a - b) * q[i] + (b - c) * r[i] + c * s[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tetrahedral_path_matches_ordered_walk_at_both_grid_sizes() {
        let mut seed = 789u32;
        let mut sample = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / 8_388_608. - 0.5
        };
        for edge in [33usize, 65] {
            let points: Vec<Rgb> = (0..edge.pow(3))
                .map(|_| std::array::from_fn(|_| sample()))
                .collect();
            let cube = Cube::new(points.clone().into()).unwrap();
            let mut batch = [[0.; 3]; 64];
            let mut expected = [[0; 3]; 64];
            for n in 0..4096 {
                let mut rgb = [sample(), sample(), sample()];
                match n % 8 {
                    0 => rgb[0] = rgb[1],
                    1 => rgb[2] = rgb[0],
                    2 => rgb[1] = rgb[2],
                    3 => rgb = [rgb[0]; 3],
                    _ => (),
                }
                let mut corner = 0;
                let mut axes = [(0., edge * edge), (0., edge), (0., 1)];
                for ((fraction, stride), v) in axes.iter_mut().zip(rgb) {
                    let pos = v.clamp(0., 1.) * (edge - 1) as f32;
                    let lo = pos.floor().min((edge - 2) as f32);
                    *fraction = pos - lo;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let index = lo as usize;
                    corner += index * *stride;
                }
                axes.sort_by(|a, b| b.0.total_cmp(&a.0));
                let mut result = points[corner].map(|x| x * (1. - axes[0].0));
                for (i, (fraction, stride)) in axes.into_iter().enumerate() {
                    corner += stride;
                    let weight = fraction - axes.get(i + 1).map_or(0., |a| a.0);
                    for (out, v) in result.iter_mut().zip(points[corner]) {
                        *out += weight * v;
                    }
                }
                assert_eq!(cube.apply(rgb).map(f32::to_bits), result.map(f32::to_bits));
                let slot = n % batch.len();
                batch[slot] = rgb;
                expected[slot] = result.map(f32::to_bits);
                if slot + 1 == batch.len() {
                    cube.apply_batch(&mut batch);
                    assert_eq!(batch.map(|rgb| rgb.map(f32::to_bits)), expected);
                }
            }
        }
    }

    #[test]
    fn tetrahedra_preserve_cross_channel_order_edges_and_extended_values() {
        // min(r,g,b) is piecewise linear in each tetrahedron, but not
        // trilinear. Rotate the other two channels to reveal stride swaps.
        let mut points = Vec::with_capacity(POINTS);
        for r in 0..=32u8 {
            for g in 0..=32u8 {
                for b in 0..=32u8 {
                    points.push([
                        f32::from(b) / 16.,
                        f32::from(r) / 32. - 0.5,
                        f32::from(r.min(g).min(b)) / 32.,
                    ]);
                }
            }
        }
        let cube = Cube::new(points.into()).unwrap();
        for [r, g, b] in [
            [1., 2., 3.],
            [1., 3., 2.],
            [2., 1., 3.],
            [2., 3., 1.],
            [3., 1., 2.],
            [3., 2., 1.],
        ] {
            assert_eq!(
                cube.apply([r / 128., g / 128., b / 128.]),
                [b / 64., r / 128. - 0.5, 1. / 128.]
            );
        }
        assert_eq!(cube.apply([1., 1., 1.]), [2., 0.5, 1.]);
        assert_eq!(cube.apply([-1., 0.5, 2.]), [2., -0.5, 0.]);
    }
}
