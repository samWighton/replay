//! The picture bridge's v210 → 320×180 JPEG path, also used by load trials.
use anyhow::Result;
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use replay_processing::v210;

pub fn encode(frame: &[u8], pixels: &mut Vec<u8>) -> Result<Vec<u8>> {
    pixels.resize(v210::PROXY_RGB_BYTES, 0);
    v210::thumbnail_rgb(frame, pixels)?;
    let mut jpeg = Vec::with_capacity(16 * 1024);
    JpegEncoder::new_with_quality(&mut jpeg, 78).encode(
        pixels,
        v210::PROXY_WIDTH.try_into()?,
        v210::PROXY_HEIGHT.try_into()?,
        ExtendedColorType::Rgb8,
    )?;
    Ok(jpeg)
}
