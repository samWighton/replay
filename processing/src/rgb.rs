//! ST 2136-10 Annex B range selection for integer BT.709 R′G′B′ 4:4:4.
use crate::clf::{Clipping, Transform};
use anyhow::{Result, ensure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Narrow,
    Full,
}

/// The file interface uses right-aligned little-endian words, R then G then B.
pub struct Processor<'a> {
    transform: &'a Transform,
    input: Range,
    output: Range,
    maximum: u16,
    scale: f32,
    limits: (u16, u16),
}

impl<'a> Processor<'a> {
    pub fn new(transform: &'a Transform, bits: u8, input: Range, output: Range) -> Result<Self> {
        ensure!(matches!(bits, 10 | 12 | 16), "expected 10, 12 or 16 bits");
        let scale = 1u16 << (bits - 10);
        let maximum = u16::MAX >> (16 - bits);
        let limits = match transform.clipping {
            Clipping::NoClip => (0, maximum),
            Clipping::SdiClip => (4 * scale, maximum - 4 * scale),
            _ => {
                ensure!(
                    output == Range::Narrow,
                    "{} is not applicable to full-range output",
                    transform.clipping.token()
                );
                let (lo, hi) = transform.clipping.limits()[0];
                (lo * scale, hi * scale)
            }
        };
        Ok(Self {
            transform,
            input,
            output,
            maximum,
            scale: f32::from(scale),
            limits,
        })
    }

    pub fn limits(&self) -> (u16, u16) {
        self.limits
    }

    pub fn pixel(&self, codes: [u16; 3]) -> Result<[u16; 3]> {
        ensure!(
            codes.iter().all(|&v| v <= self.maximum),
            "RGB code exceeds selected bit depth"
        );
        let max = f32::from(self.maximum);
        // Narrow codes scale by powers of two. Full codes include both endpoints.
        let rgb = codes.map(|v| match self.input {
            Range::Narrow => f32::from(v) / self.scale / 1023.,
            Range::Full => (64. + 876. * (f32::from(v) / max)) / 1023.,
        });
        let out = self.transform.apply(rgb).map(|v| match self.output {
            Range::Narrow => v * 1023. * self.scale,
            Range::Full => (v * 1023. - 64.) / 876. * max,
        });
        ensure!(out.iter().all(|v| v.is_finite()), "non-finite RGB output");
        let (lo, hi) = self.limits;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(out.map(|v| v.round().clamp(f32::from(lo), f32::from(hi)) as u16))
    }

    pub fn process(&self, src: &[u8], dst: &mut [u8]) -> Result<()> {
        ensure!(
            src.len() == dst.len() && src.len().is_multiple_of(6),
            "expected whole RGB word triplets"
        );
        for (from, to) in src
            .as_chunks::<6>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<6>().0)
        {
            let codes = std::array::from_fn(|i| u16::from_le_bytes([from[2 * i], from[2 * i + 1]]));
            for (word, code) in to.as_chunks_mut::<2>().0.iter_mut().zip(self.pixel(codes)?) {
                *word = code.to_le_bytes();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Range::*, *};
    use crate::Cube;

    fn identity() -> Transform {
        let mut points = Vec::new();
        for r in 0..=32u8 {
            for g in 0..=32u8 {
                for b in 0..=32u8 {
                    points.push([r, g, b].map(|v| f32::from(v) / 32.));
                }
            }
        }
        Transform::from_cube(
            "identity".into(),
            Clipping::NoClip,
            Cube::new(points.into()).unwrap(),
        )
    }

    #[test]
    fn independent_range_scaling_and_integer_endpoints() -> Result<()> {
        let t = identity();
        for (bits, max, black, white) in [
            (10, 1023, 64, 940),
            (12, 4095, 256, 3760),
            (16, 65535, 4096, 60160),
        ] {
            let narrow = [black, (black + white) / 2, white];
            let full = [0, max / 2 + 1, max];
            assert_eq!(Processor::new(&t, bits, Narrow, Full)?.pixel(narrow)?, full);
            assert_eq!(Processor::new(&t, bits, Full, Narrow)?.pixel(full)?, narrow);
            assert_eq!(Processor::new(&t, bits, Full, Full)?.pixel(full)?, full);
            let extended = [0, black - 1, white + 1];
            assert_eq!(
                Processor::new(&t, bits, Narrow, Narrow)?.pixel(extended)?,
                extended
            );
        }
        Ok(())
    }

    #[test]
    fn table_two_limits_and_word_layout() -> Result<()> {
        let mut t = identity();
        t.clipping = Clipping::SdiClip;
        for (bits, lo, hi) in [(10, 4, 1019), (12, 16, 4079), (16, 256, 65279)] {
            assert_eq!(Processor::new(&t, bits, Narrow, Full)?.limits(), (lo, hi));
        }
        let p = Processor::new(&t, 12, Narrow, Narrow)?;
        let mut result = [0; 6];
        p.process(&[0, 0, 0x34, 0x02, 0xff, 0x0f], &mut result)?;
        assert_eq!(result, [16, 0, 0x34, 0x02, 0xef, 0x0f]);
        assert!(p.process(&[0xff; 6], &mut result).is_err());
        for (mode, limits) in [
            (Clipping::NarrowClip, (4096, 60160)),
            (Clipping::EbuR103Clip, (1280, 62976)),
        ] {
            t.clipping = mode;
            assert!(Processor::new(&t, 16, Full, Full).is_err());
            assert_eq!(Processor::new(&t, 16, Full, Narrow)?.limits(), limits);
        }
        Ok(())
    }
}
