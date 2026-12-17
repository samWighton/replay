use anyhow::Result;
use replay_media::session::{HEIGHT, WIDTH};

pub fn group(y: u32, u: u32, v: u32) -> [u8; 16] {
    let mut data = [0; 16];
    for (out, [a, b, c]) in
        data.as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip([[u, y, v], [y, u, y], [v, y, u], [y, v, y]])
    {
        out.copy_from_slice(&(a | b << 10 | c << 20).to_le_bytes());
    }
    data
}

pub fn proxy(frame: &[u8]) -> Result<Vec<u8>> {
    let mut rgb = Vec::with_capacity((WIDTH * HEIGHT * 3) as usize);
    // Sample one pixel per 4x4 block. v210 stores 12 components in four
    // little-endian words per six pixels, ordered Cb Y Cr Y.
    for row in frame.as_chunks::<5120>().0.iter().step_by(4) {
        for x in (0..1920).step_by(4) {
            let pair = x % 6 * 2;
            let component = |i: usize| {
                let pos = x / 6 * 16 + i / 3 * 4;
                ((u32::from_le_bytes(row[pos..pos + 4].try_into().unwrap()) >> (10 * (i % 3)))
                    & 1023) as i32
            };
            let y = (component(pair + 1) - 64) * 298 + 512;
            let u = component(pair) - 512;
            let v = component(pair + 2) - 512;
            for c in [459 * v, -55 * u - 136 * v, 541 * u] {
                rgb.push(((y + c) >> 10).clamp(0, 255) as u8);
            }
        }
    }
    let mut jpeg = vec![];
    jpeg_encoder::Encoder::new(&mut jpeg, 72).encode(
        &rgb,
        WIDTH as u16,
        HEIGHT as u16,
        jpeg_encoder::ColorType::Rgb,
    )?;
    Ok(jpeg)
}
