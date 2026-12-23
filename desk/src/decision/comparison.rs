//! Original camera stills for the first output where the edits differ.
use super::Offer;
use crate::{MUTED, preview_image};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::{RenderImage, div, prelude::*, px, rgb};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
pub(super) struct Pair {
    source: u64,
    cameras: [u8; 2],
    #[serde(deserialize_with = "pictures")]
    jpeg_base64: [Option<Arc<RenderImage>>; 2],
}

fn pictures<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<[Option<Arc<RenderImage>>; 2], D::Error> {
    Ok(<[Option<String>; 2]>::deserialize(d)?.map(|s| {
        let bytes = STANDARD.decode(s?).ok()?;
        if bytes.len() > 44 * 1024 {
            return None;
        }
        preview_image::decode(&bytes).ok()
    }))
}

impl Pair {
    pub(super) fn matches(&self, o: &Offer) -> bool {
        self.source < o.entry
            && self.cameras == [false, true].map(|new| o.angle(new, o.first_change) as u8 - b'A')
    }

    pub(super) fn render(&self) -> impl IntoElement {
        let mut row = div().flex().justify_between().px_4();
        for (i, label) in ["Original", "Proposed"].into_iter().enumerate() {
            let frame = div()
                .w(px(320.))
                .h(px(180.))
                .bg(rgb(0x172331))
                .flex()
                .justify_center()
                .items_center();
            let frame = match &self.jpeg_base64[i] {
                Some(image) => frame.child(preview_image::paint(image.clone())),
                None => frame.child("Camera proxy unavailable"),
            };
            let camera = char::from(b'A' + self.cameras[i]);
            row = row.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(format!(
                        "{label}  ·  {camera}  ·  Camera proxy #{}",
                        self.source
                    ))
                    .child(frame),
            );
        }
        row
    }
}
