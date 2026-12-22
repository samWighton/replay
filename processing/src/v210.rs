//! Narrow-range BT.709 v210. Chroma is co-sited with even luma samples.
use crate::{
    Rgb,
    clf::{Clipping, Transform},
};
use anyhow::{Result, ensure};

const WIDTH: usize = 1920;
pub const ROW_BYTES: usize = WIDTH / 6 * 16;
pub const FRAME_BYTES: usize = ROW_BYTES * 1080;

fn unpack(src: &[u8], row: &mut [f32; WIDTH * 2]) {
    for (word, triple) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(row.as_chunks_mut::<3>().0)
    {
        let packed = u32::from_le_bytes(*word);
        for (i, v) in triple.iter_mut().enumerate() {
            *v = f32::from(u16::try_from((packed >> (10 * i)) & 1023).unwrap());
        }
    }
}

fn to_rgb(y: f32, cb: f32, cr: f32) -> Rgb {
    // Work in narrow code units so 64 and 940 stay inside the cube.
    let blue = (cb - 512.) * (876. / 896.) * 1.8556;
    let red = (cr - 512.) * (876. / 896.) * 1.5748;
    let green = -(0.2126 * red + 0.0722 * blue) / 0.7152;
    [y + red, y + green, y + blue].map(|v| v / 1023.)
}

fn from_rgb([r, g, b]: Rgb) -> [f32; 3] {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [
        1023. * y,
        512. + (b - y) * (1023. * 896. / 876. / 1.8556),
        512. + (r - y) * (1023. * 896. / 876. / 1.5748),
    ]
}

fn pack(row: &[f32], dst: &mut [u8], clipping: &Clipping) {
    let [luma, chroma] = clipping
        .limits()
        .map(|(lo, hi)| (f32::from(lo), f32::from(hi)));
    // The packed sequence alternates C,Y even across three-sample words.
    let limits = [chroma, luma];
    for (n, (triple, word)) in row
        .as_chunks::<3>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
        .enumerate()
    {
        let mut bits = 0;
        for (i, v) in triple.iter().enumerate() {
            let (min, max) = limits[(n + i) % 2];
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let code = v.round().clamp(min, max) as u32;
            bits |= code << (10 * i);
        }
        word.copy_from_slice(&bits.to_le_bytes());
    }
}

impl Transform {
    /// Input and output are distinct, tightly packed rows. The caller can
    /// distribute rows independently; filters never cross a scanline.
    pub fn row(&self, src: &[u8], dst: &mut [u8]) -> Result<()> {
        ensure!(
            src.len() == ROW_BYTES && dst.len() == ROW_BYTES,
            "expected 1920-pixel v210 row"
        );
        let mut row = [0.; WIDTH * 2];
        unpack(src, &mut row);
        let mut last_odd = None;
        for i in (0..row.len()).step_by(4) {
            // U0 Y0 V0 Y1. Interpolate odd chroma, repeating the final pair.
            let j = (i + 4).min(row.len() - 4);
            let even = to_rgb(row[i + 1], row[i], row[i + 2]);
            let odd = to_rgb(
                row[i + 3],
                (row[i] + row[j]) * 0.5,
                (row[i + 2] + row[j + 2]) * 0.5,
            );
            let a = from_rgb(self.cube.apply(even));
            let b = from_rgb(self.cube.apply(odd));
            let prev = last_odd.unwrap_or(a);
            // Low-pass before decimation, centred on the even sample.
            let filter = |k: usize| (prev[k] + 2. * a[k] + b[k]) * 0.25;
            row[i..i + 4].copy_from_slice(&[filter(1), a[0], filter(2), b[0]]);
            last_odd = Some(b);
        }
        pack(&row, dst, &self.clipping);
        Ok(())
    }

    pub fn frame(&self, src: &[u8], dst: &mut [u8]) -> Result<()> {
        ensure!(
            src.len() == FRAME_BYTES && dst.len() == FRAME_BYTES,
            "expected 1080p v210 frame"
        );
        for (input, output) in src
            .as_chunks::<ROW_BYTES>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<ROW_BYTES>().0)
        {
            self.row(input, output)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cube, POINTS};

    #[test]
    fn clipping_tracks_chroma_phase_across_packed_words() {
        let mut values = [0.; WIDTH * 2];
        for pair in values.as_chunks_mut::<4>().0 {
            *pair = [-100., -100., 1200., 1200.];
        }
        for (mode, expected) in [
            (Clipping::NarrowClip, [64., 64., 960., 940.]),
            (Clipping::EbuR103Clip, [4., 20., 1019., 984.]),
        ] {
            let mut bytes = [0; ROW_BYTES];
            let mut decoded = [0.; WIDTH * 2];
            pack(&values, &mut bytes, &mode);
            unpack(&bytes, &mut decoded);
            assert!(
                decoded
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pair| pair == &expected)
            );
        }
    }

    #[test]
    fn identity_preserves_extended_neutrals_and_clips_only_at_output() {
        let points = (0..POINTS)
            .map(|i| {
                [i / 1089, i / 33 % 33, i % 33].map(|v| f32::from(u8::try_from(v).unwrap()) / 32.)
            })
            .collect();
        let mut t = Transform {
            id: "identity".into(),
            clipping: Clipping::NoClip,
            cube: Cube::new(points).unwrap(),
        };
        let mut input = [0; ROW_BYTES];
        let words = [
            512u32 | 512 << 20,
            32 | 512 << 10 | 64 << 20,
            512 | 940 << 10 | 512 << 20,
            990 | 512 << 10 | 1023 << 20,
        ];
        for (i, word) in input.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            word.copy_from_slice(&words[i % 4].to_le_bytes());
        }
        let mut out = [0; ROW_BYTES];
        t.row(&input, &mut out).unwrap();
        assert_eq!(out, input);
        t.clipping = Clipping::SdiClip;
        t.row(&input, &mut out).unwrap();
        let mut codes = [0.; WIDTH * 2];
        unpack(&out, &mut codes);
        assert_eq!(
            &codes[..12],
            &[
                512., 4., 512., 32., 512., 64., 512., 940., 512., 990., 512., 1019.
            ]
        );
        assert_eq!(codes[WIDTH * 2 - 1], 1019.);
    }
}
