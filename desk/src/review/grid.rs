use super::{Action, MINT, MUTED, Viewer};
use super::{Remote, Review, Selection, decode, render_image};
use anyhow::{Context as _, Result, ensure};
use gpui::RenderImage;
use gpui::{Context, div, img, prelude::*, px, rgb};
use image::{RgbaImage, imageops};
use std::sync::Arc;

pub(super) fn picker(
    slot: usize,
    tiles: &Grid,
    r: &Review,
    shown: Selection,
    cx: &Context<Viewer>,
) -> gpui::Div {
    let mut picker = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_color(rgb(MUTED)).child(format!(
            "Choose {} camera   ·   Frame {}   ·   Esc to cancel",
            ["left", "right"][slot],
            shown.tick
        )));
    for (y, group) in tiles.chunks(4).enumerate() {
        let mut line = div().flex().flex_none().gap_2();
        for (x, tile) in group.iter().enumerate() {
            let i = y * 4 + x;
            let mut panel = div()
                .id(("camera", i))
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .justify_center()
                .relative()
                .h(px(136.))
                .overflow_hidden()
                .bg(rgb(0x060a10))
                .cursor_pointer()
                .border_1()
                .border_color(rgb(if shown.angles[slot] == i {
                    MINT
                } else {
                    0x223243
                }))
                .hover(|s| s.border_color(rgb(0xffffff)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.pick_target == Some(slot) && v.picker.is_some() && v.visible() == shown {
                        v.request(Action::Angle(slot, i), cx);
                    }
                }));
            if let Some(image) = tile {
                panel = panel.child(
                    img(image.clone())
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                );
            } else {
                panel = panel.child("Unavailable");
            }
            line = line.child(
                panel.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .px_2()
                        .bg(rgb(0x0e151e))
                        .child(format!("{}   {}", i + 1, r.angles[i])),
                ),
            );
        }
        picker = picker.child(line);
    }
    picker
}

pub(super) type Grid = Vec<Option<Arc<RenderImage>>>;

fn selections(tick: u64, count: usize) -> Vec<Selection> {
    (0..count)
        .step_by(2)
        .map(|i| Selection {
            tick,
            angles: [i, (i + 1) % count],
        })
        .collect()
}

/// Issue a single bounded batch. For an odd angle count the final pair
/// repeats camera zero; never display that duplicate as a ninth tile.
pub(super) fn fetch(remote: &Remote, r: &Review, tick: u64) -> Result<Vec<Option<RgbaImage>>> {
    let targets = selections(tick, r.angles.len());
    let mut lines = vec![];
    for &target in &targets {
        r.validate(target)?;
        let [a, b] = target.angles;
        lines.push(format!("pair {} {tick} {a} {b}", r.id));
    }
    let packets = remote.review_batch(&lines)?;
    let mut tiles = vec![];
    for (packet, target) in packets.into_iter().zip(targets) {
        ensure!(
            serde_json::from_slice::<Selection>(&packet.report)? == target,
            "wrong overview selection"
        );
        for bytes in packet.images {
            if tiles.len() < r.angles.len() {
                tiles.push(decode(bytes)?.map(|source| {
                    imageops::resize(&source, 320, 180, imageops::FilterType::Triangle)
                }));
            }
        }
    }
    Ok(tiles)
}

pub(super) fn display(remote: &Remote, r: &Review, tick: u64) -> Result<Grid> {
    Ok(fetch(remote, r, tick)?
        .into_iter()
        .map(|tile| tile.map(render_image))
        .collect())
}

pub(super) fn export(remote: &Remote, r: &Review, tick: u64) -> Result<()> {
    let tiles = fetch(remote, r, tick)?;
    let mut sheet = RgbaImage::new(1280, u32::try_from(tiles.len().div_ceil(4))? * 180);
    for (i, tile) in tiles.into_iter().enumerate() {
        let image = tile.with_context(|| format!("Missing {} at {tick}", r.angles[i]))?;
        imageops::replace(
            &mut sheet,
            &image,
            i64::try_from(i % 4)? * 320,
            i64::try_from(i / 4)? * 180,
        );
    }
    eprintln!("Tick {tick} · {}", r.angles.join(" / "));
    sheet.write_with_encoder(image::codecs::png::PngEncoder::new(
        std::io::stdout().lock(),
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_layout_fits_one_batch_and_preserves_camera_order() {
        for count in 2..=8 {
            let pairs = selections(42, count);
            assert!(pairs.len() <= 4);
            assert!(
                pairs
                    .iter()
                    .all(|p| p.angles[0] != p.angles[1] && p.tick == 42)
            );
            assert!(pairs.iter().flat_map(|s| s.angles).take(count).eq(0..count));
        }
    }
}
