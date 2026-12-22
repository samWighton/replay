//! Review a local picture without opening a session or publishing media.
use super::{AMBER, MINT, MUTED};
use anyhow::{Context as _, Result};
use gpui::{
    App, Application, Bounds, Context, RenderImage, Window, WindowBounds, WindowOptions, div, img,
    prelude::*, px, rgb, size,
};
use image::{Frame, ImageEncoder, RgbaImage};
use replay_processing::{
    clf,
    v210::{self, FRAME_BYTES, PROXY_BYTES, PROXY_HEIGHT, PROXY_WIDTH},
};
use std::{fs::File, io::Read, path::Path, sync::Arc};

pub(crate) struct Still {
    pixels: Arc<RenderImage>,
    waveform: Arc<RenderImage>,
    levels: String,
    excursions: String,
    outside_sdi: bool,
}

impl Still {
    pub(crate) fn new(frame: &[u8]) -> Result<Self> {
        let image = |render: fn(&[u8], &mut [u8]) -> Result<()>| -> Result<Arc<RenderImage>> {
            let mut bgra = vec![0; PROXY_BYTES];
            render(frame, &mut bgra)?;
            // RenderImage expects BGRA bytes even though image calls this RGBA.
            let image =
                RgbaImage::from_raw(PROXY_WIDTH.try_into()?, PROXY_HEIGHT.try_into()?, bgra)
                    .context("invalid monitor image")?;
            Ok(Arc::new(RenderImage::new(vec![Frame::new(image)])))
        };
        let stats = v210::levels(frame)?;
        let [(y0, y1), (u0, u1), (v0, v1)] = stats.extrema();
        let [y, cb, cr] = stats
            .outside(&clf::Clipping::NarrowClip)
            .map(|[a, b]| a + b);
        let sdi: u32 = stats
            .outside(&clf::Clipping::SdiClip)
            .into_iter()
            .flatten()
            .sum();
        let excursions =
            format!("Outside narrow: Y′ {y}  Cb {cb}  Cr {cr}   ·   Outside SDI: {sdi}");
        let levels = format!("Y′  {y0}–{y1}      Cb  {u0}–{u1}      Cr  {v0}–{v1}");
        Ok(Self {
            pixels: image(v210::thumbnail)?,
            waveform: image(v210::waveform)?,
            levels,
            excursions,
            outside_sdi: sdi != 0,
        })
    }

    fn counts(&self) -> gpui::Div {
        div()
            .text_sm()
            .text_color(rgb(if self.outside_sdi { AMBER } else { MUTED }))
            .child(self.excursions.clone())
    }

    fn scope(&self) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .text_sm()
            .text_color(rgb(MUTED))
            .child("Y′ waveform   ·   64–940   ·   amber outside")
            .child(
                img(self.waveform.clone())
                    .w_full()
                    .h(px(180.))
                    .object_fit(gpui::ObjectFit::Contain),
            )
    }

    pub(crate) fn monitor(&self) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                img(self.pixels.clone())
                    .w_full()
                    .h(px(180.))
                    .object_fit(gpui::ObjectFit::Contain),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(self.levels.clone()),
            )
            .child(self.counts())
            .child(self.scope())
    }

    fn view(&self, label: &'static str, accent: u32) -> gpui::Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .child(div().text_color(rgb(accent)).child(label))
            .child(
                img(self.pixels.clone())
                    .w_full()
                    .h(px(220.))
                    .object_fit(gpui::ObjectFit::Contain),
            )
            .child(self.levels.clone())
            .child(self.counts())
            .child(self.scope())
    }
}

struct Comparison {
    original: Still,
    graded: Still,
    description: String,
}

impl Comparison {
    fn load(clf_path: &Path, frame_path: &Path) -> Result<Self> {
        let transform = clf::load(clf_path)?;
        let mut src = vec![0; FRAME_BYTES];
        File::open(frame_path)?
            .read_exact(&mut src)
            .context("expected at least one 1920×1080 v210 picture")?;
        let mut dst = vec![0; FRAME_BYTES];
        transform.frame(&src, &mut dst)?;
        let [before, after] = transform
            .curves()
            .map(|curve| curve.map_or(String::new(), |[n, c]| format!("1D {n}×{c}")));
        let chain = [before, "3D 33³".into(), after]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" → ");
        let warning = if transform.has_uuid_syntax() {
            ""
        } else {
            "  /  non-UUID id"
        };
        Ok(Self {
            original: Still::new(&src)?,
            graded: Still::new(&dst)?,
            description: format!(
                "{}   /   {chain}   /   {:?}{warning}",
                transform.id, transform.clipping
            ),
        })
    }
}

impl Render for Comparison {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(0x0e151e)).text_color(rgb(0xebf1f8)).flex().flex_col().p_6().gap_5()
            .child(div().text_xl().child("DMF   /   REPLAY      •      LUT33 comparison   /   OFFLINE"))
            .child(self.description.clone())
            .child(div().flex().gap_4()
                .child(self.original.view("INPUT   /   BT.709",AMBER))
                .child(self.graded.view("OUTPUT   /   BT.709",MINT)))
            .child(div().text_color(rgb(MUTED)).child("10-bit extrema from the full frame. Thumbnails are scaled to display range, not reference colour."))
    }
}

/// Export the two actual desk images, without a display or window chrome.
pub fn export(clf: &Path, frame: &Path, waveform: bool) -> Result<()> {
    let pair = Comparison::load(clf, frame)?;
    png(&pair.original, Some(&pair.graded), waveform)?;
    eprintln!(
        "Input: {}  {}\nOutput: {}  {}",
        pair.original.levels, pair.original.excursions, pair.graded.levels, pair.graded.excursions
    );
    Ok(())
}

pub(crate) fn png(first: &Still, second: Option<&Still>, waveform: bool) -> Result<()> {
    let count = 1 + usize::from(second.is_some());
    let mut pixels = Vec::with_capacity(count * PROXY_BYTES);
    for y in 0..PROXY_HEIGHT {
        let start = y * PROXY_WIDTH * 4;
        for still in std::iter::once(first).chain(second) {
            let source = if waveform {
                &still.waveform
            } else {
                &still.pixels
            };
            let image = source.as_bytes(0).context("missing image")?;
            pixels.extend_from_slice(&image[start..start + PROXY_WIDTH * 4]);
        }
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    image::codecs::png::PngEncoder::new(std::io::stdout().lock()).write_image(
        &pixels,
        (count * PROXY_WIDTH).try_into()?,
        PROXY_HEIGHT.try_into()?,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(())
}

pub fn open(clf: &Path, frame: &Path) -> Result<()> {
    let comparison = Comparison::load(clf, frame)?;
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1120.), px(760.)), cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| comparison),
        )
        .expect("open LUT comparison");
        cx.activate(true);
    });
    Ok(())
}
