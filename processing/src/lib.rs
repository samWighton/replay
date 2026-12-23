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
    pub fn apply(&self, rgb: Rgb) -> Rgb {
        let mut base = 0;
        let edge = usize::from(self.edge);
        let mut axes = [(0.0, edge * edge), (0.0, edge), (0.0, 1)];
        for ((fraction, stride), x) in axes.iter_mut().zip(rgb) {
            let p = x.clamp(0., 1.) * f32::from(self.edge - 1);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let low = (p as u8).min(self.edge - 2);
            base += usize::from(low) * *stride;
            *fraction = p - f32::from(low);
        }
        for (i, j) in [(0, 1), (1, 2), (0, 1)] {
            if axes[i].0 < axes[j].0 {
                axes.swap(i, j);
            }
        }
        let [(a, x), (b, y), (c, z)] = axes;
        let [p, q, r, s] =
            [base, base + x, base + x + y, base + x + y + z].map(|i| self.samples[i]);
        std::array::from_fn(|i| (1. - a) * p[i] + (a - b) * q[i] + (b - c) * r[i] + c * s[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
