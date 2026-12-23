//! Decode monitor returns directly into GPUI's byte order. Archive images
//! stay RGBA until after resizing, compositing or PNG export.
use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use replay_processing::v210::{PROXY_HEIGHT, PROXY_WIDTH};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

pub fn live(bytes: &[u8]) -> Result<Vec<u8>> {
    // RPL1 contains exactly one complete JPEG from the bridge's encoder.
    ensure!(bytes.ends_with(&[0xff, 0xd9]), "incomplete proxy JPEG");
    let (_, _, pixels) = decode(bytes, ColorSpace::BGRA)?;
    Ok(pixels)
}

pub fn archive(bytes: &[u8]) -> Result<RgbaImage> {
    let (w, h, pixels) = decode(bytes, ColorSpace::RGBA)?;
    RgbaImage::from_raw(w.try_into()?, h.try_into()?, pixels).context("invalid archive image")
}

fn decode(bytes: &[u8], output: ColorSpace) -> Result<(usize, usize, Vec<u8>)> {
    let live = output == ColorSpace::BGRA;
    let (width, height) = if live {
        (PROXY_WIDTH, PROXY_HEIGHT)
    } else {
        (1920, 1080)
    };
    let options = DecoderOptions::default()
        .set_max_width(width)
        .set_max_height(height)
        .set_strict_mode(live)
        .jpeg_set_out_colorspace(output);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers()?;
    let (w, h) = decoder.dimensions().context("missing JPEG dimensions")?;
    if live {
        ensure!((w, h) == (width, height), "invalid proxy dimensions");
    } else {
        ensure!(
            w <= width && h <= height && w * 9 == h * 16,
            "expected a 16:9 proxy up to 1080p"
        );
    }
    if decoder.input_colorspace() == Some(ColorSpace::YCbCr) {
        ensure!(
            decoder.output_colorspace() == Some(output),
            "unexpected JPEG output format"
        );
        let mut pixels = vec![0; w * h * 4];
        decoder.decode_into(&mut pixels)?;
        return Ok((w, h, pixels));
    }
    // Some archive encoders and test producers supply grayscale or RGB.
    let mut pixels = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)?
        .into_rgba8()
        .into_raw();
    if live {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
    }
    Ok((w, h, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};

    fn picture(w: u32, h: u32, color: ExtendedColorType) -> Vec<u8> {
        let mut encoded = Vec::new();
        let data = (0..w * h * u32::from(color.channel_count()))
            .map(|i| i.wrapping_mul(131) as u8)
            .collect::<Vec<_>>();
        JpegEncoder::new_with_quality(&mut encoded, 78)
            .encode(&data, w, h, color)
            .unwrap();
        encoded
    }

    #[test]
    fn scaled_returns_preserve_all_channels_and_export_order() {
        for color in [ExtendedColorType::Rgb8, ExtendedColorType::L8] {
            let bytes = picture(320, 180, color);
            let expected = image::load_from_memory(&bytes).unwrap().into_rgba8();
            assert!(archive(&bytes).unwrap() == expected);
            let pixels = live(&bytes).unwrap();
            assert_eq!(pixels.len(), expected.len());
            for (pixel, rgba) in pixels.as_chunks::<4>().0.iter().zip(expected.pixels()) {
                assert_eq!(*pixel, [rgba[2], rgba[1], rgba[0], 255]);
            }
        }
    }

    #[test]
    fn reject_partial_and_mis_sized_returns() {
        let mut bytes = picture(320, 180, ExtendedColorType::Rgb8);
        bytes.truncate(bytes.len() - 2);
        assert!(live(&bytes).is_err());
        let small = picture(160, 90, ExtendedColorType::Rgb8);
        assert!(live(&small).is_err());
        assert!(archive(&small).is_ok());
        assert!(archive(&picture(320, 181, ExtendedColorType::Rgb8)).is_err());
    }
}
