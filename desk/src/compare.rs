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

#[derive(Clone, Copy)]
pub enum Panel {
    Picture,
    Waveform,
    Vectorscope,
}

impl Panel {
    pub fn parse(flag: &std::ffi::OsStr) -> Option<Self> {
        match flag.to_str()? {
            "--png" => Some(Self::Picture),
            "--waveform" => Some(Self::Waveform),
            "--vectorscope" => Some(Self::Vectorscope),
            _ => None,
        }
    }
}

pub(crate) struct Still {
    pixels: Arc<RenderImage>,
    waveform: Arc<RenderImage>,
    vectorscope: Arc<RenderImage>,
    levels: String,
    excursions: String,
    warn: bool,
    pub(crate) declared: Option<(&'static str, u32)>,
}

pub(crate) fn image_from_bgra(bgra: Vec<u8>) -> Result<Arc<RenderImage>> {
    // RenderImage expects BGRA bytes even though image calls this RGBA.
    let image = RgbaImage::from_raw(PROXY_WIDTH.try_into()?, PROXY_HEIGHT.try_into()?, bgra)
        .context("invalid monitor image")?;
    Ok(Arc::new(RenderImage::new(vec![Frame::new(image)])))
}

impl Still {
    pub(crate) fn new(frame: &[u8]) -> Result<Self> {
        Self::with_clipping(frame, None)
    }

    pub(crate) fn with_clipping(frame: &[u8], mode: Option<&clf::Clipping>) -> Result<Self> {
        let image = |render: fn(&[u8], &mut [u8]) -> Result<()>| -> Result<Arc<RenderImage>> {
            let mut bgra = vec![0; PROXY_BYTES];
            render(frame, &mut bgra)?;
            image_from_bgra(bgra)
        };
        let stats = v210::levels(frame)?;
        let declared = mode.map(|m| {
            (
                m.token(),
                stats.outside(m).into_iter().flatten().sum::<u32>(),
            )
        });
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
            vectorscope: image(v210::vectorscope)?,
            levels,
            excursions,
            warn: sdi != 0 || declared.is_some_and(|(_, n)| n != 0),
            declared,
        })
    }

    fn counts(&self) -> gpui::Div {
        div()
            .text_sm()
            .flex()
            .flex_col()
            .text_color(rgb(if self.warn { AMBER } else { MUTED }))
            .child(self.excursions.clone())
            .when_some(self.declared, |row, (mode, n)| {
                row.child(format!("Outside declared {mode}: {n} samples"))
            })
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
            .child("Cb →   Cr ↑   ·   75% targets   ·   amber outside 64–960")
            .child(
                img(self.vectorscope.clone())
                    .w_full()
                    .h(px(180.))
                    .object_fit(gpui::ObjectFit::Contain),
            )
    }

    pub(crate) fn pixels(&self) -> &Arc<RenderImage> {
        &self.pixels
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
    residual: Option<(Arc<RenderImage>, v210::Differences)>,
}

pub(crate) fn read_picture(path: &Path) -> Result<Vec<u8>> {
    let mut src = vec![0; FRAME_BYTES];
    File::open(path)?
        .read_exact(&mut src)
        .context("expected at least one 1920×1080 v210 picture")?;
    Ok(src)
}

impl Comparison {
    fn load(clf_path: &Path, frame_path: &Path) -> Result<Self> {
        let transform = clf::load(clf_path)?;
        let src = read_picture(frame_path)?;
        let mut dst = vec![0; FRAME_BYTES];
        transform.frame(&src, &mut dst)?;
        let [before, after] = transform
            .curves()
            .map(|curve| curve.map_or(String::new(), |[n, c]| format!("1D {n}×{c}")));
        let chain = [before, format!("3D {}³", transform.edge()), after]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" → ");
        let warning = transform
            .warning()
            .map_or_else(String::new, |w| format!("  /  {w}"));
        let title = transform
            .description()
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Ok(Self {
            original: Still::new(&src)?,
            graded: Still::with_clipping(&dst, Some(&transform.clipping))?,
            residual: None,
            description: format!(
                "{title}   /   {}   /   {chain}   /   {:?}{warning}",
                transform.id, transform.clipping
            ),
        })
    }
}

impl Render for Comparison {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("picture-review")
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(0x0e151e))
            .text_color(rgb(0xebf1f8))
            .flex()
            .flex_col()
            .p_6()
            .gap_5();
        if let Some((map, stats)) = &self.residual {
            let mut panel =
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_3()
                    .child("PEAK CHANGE   /   6×6 blocks")
                    .child(div().text_sm().child(format!(
                        "{}   ·   {} words with changed padding",
                        stats.change_kind().replace('_', " "),
                        stats.padding_words_changed
                    )))
                    .child(
                        img(map.clone())
                            .w_full()
                            .h(px(220.))
                            .object_fit(gpui::ObjectFit::Contain),
                    )
                    .child(div().text_sm().child(
                        "Dark 0   ·   Blue 1   ·   Teal 2–4   ·   Amber 5–16   ·   Red 17+",
                    ));
            for (i, label) in ["Y′", "Cb", "Cr"].into_iter().enumerate() {
                let peak = stats.peak_xy[i].zip(stats.peak_codes[i]).map_or_else(
                    || "unchanged".into(),
                    |([x, y], [a, b])| {
                        format!("Peak {} at ({x}, {y})   ·   {a} → {b}", stats.maximum[i])
                    },
                );
                panel = panel
                    .child(format!(
                        "{label}   ·   mean |Δ| {:.3}   ·   bias {:+.4}",
                        stats.mean[i], stats.bias[i]
                    ))
                    .child(div().text_sm().child(peak))
                    .child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                        "{} samples changed by more than 1",
                        stats.over_one[i]
                    )));
            }
            return root
                .child(
                    div()
                        .text_xl()
                        .child("DMF   /   REPLAY      •      Picture differences   /   OFFLINE"),
                )
                .child(self.description.clone())
                .child(
                    div()
                        .flex()
                        .gap_4()
                        .child(self.original.view("REFERENCE", AMBER))
                        .child(self.graded.view("CANDIDATE", MINT))
                        .child(panel),
                );
        }
        root
            .child(div().text_xl().child("DMF   /   REPLAY      •      Broadcast LUT comparison   /   OFFLINE"))
            .child(self.description.clone())
            .child(div().flex().gap_4()
                .child(self.original.view("INPUT   /   BT.709",AMBER))
                .child(self.graded.view("OUTPUT   /   BT.709",MINT)))
            .child(div().text_color(rgb(MUTED)).child("10-bit extrema from the full frame. Thumbnails are scaled to display range, not reference colour."))
    }
}

/// Export the two actual desk images, without a display or window chrome.
pub fn export(clf: &Path, frame: &Path, panel: Panel) -> Result<()> {
    let pair = Comparison::load(clf, frame)?;
    png(&pair.original, Some(&pair.graded), panel)?;
    eprintln!(
        "Input: {}  {}\nOutput: {}  {}",
        pair.original.levels, pair.original.excursions, pair.graded.levels, pair.graded.excursions
    );
    Ok(())
}

pub(crate) fn png(first: &Still, second: Option<&Still>, panel: Panel) -> Result<()> {
    let images: Vec<_> = std::iter::once(first)
        .chain(second)
        .map(|still| match panel {
            Panel::Waveform => &still.waveform,
            Panel::Vectorscope => &still.vectorscope,
            Panel::Picture => &still.pixels,
        })
        .collect();
    png_strip(&images)
}

pub(crate) fn png_strip(images: &[&Arc<RenderImage>]) -> Result<()> {
    let count = images.len();
    let mut pixels = Vec::with_capacity(count * PROXY_BYTES);
    for y in 0..PROXY_HEIGHT {
        let start = y * PROXY_WIDTH * 4;
        for source in images {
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
    show(Comparison::load(clf, frame)?)
}

pub fn diff(reference: &Path, candidate: &Path, export: bool) -> Result<()> {
    let a = read_picture(reference)?;
    let b = read_picture(candidate)?;
    show_diff(
        &a,
        &b,
        export,
        "Absolute differences in 10-bit codes   ·   Coordinates from top left, starting at (0, 0)"
            .into(),
    )
}

pub fn show_diff(a: &[u8], b: &[u8], export: bool, description: String) -> Result<()> {
    let mut bgra = vec![0; PROXY_BYTES];
    let stats = v210::difference_map(a, b, &mut bgra)?;
    let map = image_from_bgra(bgra)?;
    let original = Still::new(a)?;
    let graded = Still::new(b)?;
    if export {
        png_strip(&[&original.pixels, &graded.pixels, &map])?;
        eprintln!("{}", stats.report());
        return Ok(());
    }
    show(Comparison {
        original,
        graded,
        residual: Some((map, stats)),
        description,
    })
}

fn show(comparison: Comparison) -> Result<()> {
    Application::new().run(move |cx: &mut App| {
        let width = if comparison.residual.is_some() {
            1320.
        } else {
            1120.
        };
        let bounds = Bounds::centered(None, size(px(width), px(760.)), cx);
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
