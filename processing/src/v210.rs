//! Narrow-range BT.709 v210. Chroma is co-sited with even luma samples.
use crate::{
    Rgb,
    clf::{Clipping, Transform},
};
use anyhow::{Result, ensure};

const WIDTH: usize = 1920;
pub const ROW_BYTES: usize = WIDTH / 6 * 16;
pub const FRAME_BYTES: usize = ROW_BYTES * 1080;
pub const PROXY_WIDTH: usize = WIDTH / 6;
pub const PROXY_HEIGHT: usize = 1080 / 6;
pub const PROXY_BYTES: usize = PROXY_WIDTH * PROXY_HEIGHT * 4;
pub const PROXY_RGB_BYTES: usize = PROXY_WIDTH * PROXY_HEIGHT * 3;
/// MXL v210 scanlines are padded to groups of 48 pixels (128 bytes).
pub const SMALL_STRIDE: usize = PROXY_WIDTH.div_ceil(48) * 128;
pub const SMALL_BYTES: usize = SMALL_STRIDE * PROXY_HEIGHT;

/// Full frame, before monitor scaling. Chroma is counted once per pair.
pub struct Levels {
    bins: [[u32; 1024]; 3],
}

impl Levels {
    /// Y′, Cb, Cr in packed 10-bit code space.
    pub fn extrema(&self) -> [(u16, u16); 3] {
        self.bins.each_ref().map(|bins| {
            let mut codes = (0u16..1024).filter(|&i| bins[usize::from(i)] != 0);
            let low = codes.next().expect("nonempty frame");
            (low, codes.next_back().unwrap_or(low))
        })
    }

    /// Counts below and above the inclusive limits, in Y′, Cb, Cr order.
    pub fn outside(&self, mode: &Clipping) -> [[u32; 2]; 3] {
        let [y, c] = mode.limits();
        std::array::from_fn(|i| {
            let (lo, hi) = if i == 0 { y } else { c };
            let bins = &self.bins[i];
            [
                bins[..usize::from(lo)].iter().sum(),
                bins[usize::from(hi) + 1..].iter().sum(),
            ]
        })
    }

    pub fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "components":["Y","Cb","Cr"],
            "extrema":self.extrema(),
            "outside":{
                "narrowClip":self.outside(&Clipping::NarrowClip),
                "sdiClip":self.outside(&Clipping::SdiClip),
                "ebur103Clip":self.outside(&Clipping::EbuR103Clip),
            }
        })
    }
}

fn unpack_word(word: &[u8; 4]) -> [u16; 3] {
    let packed = u32::from_le_bytes(*word);
    [0, 10, 20].map(|shift| u16::try_from((packed >> shift) & 1023u32).unwrap())
}

const COMPONENTS: [usize; 4] = [1, 0, 2, 0];

fn samples(src: &[u8], mut visit: impl FnMut(usize, usize, u16)) {
    for (block_id, block) in src.as_chunks::<16>().0.iter().enumerate() {
        for (n, word) in block.as_chunks::<4>().0.iter().enumerate() {
            for (i, sample) in unpack_word(word).into_iter().enumerate() {
                let component = COMPONENTS[(3 * n + i) % 4];
                visit(block_id % PROXY_WIDTH, component, sample);
            }
        }
    }
}

/// Differences of co-located 10-bit samples, reporting word padding separately.
pub fn difference(reference: &[u8], candidate: &[u8]) -> Result<serde_json::Value> {
    Ok(compare_samples(reference, candidate, None)?.report())
}

const SAMPLE_COUNTS: [u32; 3] = [2_073_600, 1_036_800, 1_036_800];

pub struct Differences {
    /// Number of 32-bit words with a change in either of the two padding bits.
    pub padding_words_changed: u32,
    pub maximum: [u16; 3],
    pub peak_xy: [Option<[usize; 2]>; 3],
    /// [reference, candidate] at the first maximum absolute difference.
    pub peak_codes: [Option<[u16; 2]>; 3],
    /// Mean signed change (candidate minus reference) in 10-bit codes.
    pub bias: [f64; 3],
    pub mean: [f64; 3],
    pub changed: [u32; 3],
    pub over_one: [u32; 3],
}

impl Differences {
    pub fn change_kind(&self) -> &'static str {
        match (self.changed != [0; 3], self.padding_words_changed != 0) {
            (false, false) => "identical",
            (false, true) => "padding_only",
            (true, false) => "samples_only",
            (true, true) => "samples_and_padding",
        }
    }

    pub fn report(&self) -> serde_json::Value {
        serde_json::json!({"components":["Y","Cb","Cr"],"samples":SAMPLE_COUNTS,
            "change_kind":self.change_kind(),"padding_words_changed":self.padding_words_changed,
            "changed":self.changed,"over_one":self.over_one,"max_abs":self.maximum,
            "peak_xy":self.peak_xy,"peak_codes":self.peak_codes,"mean_abs":self.mean,"bias":self.bias})
    }
}

/// Optional per-6×6-block peak map. Co-sited chroma uses even luma x.
fn compare_samples(
    reference: &[u8],
    candidate: &[u8],
    mut peaks: Option<&mut [u16]>,
) -> Result<Differences> {
    ensure!(
        reference.len() == FRAME_BYTES && candidate.len() == FRAME_BYTES,
        "expected two 1080p v210 frames"
    );
    let mut maximum = [0u16; 3];
    let mut peak_xy = [None; 3];
    let mut peak_codes = [None; 3];
    // Even full-scale changes across every luma sample fit in i32.
    const _: () = assert!(SAMPLE_COUNTS[0] * 1023 <= i32::MAX as u32);
    let mut signed = [0i32; 3];
    let mut total = [0u32; 3];
    let mut changed = [0u32; 3];
    let mut over_one = [0u32; 3];
    let mut padding_words_changed = 0;
    for (n, (a, b)) in reference
        .as_chunks::<4>()
        .0
        .iter()
        .zip(candidate.as_chunks::<4>().0)
        .enumerate()
    {
        padding_words_changed += u32::from((a[3] ^ b[3]) & 0xc0 != 0);
        for (i, (x, y)) in unpack_word(a).into_iter().zip(unpack_word(b)).enumerate() {
            let c = COMPONENTS[(3 * n + i) % 4];
            let delta = x.abs_diff(y);
            signed[c] += i32::from(y) - i32::from(x);
            if delta > maximum[c] {
                maximum[c] = delta;
                peak_codes[c] = Some([x, y]);
                let index = 3 * n + i;
                let x = (index % (WIDTH * 2)) / 4 * 2 + usize::from(index % 4 == 3);
                peak_xy[c] = Some([x, index / (WIDTH * 2)]);
            }
            if let Some(map) = &mut peaks {
                let block = n / 4;
                let cell = &mut map[block / (6 * PROXY_WIDTH) * PROXY_WIDTH + block % PROXY_WIDTH];
                *cell = (*cell).max(delta);
            }
            total[c] += u32::from(delta);
            changed[c] += u32::from(delta != 0);
            over_one[c] += u32::from(delta > 1);
        }
    }
    let mean = std::array::from_fn(|i| f64::from(total[i]) / f64::from(SAMPLE_COUNTS[i]));
    Ok(Differences {
        padding_words_changed,
        maximum,
        peak_xy,
        peak_codes,
        bias: std::array::from_fn(|i| f64::from(signed[i]) / f64::from(SAMPLE_COUNTS[i])),
        mean,
        changed,
        over_one,
    })
}

/// Opaque BGRA. Preserve isolated errors instead of averaging them away.
pub fn difference_map(reference: &[u8], candidate: &[u8], dst: &mut [u8]) -> Result<Differences> {
    ensure!(
        dst.len() == PROXY_BYTES,
        "expected 320×180 BGRA destination"
    );
    let mut peaks = vec![0u16; PROXY_WIDTH * PROXY_HEIGHT];
    let result = compare_samples(reference, candidate, Some(&mut peaks))?;
    for (pixel, peak) in dst.as_chunks_mut::<4>().0.iter_mut().zip(peaks) {
        *pixel = match peak {
            0 => [30, 21, 14, 255],
            1 => [117, 81, 48, 255],
            2..=4 => [173, 192, 67, 255],
            5..=16 => [67, 172, 255, 255],
            _ => [97, 86, 250, 255],
        };
    }
    Ok(result)
}

pub fn levels(src: &[u8]) -> Result<Levels> {
    ensure!(src.len() == FRAME_BYTES, "expected 1080p v210 frame");
    let mut result = Levels {
        bins: [[0; 1024]; 3],
    };
    samples(src, |_, component, sample| {
        result.bins[component][usize::from(sample)] += 1
    });
    Ok(result)
}

fn scope_row(code: u16) -> usize {
    PROXY_HEIGHT - 1 - usize::from(code) * PROXY_HEIGHT / 1024
}

/// Full-resolution Y′ density in 6-pixel columns, opaque BGRA8.
/// Flag excursions before quantizing to display rows: a lone excursion
/// must remain visible even if it shares a bin with nominal samples.
pub fn waveform(src: &[u8], dst: &mut [u8]) -> Result<()> {
    ensure!(
        src.len() == FRAME_BYTES && dst.len() == PROXY_BYTES,
        "expected v210 frame and 320×180 BGRA destination"
    );
    #[derive(Clone, Copy, Default)]
    struct Bin {
        hits: u16,
        outside: bool,
    }
    let mut bins = vec![Bin::default(); PROXY_WIDTH * PROXY_HEIGHT];
    let [(lo, hi), _] = Clipping::NarrowClip.limits();
    samples(src, |x, component, code| {
        if component == 0 {
            let bin = &mut bins[scope_row(code) * PROXY_WIDTH + x];
            bin.hits += 1; // at most 6 × 1080
            bin.outside |= !(lo..=hi).contains(&code);
        }
    });
    for (i, (pixel, bin)) in dst.as_chunks_mut::<4>().0.iter_mut().zip(bins).enumerate() {
        let row = i / PROXY_WIDTH;
        *pixel = if bin.outside {
            [67, 161, 255, 255]
        } else if bin.hits > 0 {
            let intensity = 75 + 15 * u8::try_from(bin.hits.ilog2()).unwrap();
            [intensity - intensity / 4, intensity, intensity / 3, 255]
        } else if row == scope_row(lo) || row == scope_row(hi) {
            [113, 95, 79, 255]
        } else {
            [30, 21, 14, 255]
        };
    }
    Ok(())
}

// Equal axis scale, exact neutral at (160,90), positive Cr up.
fn vector_xy(cb: u16, cr: u16) -> (usize, usize) {
    let bin = |code: u16| (usize::from(code) * 176 + 512) / 1024;
    (72 + bin(cb), 178 - bin(cr))
}

/// Plot all co-sited Cb/Cr pairs without interpolating or converting to RGB.
pub fn vectorscope(src: &[u8], dst: &mut [u8]) -> Result<()> {
    ensure!(
        src.len() == FRAME_BYTES && dst.len() == PROXY_BYTES,
        "expected v210 frame and 320×180 BGRA destination"
    );
    let pixels = dst.as_chunks_mut::<4>().0;
    pixels.fill([30, 21, 14, 255]);
    let (cx, cy) = vector_xy(512, 512);
    for code in 0..=1023 {
        let (x, y) = vector_xy(code, code);
        pixels[cy * PROXY_WIDTH + x] = [90, 72, 60, 255];
        pixels[y * PROXY_WIDTH + cx] = [90, 72, 60, 255];
    }
    // BT.709 narrow 75% R, G, B, C, M, Y targets, in BGRA display order.
    for (cb, cr, colour) in [
        (435, 848, [77, 77, 230, 255]),
        (253, 207, [89, 210, 70, 255]),
        (848, 481, [255, 135, 85, 255]),
        (589, 176, [230, 210, 75, 255]),
        (771, 817, [220, 75, 220, 255]),
        (176, 543, [70, 220, 230, 255]),
    ] {
        let (x, y) = vector_xy(cb, cr);
        for i in 0..=6 {
            for j in [0, 6] {
                pixels[(y - 3 + i) * PROXY_WIDTH + x - 3 + j] = colour;
                pixels[(y - 3 + j) * PROXY_WIDTH + x - 3 + i] = colour;
            }
        }
    }
    let mut hits = vec![0u32; pixels.len()];
    let mut cb = 0;
    let [_, (lo, hi)] = Clipping::NarrowClip.limits();
    samples(src, |_, component, code| match component {
        1 => cb = code,
        2 => {
            let (x, y) = vector_xy(cb, code);
            let bin = &mut hits[y * PROXY_WIDTH + x];
            // Preserve a single excursion even when sharing a bin.
            if !(lo..=hi).contains(&cb) || !(lo..=hi).contains(&code) {
                *bin = u32::MAX;
            } else {
                *bin = bin.saturating_add(1);
            }
        }
        _ => {}
    });
    for (pixel, count) in pixels.iter_mut().zip(hits) {
        if count == u32::MAX {
            *pixel = [67, 161, 255, 255];
        } else if count > 0 {
            let intensity = 80 + 9 * u8::try_from(count.ilog2())?;
            *pixel = [intensity - intensity / 4, intensity, intensity / 3, 255];
        }
    }
    Ok(())
}

pub fn extrema(src: &[u8]) -> Result<[(u16, u16); 3]> {
    Ok(levels(src)?.extrema())
}

/// Produce a tightly packed opaque BGRA8 desk image. Each proxy pixel
/// averages a complete 6×6 block in code space. Studio black/white map to
/// 0/255; this is an operator thumbnail, not a colour reference display.
pub fn thumbnail(src: &[u8], dst: &mut [u8]) -> Result<()> {
    ensure!(
        src.len() == FRAME_BYTES && dst.len() == PROXY_BYTES,
        "expected v210 frame and 320×180 BGRA destination"
    );
    downsample(src, dst.as_chunks_mut::<4>().0, |[r, g, b]| [b, g, r, 255]);
    Ok(())
}

/// Same code-space average as the desk, packed directly for RGB encoders.
pub fn thumbnail_rgb(src: &[u8], dst: &mut [u8]) -> Result<()> {
    ensure!(
        src.len() == FRAME_BYTES && dst.len() == PROXY_RGB_BYTES,
        "expected v210 frame and 320×180 RGB destination"
    );
    downsample(src, dst.as_chunks_mut::<3>().0, |rgb| rgb);
    Ok(())
}

fn block_sums(band: &[u8; 6 * ROW_BYTES]) -> [[u32; 3]; PROXY_WIDTH] {
    let mut sums = [[0u32; 3]; PROXY_WIDTH];
    // Three ten-bit codes total at most 3069. Sum the outer fields
    // in place in two groups of three: the high field has 12 bits
    // once we mask away the v210 padding. Six rows would overflow.
    let lines = band.as_chunks::<ROW_BYTES>().0;
    for (x, sum) in sums.iter_mut().enumerate() {
        // Each 64-bit load holds two independent v210 words. Neither
        // partial can carry across the original 32-bit boundary.
        let mut outer = [[0u64; 2]; 2];
        let mut middle = [0u64; 2];
        for (three, partial) in lines.as_chunks::<3>().0.iter().zip(&mut outer) {
            for line in three {
                let group = &line.as_chunks::<16>().0[x];
                for (i, pair) in group.as_chunks::<8>().0.iter().enumerate() {
                    let v = u64::from_le_bytes(*pair);
                    partial[i] = partial[i].wrapping_add(v & 0x3ff0_03ff_3ff0_03ff);
                    middle[i] = middle[i].wrapping_add(v & 0x000f_fc00_000f_fc00);
                }
            }
        }
        let parts = |i: usize| {
            let a = outer[0][i];
            let b = outer[1][i];
            let mask = 0x0000_0fff_0000_0fff;
            let lo = (a & mask) + (b & mask);
            let hi = ((a >> 20) & mask) + ((b >> 20) & mask);
            (lo, hi)
        };
        let (a, b) = parts(0);
        let (c, d) = parts(1);
        let [e, f] = middle.map(|v| v >> 10);
        // Low/high halves: a=Cb/Y, b=Cr/Y, c=Cr/Y, d=Cb/Y,
        // e=Y/Cb, f=Y/Cr. Two six-line totals fit in 14 bits.
        let y = ((e + f) & 0x3fff) + ((a + b + c + d) >> 32);
        let cb = (e >> 32) + ((a + d) & 0x3fff);
        let cr = (f >> 32) + ((b + c) & 0x3fff);
        *sum = [y, cb, cr].map(|v| u32::try_from(v).unwrap());
    }
    sums
}

/// Make a 320×180 v210 confidence picture directly from packed 1080p.
/// Each pair shares the mean chroma over both 6×6 luma footprints.
pub fn small_frame(src: &[u8], dst: &mut [u8]) -> Result<()> {
    ensure!(
        src.len() == FRAME_BYTES && dst.len() == SMALL_BYTES,
        "expected full and small v210 frames"
    );
    for (band, line) in src
        .as_chunks::<{ 6 * ROW_BYTES }>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<SMALL_STRIDE>().0)
    {
        let sums = block_sums(band);
        // Zero-padded final triple and unused words. Never leak memory
        // from a previous picture in the unused part of the scanline.
        let mut codes = [0u16; SMALL_STRIDE / 4 * 3];
        for ([a, b], out) in sums
            .as_chunks::<2>()
            .0
            .iter()
            .zip(codes.as_chunks_mut::<4>().0)
        {
            // Each output averages 36 ten-bit codes: even the rounded
            // numerator is at most 36,846 and fits in one u16.
            #[allow(clippy::cast_possible_truncation)]
            let totals =
                [a[1].wrapping_add(b[1]), a[0], a[2].wrapping_add(b[2]), b[0]].map(|v| v as u16);
            *out = totals;
        }
        for code in &mut codes[..PROXY_WIDTH * 2] {
            *code = code.wrapping_add(18) / 36;
        }
        for (&[a, b, c], word) in codes
            .as_chunks::<3>()
            .0
            .iter()
            .zip(line.as_chunks_mut::<4>().0)
        {
            *word = (u32::from(a) | (u32::from(b) << 10) | (u32::from(c) << 20)).to_le_bytes();
        }
    }
    Ok(())
}

fn display_byte(v: f32) -> u8 {
    let code = (v * 1023. - 64.) * (255. / 876.);
    // Inputs are finite ten-bit block means. Rust's saturating
    // conversion handles negative codes; retain the half-code bit
    // before limiting highlights to display white.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = ((code * 2.) as u16).div_ceil(2).min(255) as u8;
    byte
}

/// Convert the active 320 pixels of each padded proxy line for JPEG delivery.
pub fn small_rgb(src: &[u8], dst: &mut [u8]) -> Result<()> {
    ensure!(
        src.len() == SMALL_BYTES && dst.len() == PROXY_RGB_BYTES,
        "expected small v210 and RGB frames"
    );
    for (line, rgb) in src
        .as_chunks::<SMALL_STRIDE>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<{ PROXY_WIDTH * 3 }>().0)
    {
        let mut codes = [0u16; SMALL_STRIDE / 4 * 3];
        for (w, out) in line
            .as_chunks::<4>()
            .0
            .iter()
            .zip(codes.as_chunks_mut::<3>().0)
        {
            *out = unpack_word(w);
        }
        // Quantise one contiguous row independently of chroma sharing.
        let mut colours = [[0.; 3]; PROXY_WIDTH];
        for (pair, pixels) in codes
            .as_chunks::<4>()
            .0
            .iter()
            .zip(colours.as_chunks_mut::<2>().0)
        {
            let [cb, y0, cr, y1] = pair.map(f32::from);
            *pixels = [to_rgb(y0, cb, cr), to_rgb(y1, cb, cr)];
        }
        for (out, &v) in rgb.iter_mut().zip(colours.as_flattened()) {
            *out = display_byte(v);
        }
    }
    Ok(())
}

fn downsample<const N: usize>(
    src: &[u8],
    dst: &mut [[u8; N]],
    format: impl Fn([u8; 3]) -> [u8; N],
) {
    for (band, output) in src
        .as_chunks::<{ 6 * ROW_BYTES }>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<PROXY_WIDTH>().0)
    {
        let mut colours = [[0.; 3]; PROXY_WIDTH];
        for ([y, cb, cr], rgb) in block_sums(band).into_iter().zip(&mut colours) {
            *rgb = to_rgb(y as f32 / 36., cb as f32 / 18., cr as f32 / 18.);
        }
        // Quantise contiguous RGB channels before choosing the byte order.
        let mut bytes = [[0; 3]; PROXY_WIDTH];
        for (out, &v) in bytes
            .as_flattened_mut()
            .iter_mut()
            .zip(colours.as_flattened())
        {
            *out = display_byte(v);
        }
        for (pixel, rgb) in output.iter_mut().zip(bytes) {
            *pixel = format(rgb);
        }
    }
}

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

// Integer clip limits commute with rounding. Doubling is exact in
// [0,1023]; keep the half-code bit then round up in integers. Adding
// 0.5 in f32 would misround the float just below 0.5.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn rounded_code(v: f32, min: u16, max: u16) -> u32 {
    // The saturating cast can only clip outside the final code range.
    u32::from(((v * 2.) as u16).div_ceil(2).clamp(min, max))
}

fn pack(row: &[f32; WIDTH * 2], dst: &mut [u8], clipping: &Clipping) {
    let [luma, chroma] = clipping.limits();
    // Quantise alternating chroma/luma pairs before grouping into
    // triples. Each block ends on both a pair and a word boundary.
    const CODES: usize = 192;
    const {
        assert!((WIDTH * 2).is_multiple_of(CODES) && CODES.is_multiple_of(6));
    }
    let mut codes = [0u32; CODES];
    for (input, output) in row
        .as_chunks::<CODES>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<{ CODES / 3 * 4 }>().0)
    {
        for (&[c, y], out) in input
            .as_chunks::<2>()
            .0
            .iter()
            .zip(codes.as_chunks_mut::<2>().0)
        {
            *out = [
                rounded_code(c, chroma.0, chroma.1),
                rounded_code(y, luma.0, luma.1),
            ];
        }
        for (&[a, b, c], word) in codes
            .as_chunks::<3>()
            .0
            .iter()
            .zip(output.as_chunks_mut::<4>().0)
        {
            *word = (a | b << 10 | c << 20).to_le_bytes();
        }
    }
}

/// Narrow-range 10-bit neutral black. No signal conversion or LUT involved.
pub fn black(dst: &mut [u8]) -> Result<()> {
    ensure!(dst.len() == FRAME_BYTES, "expected 1080p v210 frame");
    // Neutral Cb and Cr make the packed pattern repeat after two words.
    let mut pair = [0; 8];
    pair[..4].copy_from_slice(&(512u32 | 64 << 10 | 512 << 20).to_le_bytes());
    pair[4..].copy_from_slice(&(64u32 | 512 << 10 | 64 << 20).to_le_bytes());
    dst.as_chunks_mut::<8>().0.fill(pair);
    Ok(())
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
        const BATCH: usize = 64;
        const {
            assert!(WIDTH.is_multiple_of(BATCH));
        }
        let mut pixels = [[0.; 3]; BATCH];
        for start in (0..row.len()).step_by(BATCH * 2) {
            for (pair, out) in pixels.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let i = start + pair * 4;
                // U0 Y0 V0 Y1. Look ahead across batches; repeat only
                // the last pair of the entire scanline.
                let j = (i + 4).min(row.len() - 4);
                out[0] = to_rgb(row[i + 1], row[i], row[i + 2]);
                out[1] = to_rgb(
                    row[i + 3],
                    (row[i] + row[j]) * 0.5,
                    (row[i + 2] + row[j + 2]) * 0.5,
                );
            }
            self.apply_batch(&mut pixels);
            for (dest, [even, odd]) in row[start..start + BATCH * 2]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(pixels.as_chunks::<2>().0)
            {
                let a = from_rgb(*even);
                let b = from_rgb(*odd);
                let prev = last_odd.unwrap_or(a);
                // Low-pass before decimation, centred on the even sample.
                let filter = |k: usize| (prev[k] + 2. * a[k] + b[k]) * 0.25;
                *dest = [filter(1), a[0], filter(2), b[0]];
                last_odd = Some(b);
            }
        }
        // Reduce the whole row without short-circuiting each sample,
        // allowing a vectorised check before writing any output.
        let finite = row.iter().map(|v| v.is_finite()).reduce(|a, b| a & b);
        ensure!(
            finite == Some(true),
            "non-finite LUT output before v210 clipping"
        );
        pack(&row, dst, &self.clipping);
        Ok(())
    }

    pub fn frame(&self, src: &[u8], dst: &mut [u8]) -> Result<()> {
        Self::rows(src, dst, |input, output| self.row(input, output))
    }

    /// Two distinct function boundaries, with the exact same 10-bit packing,
    /// clipping and 4:2:2 filtering as a full intermediate v210 frame.
    /// Both transforms are scanline-local; one row of scratch suffices.
    pub fn frame_then(&self, next: &Self, src: &[u8], dst: &mut [u8]) -> Result<()> {
        let mut intermediate = [0; ROW_BYTES];
        Self::rows(src, dst, |input, output| {
            self.row(input, &mut intermediate)?;
            next.row(&intermediate, output)
        })
    }

    fn rows(
        src: &[u8],
        dst: &mut [u8],
        mut render: impl FnMut(&[u8], &mut [u8]) -> Result<()>,
    ) -> Result<()> {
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
            render(input, output)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cube, POINTS};

    #[test]
    fn vectorscope_pairs_chroma_across_words_and_keeps_single_excursions() {
        let mut frame = vec![0; FRAME_BYTES];
        black(&mut frame).unwrap();
        let mut row = [0.; WIDTH * 2];
        unpack(&frame[..ROW_BYTES], &mut row);
        for (pair, (cb, cr)) in row.as_chunks_mut::<4>().0.iter_mut().zip([
            (960., 512.),
            (961., 512.),
            (512., 848.),
            (435., 176.),
        ]) {
            pair[0] = cb;
            pair[2] = cr;
        }
        pack(&row, &mut frame[..ROW_BYTES], &Clipping::NoClip);
        let mut out = vec![0; PROXY_BYTES];
        vectorscope(&frame, &mut out).unwrap();
        let pixel = |x: usize, y: usize| out.as_chunks::<4>().0[y * PROXY_WIDTH + x];
        assert_eq!(pixel(160, 90), [189, 251, 83, 255]);
        assert_eq!(pixel(237, 90), [67, 161, 255, 255]);
        assert_eq!(pixel(160, 32), [60, 80, 26, 255]);
        assert_eq!(pixel(147, 148), [60, 80, 26, 255]);
    }

    #[test]
    fn arithmetic_overflow_is_a_processing_fault_not_a_clipped_picture() {
        let t = Transform::from_cube(
            "extreme".into(),
            Clipping::SdiClip,
            Cube::new(vec![[f32::MAX, 0., 0.]; POINTS].into()).unwrap(),
        );
        let mut dst = [0xab; ROW_BYTES];
        assert!(t.row(&[0; ROW_BYTES], &mut dst).is_err());
        assert_eq!(dst, [0xab; ROW_BYTES]);
    }

    #[test]
    fn opposite_luma_changes_cancel_bias_but_keep_the_first_peak() {
        let mut reference = vec![0; FRAME_BYTES];
        let mut other = reference.clone();
        reference[..4].copy_from_slice(&(450u32 | 107 << 10).to_le_bytes());
        other[..4].copy_from_slice(&(452u32 | 100 << 10).to_le_bytes());
        other[4] = 7;
        let d = difference(&reference, &other).unwrap();
        assert_eq!(d["bias"], serde_json::json!([0., 2. / 1_036_800., 0.]));
        assert_eq!(d["mean_abs"][0], 14. / 2_073_600.);
        assert_eq!(
            d["peak_codes"],
            serde_json::json!([[107, 100], [450, 452], null])
        );
        assert_eq!(d["peak_xy"][0], serde_json::json!([0, 0]));
        let reverse = difference(&other, &reference).unwrap();
        assert_eq!(reverse["bias"][1], -2. / 1_036_800.);
        assert_eq!(reverse["peak_codes"][0], serde_json::json!([100, 107]));
    }

    #[test]
    fn padding_bits_are_separate_from_the_high_component_in_the_same_byte() {
        let reference = vec![0; FRAME_BYTES];
        let mut candidate = reference.clone();
        let last = FRAME_BYTES - 1;
        for (byte, kind, padding, changed) in [
            (0, "identical", 0, 0),
            (0xc0, "padding_only", 1, 0),
            (0x20, "samples_only", 0, 1),
            (0xa0, "samples_and_padding", 1, 1),
        ] {
            candidate[last] = byte;
            let report = difference(&reference, &candidate).unwrap();
            assert_eq!(report["change_kind"], kind);
            assert_eq!(report["padding_words_changed"], padding);
            assert_eq!(report["changed"], serde_json::json!([changed, 0, 0]));
        }
    }

    #[test]
    fn difference_excludes_padding_and_tracks_component_phase_across_words() {
        let reference = vec![0; FRAME_BYTES];
        let mut other = reference.clone();
        for word in other.as_chunks_mut::<4>().0 {
            *word = (3u32 << 30).to_le_bytes();
        }
        let tail = &mut other[FRAME_BYTES - 16..];
        for (word, value) in tail.as_chunks_mut::<4>().0.iter_mut().zip([
            1u32 | 2 << 10 | 3 << 20,
            4 | 5 << 10 | 6 << 20,
            7 | 8 << 10 | 9 << 20,
            10 | 11 << 10 | 12 << 20,
        ]) {
            *word = value.to_le_bytes();
        }
        let d = difference(&reference, &other).unwrap();
        assert_eq!(d["padding_words_changed"], FRAME_BYTES / 4 - 4);
        assert_eq!(d["changed"], serde_json::json!([6, 3, 3]));
        assert_eq!(d["over_one"], serde_json::json!([6, 2, 3]));
        assert_eq!(d["max_abs"], serde_json::json!([12, 9, 11]));
        assert_eq!(
            d["peak_xy"],
            serde_json::json!([[1919, 1079], [1918, 1079], [1918, 1079]])
        );
        let mut map = vec![0; PROXY_BYTES];
        assert_eq!(
            difference_map(&reference, &other, &mut map)
                .unwrap()
                .report(),
            d
        );
        let (last, rest) = map.as_chunks::<4>().0.split_last().unwrap();
        assert_eq!(last, &[67, 172, 255, 255]);
        assert!(rest.iter().all(|p| *p == [30, 21, 14, 255]));
        assert_eq!(d["mean_abs"][0], 42. / 2_073_600.);
        assert!(difference(&reference, &other[1..]).is_err());
    }

    #[test]
    fn scope_preserves_single_excursions_at_both_edges_and_ignores_chroma() {
        let mut frame = vec![0; FRAME_BYTES];
        let mut row = [0.; WIDTH * 2];
        for pair in row.as_chunks_mut::<4>().0 {
            *pair = [0., 64., 1023., 940.];
        }
        for line in frame.as_chunks_mut::<ROW_BYTES>().0 {
            pack(&row, line, &Clipping::NoClip);
        }
        row[1] = 63.;
        row[WIDTH * 2 - 1] = 941.;
        pack(
            &row,
            &mut frame[FRAME_BYTES - ROW_BYTES..],
            &Clipping::NoClip,
        );
        let mut dst = vec![0; PROXY_BYTES];
        waveform(&frame, &mut dst).unwrap();
        let at = |x: usize, code| dst.as_chunks::<4>().0[scope_row(code) * PROXY_WIDTH + x];
        assert_eq!(at(0, 63), [67, 161, 255, 255]);
        assert_eq!(at(PROXY_WIDTH - 1, 941), [67, 161, 255, 255]);
        for code in [64, 940] {
            let [_, g, r, _] = at(1, code);
            assert!(g > r);
        }
        assert_eq!(at(1, 0), at(1, 1023));
        assert_eq!(at(1, 0), [30, 21, 14, 255]);
    }

    #[test]
    fn excursion_counts_respect_inclusive_limits_and_chroma_subsampling() {
        let mut frame = vec![0; FRAME_BYTES];
        let mut row = [0.; WIDTH * 2];
        for pair in row.as_chunks_mut::<4>().0 {
            *pair = [64., 64., 960., 940.];
        }
        for line in frame.as_chunks_mut::<ROW_BYTES>().0 {
            pack(&row, line, &Clipping::NoClip);
        }
        row[..12].copy_from_slice(&[
            3., 19., 1020., 985., 4., 20., 1019., 984., 63., 63., 961., 941.,
        ]);
        pack(&row, &mut frame[..ROW_BYTES], &Clipping::NoClip);
        let l = levels(&frame).unwrap();
        assert_eq!(l.outside(&Clipping::NarrowClip), [[3, 3], [3, 0], [0, 3]]);
        assert_eq!(l.outside(&Clipping::EbuR103Clip), [[1, 1], [1, 0], [0, 1]]);
        assert_eq!(l.outside(&Clipping::SdiClip), [[0, 0], [1, 0], [0, 1]]);
        assert_eq!(l.outside(&Clipping::NoClip), [[0; 2]; 3]);
        assert_eq!(
            l.bins.each_ref().map(|b| b.iter().sum::<u32>()),
            [2073600, 1036800, 1036800]
        );
    }

    #[test]
    fn column_totals_preserve_full_scale_and_keep_chroma_separate() {
        let mut band = [0xff; 6 * ROW_BYTES];
        assert_eq!(block_sums(&band), [[36828, 18414, 18414]; PROXY_WIDTH]);
        for (row, line) in band.as_chunks_mut::<ROW_BYTES>().0.iter_mut().enumerate() {
            // Saturated Cb, zero Cr, alternating black and full-scale Y.
            let y = if row % 2 == 0 { 0 } else { 1023 };
            for group in line.as_chunks_mut::<16>().0 {
                for (word, codes) in group.as_chunks_mut::<4>().0.iter_mut().zip([
                    [1023u32, y, 0],
                    [y, 1023, y],
                    [0, y, 1023],
                    [y, 0, y],
                ]) {
                    let [a, b, c] = codes;
                    *word = (0xc000_0000 | a | (b << 10) | (c << 20)).to_le_bytes();
                }
            }
        }
        assert_eq!(block_sums(&band), [[18414, 18414, 0]; PROXY_WIDTH]);
    }

    #[test]
    fn display_normalisation_preserves_half_code_boundaries() {
        for code in 0..=255u16 {
            let channel = (f32::from(code) + 0.5) * (876. / 255.) + 64.;
            for c in [
                channel.next_down(),
                channel,
                channel.next_up(),
                -1024.,
                2048.,
            ] {
                let v = c / 1023.;
                let expected = ((v * 1023. - 64.) * (255. / 876.)).round().clamp(0., 255.);
                assert_eq!(f32::from(display_byte(v)), expected);
            }
        }
    }

    #[test]
    fn packed_thumbnail_matches_full_row_reference_including_noisy_padding() {
        let mut seed = 321u32;
        let mut src = vec![0; FRAME_BYTES];
        for word in src.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *word = seed.to_le_bytes();
        }
        let mut proxy = vec![0; PROXY_BYTES];
        thumbnail(&src, &mut proxy).unwrap();
        let mut rgb = vec![0; PROXY_RGB_BYTES];
        thumbnail_rgb(&src, &mut rgb).unwrap();
        let mut small = vec![0xff; SMALL_BYTES];
        small_frame(&src, &mut small).unwrap();
        let mut restored = vec![0; PROXY_RGB_BYTES];
        small_rgb(&small, &mut restored).unwrap();
        let mut pairs = restored.as_chunks::<6>().0.iter();
        assert_eq!(SMALL_BYTES, 161_280);
        let mut lines = small.as_chunks::<SMALL_STRIDE>().0.iter();
        for (bgra, pixel) in proxy.as_chunks::<4>().0.iter().zip(rgb.as_chunks::<3>().0) {
            let [b, g, r, _] = *bgra;
            assert_eq!(*pixel, [r, g, b]);
        }
        let mut row = [0.; WIDTH * 2];
        for (band, pixels) in src
            .as_chunks::<{ 6 * ROW_BYTES }>()
            .0
            .iter()
            .zip(proxy.as_chunks::<{ 4 * PROXY_WIDTH }>().0)
        {
            let mut sums = [[0.; 3]; PROXY_WIDTH];
            for line in band.as_chunks::<ROW_BYTES>().0 {
                unpack(line, &mut row);
                for (i, [cb, y0, cr, y1]) in row.as_chunks::<4>().0.iter().enumerate() {
                    sums[i / 3][0] += y0 + y1;
                    sums[i / 3][1] += cb;
                    sums[i / 3][2] += cr;
                }
            }
            let mut words = lines
                .next()
                .unwrap()
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|w| {
                    assert_eq!(w[3] & 0xc0, 0);
                    unpack_word(w)
                });
            for [a, b] in sums.as_chunks::<2>().0 {
                let cb = ((a[1] + b[1]) / 36.).round();
                let cr = ((a[2] + b[2]) / 36.).round();
                let pair = pairs.next().unwrap();
                for (pixel, y) in pair.as_chunks::<3>().0.iter().zip([a[0], b[0]]) {
                    let reference = to_rgb((y / 36.).round(), cb, cr)
                        .map(|v| ((v * 1023. - 64.) * (255. / 876.)).round().clamp(0., 255.));
                    assert_eq!(pixel.map(f32::from), reference);
                }
                for total in [a[1] + b[1], a[0], a[2] + b[2], b[0]] {
                    assert_eq!(f32::from(words.next().unwrap()), (total / 36.).round());
                }
            }
            assert!(words.all(|code| code == 0));
            for ([y, cb, cr], pixel) in sums.into_iter().zip(pixels.as_chunks::<4>().0) {
                let [r, g, b] = to_rgb(y / 36., cb / 18., cr / 18.)
                    .map(|v| ((v * 1023. - 64.) * (255. / 876.)).round().clamp(0., 255.));
                assert_eq!(pixel.map(f32::from), [b, g, r, 255.]);
            }
        }
    }

    #[test]
    fn thumbnail_preserves_bgra_channel_order_and_averages_whole_blocks() {
        let mut frame = vec![0; FRAME_BYTES];
        let mut row = [0.; WIDTH * 2];
        for pixel in row.as_chunks_mut::<4>().0 {
            *pixel = [409., 250., 960., 250.];
        }
        for line in frame.as_chunks_mut::<ROW_BYTES>().0 {
            pack(&row, line, &Clipping::NoClip);
        }
        for pixel in row.as_chunks_mut::<4>().0 {
            *pixel = [512., 940., 512., 64.];
        }
        for line in &mut frame.as_chunks_mut::<ROW_BYTES>().0[1074..] {
            pack(&row, line, &Clipping::NoClip);
        }
        let mut proxy = vec![0; PROXY_BYTES];
        assert_eq!(
            extrema(&frame).unwrap(),
            [(64, 940), (409, 512), (512, 960)]
        );
        thumbnail(&frame, &mut proxy).unwrap();
        assert_eq!(&proxy[..4], &[0, 0, 255, 255]);
        assert_eq!(&proxy[PROXY_BYTES - 4..], &[128, 128, 128, 255]);
        assert!(thumbnail(&frame[1..], &mut proxy).is_err());
    }

    #[test]
    fn packed_half_codes_match_round_then_clip_in_both_chroma_phases() {
        let mut row = [0.; WIDTH * 2];
        let mut bytes = [0; ROW_BYTES];
        let mut decoded = [0.; WIDTH * 2];
        for mode in [
            Clipping::NoClip,
            Clipping::SdiClip,
            Clipping::NarrowClip,
            Clipping::EbuR103Clip,
        ] {
            let [y, c] = mode.limits();
            for phase in 0..3 {
                for (code, pair) in row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let half = f32::from(u16::try_from(code).unwrap()) + 0.5;
                    pair.fill(match phase {
                        0 => half.next_down(),
                        1 => half,
                        _ => half.next_up(),
                    });
                }
                row[2048..2052].copy_from_slice(&[f32::MIN, f32::MIN, f32::MAX, f32::MAX]);
                pack(&row, &mut bytes, &mode);
                unpack(&bytes, &mut decoded);
                for (i, (&input, &actual)) in row.iter().zip(&decoded).enumerate() {
                    let (lo, hi) = [c, y][i % 2];
                    let expected = input.round().clamp(f32::from(lo), f32::from(hi));
                    assert_eq!(
                        actual.to_bits(),
                        expected.to_bits(),
                        "{mode:?} code {input}"
                    );
                }
            }
        }
    }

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

    fn identity() -> Transform {
        let points = (0..POINTS)
            .map(|i| {
                [i / 1089, i / 33 % 33, i % 33].map(|v| f32::from(u8::try_from(v).unwrap()) / 32.)
            })
            .collect();
        Transform::from_cube(
            "identity".into(),
            Clipping::NoClip,
            Cube::new(points).unwrap(),
        )
    }

    #[test]
    fn chroma_impulses_cross_packed_words_and_processing_boundaries() {
        let transform = identity();
        let mut codes = [512.; WIDTH * 2];
        let mut input = [0; ROW_BYTES];
        let mut out = [0; ROW_BYTES];
        // A co-sited impulse contributes 1/8, 3/4, 1/8 through
        // interpolation and decimation. Only row edges repeat.
        for pos in [0, 2, 3, 31, 32, 63, 64, WIDTH / 2 - 1] {
            codes.fill(512.);
            codes[4 * pos] += 128.;
            codes[4 * pos + 2] -= 64.;
            pack(&codes, &mut input, &Clipping::NoClip);
            transform.row(&input, &mut out).unwrap();
            unpack(&out, &mut codes);
            for (n, pair) in codes.as_chunks::<4>().0.iter().enumerate() {
                let weight = match n.abs_diff(pos) {
                    0 if pos == 0 || pos == WIDTH / 2 - 1 => 7.,
                    0 => 6.,
                    1 => 1.,
                    _ => 0.,
                };
                assert_eq!(
                    *pair,
                    [512. + 16. * weight, 512., 512. - 8. * weight, 512.],
                    "pair {n} with impulse at {pos}"
                );
            }
        }
    }

    #[test]
    fn identity_preserves_extended_neutrals_and_clips_only_at_output() {
        let mut t = identity();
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
