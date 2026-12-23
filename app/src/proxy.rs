//! The picture bridge's v210 → 320×180 JPEG path, also used by load trials.
use anyhow::Result;
#[cfg(any(not(feature = "native-jpeg"), test))]
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use replay_processing::v210;

pub fn encode(frame: &[u8], pixels: &mut Vec<u8>) -> Result<Vec<u8>> {
    let mut jpeg = Vec::new();
    encode_into(frame, pixels, &mut jpeg)?;
    Ok(jpeg)
}

/// Reuse a lane's RGB and output allocations only after the previous
/// reply has been consumed. A failed conversion leaves no old JPEG.
pub fn encode_into(frame: &[u8], pixels: &mut Vec<u8>, jpeg: &mut Vec<u8>) -> Result<()> {
    jpeg.clear();
    pixels.resize(v210::PROXY_RGB_BYTES, 0);
    if frame.len() == v210::SMALL_BYTES {
        v210::small_rgb(frame, pixels)?;
    } else {
        v210::thumbnail_rgb(frame, pixels)?;
    }
    #[cfg(feature = "native-jpeg")]
    {
        native(pixels, jpeg, replay_processing::proxy::MAX_JPEG)
    }
    #[cfg(not(feature = "native-jpeg"))]
    portable(pixels, jpeg)
}

#[cfg(any(not(feature = "native-jpeg"), test))]
fn portable(pixels: &[u8], jpeg: &mut Vec<u8>) -> Result<()> {
    jpeg.reserve(16 * 1024);
    if let Err(error) = JpegEncoder::new_with_quality(&mut *jpeg, 78).encode(
        pixels,
        v210::PROXY_WIDTH.try_into()?,
        v210::PROXY_HEIGHT.try_into()?,
        ExtendedColorType::Rgb8,
    ) {
        jpeg.clear();
        return Err(error.into());
    }
    Ok(())
}

#[cfg(feature = "native-jpeg")]
fn native(pixels: &[u8], jpeg: &mut Vec<u8>, capacity: usize) -> Result<()> {
    unsafe extern "C" {
        fn replay_proxy_jpeg(rgb: *const u8, len: usize, out: *mut u8, capacity: usize) -> usize;
    }
    jpeg.clear();
    jpeg.reserve(capacity);
    // SAFETY: the C adapter checks input length, writes only within the
    // supplied allocation and returns the initialized prefix or zero.
    let n =
        unsafe { replay_proxy_jpeg(pixels.as_ptr(), pixels.len(), jpeg.as_mut_ptr(), capacity) };
    anyhow::ensure!((1..=capacity).contains(&n), "native JPEG encoding failed");
    // SAFETY: the successful encoder initialized exactly n bytes.
    unsafe { jpeg.set_len(n) };
    Ok(())
}

#[test]
#[cfg(feature = "native-jpeg")]
fn bounded_destination_failure_is_recoverable() {
    let mut rgb = vec![0; v210::PROXY_RGB_BYTES];
    rgb.as_chunks_mut::<3>().0.fill([210, 120, 30]);
    let mut jpeg = Vec::new();
    assert!(native(&rgb, &mut jpeg, 32).is_err());
    assert!(native(&rgb[1..], &mut jpeg, 1024).is_err());
    native(&rgb, &mut jpeg, replay_processing::proxy::MAX_JPEG).unwrap();
    let decoded = image::load_from_memory(&jpeg).unwrap().into_rgb8();
    assert_eq!(decoded.dimensions(), (320, 180));
    assert!(decoded.pixels().all(|p| {
        p.0.into_iter()
            .zip([210, 120, 30])
            .all(|(a, b)| a.abs_diff(b) <= 3)
    }));
}

#[test]
#[cfg(feature = "native-jpeg")]
#[ignore = "compare both JPEG paths against the same RGB thumbnails; set REPLAY_PROXY_FRAME"]
fn compare_proxy_quality() -> Result<()> {
    use std::io::Read;
    let mut file = std::fs::File::open(std::env::var("REPLAY_PROXY_FRAME")?)?;
    let bytes = file.metadata()?.len();
    let count = bytes / v210::FRAME_BYTES as u64;
    anyhow::ensure!((1..=8).contains(&count) && bytes.is_multiple_of(v210::FRAME_BYTES as u64));
    let mut frame = vec![0; v210::FRAME_BYTES];
    let mut rgb = Vec::new();
    for i in 0..count {
        file.read_exact(&mut frame)?;
        let accelerated = encode(&frame, &mut rgb)?;
        let mut reference = Vec::new();
        portable(&rgb, &mut reference)?;
        for (backend, jpeg) in [("image", reference), ("libjpeg", accelerated)] {
            let decoded = image::load_from_memory(&jpeg)?.into_rgb8();
            anyhow::ensure!(decoded.dimensions() == (320, 180));
            let squared: u64 = decoded
                .as_raw()
                .iter()
                .zip(&rgb)
                .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
                .sum();
            let psnr = 10. * (255. * 255. * rgb.len() as f64 / squared as f64).log10();
            eprintln!(
                "frame={i} backend={backend} bytes={} squared_error={squared} rgb_psnr_db={psnr:.3}",
                jpeg.len()
            );
        }
    }
    Ok(())
}
