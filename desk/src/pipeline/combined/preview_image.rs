//! Bilinear filtering can sample the adjacent atlas tile when scaling
//! up a JPEG. Extend its edge pixels by one texel on all four sides.
use gpui::{ContentMask, ObjectFit, RenderImage, Styled, canvas, size};
use image::{Frame, RgbaImage};
use replay_processing::v210::{PROXY_HEIGHT as H, PROXY_WIDTH as W};
use std::sync::Arc;

const STRIDE: usize = (W + 2) * 4;

fn extend(source: &[u8]) -> Vec<u8> {
    let mut pixels = vec![0; STRIDE * (H + 2)];
    for (src, dst) in source
        .as_chunks::<{ W * 4 }>()
        .0
        .iter()
        .zip(pixels[STRIDE..].as_chunks_mut::<STRIDE>().0)
    {
        dst[..4].copy_from_slice(&src[..4]);
        dst[4..STRIDE - 4].copy_from_slice(src);
        dst[STRIDE - 4..].copy_from_slice(&src[src.len() - 4..]);
    }
    pixels.copy_within(STRIDE..2 * STRIDE, 0);
    pixels.copy_within(H * STRIDE..(H + 1) * STRIDE, (H + 1) * STRIDE);
    pixels
}

pub(in super::super) fn decode(bytes: &[u8]) -> anyhow::Result<Arc<RenderImage>> {
    let pixels = crate::jpeg::live(bytes)?;
    anyhow::ensure!(pixels.len() == W * H * 4, "Unexpected monitor size");
    let image = RgbaImage::from_raw((W + 2) as u32, (H + 2) as u32, extend(&pixels))
        .expect("fixed padded proxy size");
    Ok(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

pub(super) fn paint(image: Arc<RenderImage>) -> impl gpui::IntoElement {
    canvas(
        |_, _, _| (),
        move |area, (), window, _| {
            let bounds = ObjectFit::Contain.get_bounds(area, size(W.into(), H.into()));
            let padded = bounds.dilate(bounds.size.width / W as f32);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if let Err(e) = window.paint_image(padded, Default::default(), image, 0, false) {
                    eprintln!("Failed to display monitor JPEG: {e}");
                }
            });
        },
    )
    .size_full()
}

#[test]
fn every_interior_pixel_and_clamped_edge_is_preserved() {
    let raw: Vec<_> = (0..W * H).flat_map(|n| (n as u32).to_le_bytes()).collect();
    let pixels = extend(&raw);
    for y in 0..H + 2 {
        for x in 0..W + 2 {
            let src = ((y.clamp(1, H) - 1) * W + x.clamp(1, W) - 1) * 4;
            let dst = y * STRIDE + x * 4;
            assert_eq!(&pixels[dst..dst + 4], &raw[src..src + 4]);
        }
    }
}
