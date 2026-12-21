//! 1080p50 v210 fixture. One TAI grain advances the picture by 20 ms.

use anyhow::{Result, ensure};

const STRIDE: usize = 1920 / 6 * 16;
const SIZE: usize = 1080 * STRIDE;
const BARS_END: usize = 800 * STRIDE;
const MOTION_END: usize = 960 * STRIDE;
const TRACK: usize = 60 * STRIDE;
const CELL: usize = STRIDE / 64;

// Limited-range BT.709 (Y', Cb, Cr), in descending luminance order.
type Color = (u32, u32, u32);
const BARS: [Color; 8] = [
    (940, 512, 512),
    (877, 64, 553),
    (754, 615, 64),
    (691, 167, 105),
    (313, 857, 919),
    (250, 409, 960),
    (127, 960, 471),
    (64, 512, 512),
];

// Six identical pixels: UYV YUY VYU YVY, low sample first.
const fn pack((y, u, v): Color) -> [u8; 16] {
    let words = [
        u | y << 10 | v << 20,
        y | u << 10 | y << 20,
        v | y << 10 | u << 20,
        y | v << 10 | y << 20,
    ];
    let mut bytes = [0; 16];
    let mut i = 0;
    while i < 16 {
        bytes[i] = words[i / 4].to_le_bytes()[i % 4];
        i += 1;
    }
    bytes
}

const DARK: [u8; 16] = pack(BARS[7]);
const LIGHT: [u8; 16] = pack(BARS[0]);

fn paint(span: &mut [u8], group: [u8; 16]) {
    span.as_chunks_mut::<16>().0.fill(group);
}

fn repeat_row(band: &mut [u8]) {
    let (row, rest) = band.split_at_mut(STRIDE);
    for dst in rest.as_chunks_mut::<STRIDE>().0 {
        dst.copy_from_slice(row);
    }
}

pub fn black(frame: &mut [u8]) {
    assert_eq!(frame.len(), SIZE);
    paint(&mut frame[..STRIDE], DARK);
    repeat_row(frame);
}

pub fn generate(frame: &mut [u8], index: u64) {
    assert_eq!(frame.len(), SIZE);
    for (bar, color) in frame[..STRIDE]
        .as_chunks_mut::<{ STRIDE / 8 }>()
        .0
        .iter_mut()
        .zip(BARS)
    {
        paint(bar, pack(color));
    }
    repeat_row(&mut frame[..BARS_END]);

    // A 120-pixel block sweeps across the screen once every two seconds.
    let motion = &mut frame[BARS_END..MOTION_END];
    paint(&mut motion[..STRIDE], DARK);
    let start = (index % 100) as usize * 3 * 16;
    paint(&mut motion[start..start + 20 * 16], LIGHT);
    repeat_row(motion);

    // MSB first, followed vertically by its inverse, even for index zero.
    for (track, bits) in frame[MOTION_END..]
        .as_chunks_mut::<TRACK>()
        .0
        .iter_mut()
        .zip([index, !index])
    {
        for (i, cell) in track[..STRIDE]
            .as_chunks_mut::<CELL>()
            .0
            .iter_mut()
            .enumerate()
        {
            paint(
                cell,
                if bits >> (63 - i) & 1 == 1 {
                    LIGHT
                } else {
                    DARK
                },
            );
        }
        repeat_row(track);
    }
}

// Independent wire values: neutral chroma 512, luma 64 or 940.
const BLACK_PAIR: [u8; 8] = 0x0408_0040_2001_0200u64.to_le_bytes();
const WHITE_PAIR: [u8; 8] = 0x3ac8_03ac_200e_b200u64.to_le_bytes();

fn checked_row(band: &[u8]) -> Result<&[u8]> {
    ensure!(
        band[STRIDE..] == band[..band.len() - STRIDE],
        "inconsistent scanlines"
    );
    Ok(&band[..STRIDE])
}

fn solid(span: &[u8], pair: [u8; 8]) -> bool {
    span.as_chunks::<8>().0.iter().all(|p| *p == pair)
}

pub fn verify(frame: &[u8], expected: Option<u64>) -> Result<()> {
    ensure!(
        frame.len() == SIZE,
        "expected {SIZE} bytes, got {}",
        frame.len()
    );
    let Some(index) = expected else {
        ensure!(solid(checked_row(frame)?, BLACK_PAIR), "expected black");
        return Ok(());
    };

    let (top, bottom) = frame[MOTION_END..].split_at(TRACK);
    let top = checked_row(top)?;
    let bottom = checked_row(bottom)?;
    let mut decoded = 0u64;
    for (i, (a, b)) in top
        .as_chunks::<CELL>()
        .0
        .iter()
        .zip(bottom.as_chunks::<CELL>().0)
        .enumerate()
    {
        let one = solid(a, WHITE_PAIR);
        ensure!(
            (one && solid(b, BLACK_PAIR)) || (solid(a, BLACK_PAIR) && solid(b, WHITE_PAIR)),
            "invalid marker cell {i}"
        );
        decoded = (decoded << 1) | u64::from(one);
    }
    ensure!(
        decoded == index,
        "expected grain {index}, decoded {decoded}"
    );

    let bars = checked_row(&frame[..BARS_END])?;
    for (bar, (y, u, v)) in bars.as_chunks::<{ STRIDE / 8 }>().0.iter().zip(BARS) {
        for (word, [a, b, c]) in bar.as_chunks::<4>().0.iter().zip(
            [[u, y, v], [y, u, y], [v, y, u], [y, v, y]]
                .into_iter()
                .cycle(),
        ) {
            let w = u32::from_le_bytes(*word);
            ensure!(
                [w & 1023, (w >> 10) & 1023, w >> 20] == [a, b, c],
                "invalid color bar"
            );
        }
    }
    let motion = checked_row(&frame[BARS_END..MOTION_END])?;
    let x = (decoded % 100) as usize * 18;
    for (i, group) in motion.as_chunks::<16>().0.iter().enumerate() {
        let pair = if (x..x + 120).contains(&(i * 6)) {
            WHITE_PAIR
        } else {
            BLACK_PAIR
        };
        ensure!(solid(group, pair), "invalid motion block");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_black_zero_and_full_width_grains() {
        let mut frame = vec![0xff; SIZE];
        for index in [0, 99, 100, 87_654_321_012, u64::MAX] {
            generate(&mut frame, index);
            verify(&frame, Some(index)).unwrap();
            assert!(verify(&frame, Some(index ^ (1 << 63))).is_err());
            assert!(verify(&frame, None).is_err());
        }
        black(&mut frame);
        verify(&frame, None).unwrap();
        assert!(verify(&frame, Some(0)).is_err());
        frame[SIZE - 1] ^= 1;
        assert!(verify(&frame, None).is_err());
        assert!(verify(&frame[..SIZE - 1], None).is_err());
    }

    #[test]
    fn rejects_torn_picture_and_invalid_complement() {
        let mut frame = vec![0; SIZE];
        generate(&mut frame, 1);
        for offset in [0, BARS_END + 17, MOTION_END + STRIDE * 23, SIZE - 1] {
            frame[offset] ^= 1;
            assert!(verify(&frame, Some(1)).is_err());
            frame[offset] ^= 1;
        }
        frame.copy_within(MOTION_END..MOTION_END + TRACK, MOTION_END + TRACK);
        assert!(verify(&frame, Some(1)).is_err());
    }
}
