//! Read-only frame review. Keep the displayed identity with its pictures,
//! and coalesce navigation while a previous request is still outstanding.
use crate::{AMBER, MINT, MUTED, remote::Remote};
use anyhow::{Context as _, Result, ensure};
use gpui::{
    App, Application, Bounds, Context, RenderImage, Window, WindowBounds, WindowOptions, div, img,
    prelude::*, px, rgb, size,
};
use image::{Frame, ImageDecoder, RgbaImage};
use replay_processing::proxy::{Review, Selection};
use std::{ffi::OsString, io::Cursor, sync::Arc};
mod cut;
mod grid;
mod history;
mod proof;
mod timeline;
use cut::{Cut, Mark};

struct Pair {
    selection: Selection,
    images: [Option<RgbaImage>; 2],
}

fn decode(bytes: Vec<u8>) -> Result<Option<RgbaImage>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes))?;
    let (w, h) = decoder.dimensions();
    ensure!(
        w <= 1920 && h <= 1080 && w * 9 == h * 16,
        "expected a 16:9 proxy up to 1080p"
    );
    Ok(Some(
        image::DynamicImage::from_decoder(decoder)?.into_rgba8(),
    ))
}

impl Pair {
    fn fetch(remote: &Remote, r: &Review, selection: Selection) -> Result<Self> {
        r.validate(selection)?;
        let Selection {
            tick,
            angles: [a, b],
        } = selection;
        let packet = remote.review(&format!("pair {} {tick} {a} {b}", r.id))?;
        ensure!(
            serde_json::from_slice::<Selection>(&packet.report)? == selection,
            "wrong review selection"
        );
        let [a, b] = packet.images;
        Ok(Self {
            selection,
            images: [decode(a)?, decode(b)?],
        })
    }
    fn export(self) -> Result<()> {
        let [a, b] = self.images;
        let a = a.context("left angle unavailable")?;
        let b = b.context("right angle unavailable")?;
        ensure!(a.dimensions() == b.dimensions(), "mismatched proxy sizes");
        let mut strip = RgbaImage::new(a.width() * 2, a.height());
        image::imageops::replace(&mut strip, &a, 0, 0);
        image::imageops::replace(&mut strip, &b, i64::from(a.width()), 0);
        eprintln!("Review {:?}", self.selection);
        strip.write_with_encoder(image::codecs::png::PngEncoder::new(
            std::io::stdout().lock(),
        ))?;
        Ok(())
    }
}

struct Displayed {
    selection: Selection,
    images: [Option<Arc<RenderImage>>; 2],
}
impl From<Pair> for Displayed {
    fn from(pair: Pair) -> Self {
        Self {
            selection: pair.selection,
            images: pair.images.map(|image| image.map(render_image)),
        }
    }
}

fn render_image(mut pixels: RgbaImage) -> Arc<RenderImage> {
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2)
    }
    Arc::new(RenderImage::new(vec![Frame::new(pixels)]))
}

struct Viewer {
    history: history::History,
    focus: gpui::FocusHandle,
    remote: Arc<Remote>,
    archive: Arc<Review>,
    shown: Displayed,
    wanted: Selection,
    pending: bool,
    error: Option<String>,
    cut: Cut,
    edits: cut::Edits,
    notice: String,
    picker: Option<(u64, grid::Grid)>,
    pick_target: Option<usize>,
    marks: Vec<u64>,
    proof: Option<proof::Proof>,
}

#[derive(Clone, Copy)]
enum Action {
    Step(i64),
    Seek(u64),
    Angle(usize, usize),
    Swap,
    Retry,
    Mark(Mark),
    Copy,
    Paste,
    Recall(Selection),
    Pick(usize),
    Close,
    Bookmark,
    Proof,
}

fn navigate(mut s: Selection, r: &Review, action: Action) -> Selection {
    match action {
        Action::Step(n) => s.tick = s.tick.saturating_add_signed(n).clamp(r.first, r.end - 1),
        Action::Seek(t) => s.tick = t,
        Action::Angle(slot, i) if s.angles[1 - slot] != i => s.angles[slot] = i,
        Action::Angle(..) | Action::Swap => s.angles.swap(0, 1),
        Action::Recall(target) => s = target,
        _ => {}
    }
    s
}

impl Viewer {
    fn visible(&self) -> Selection {
        let mut s = self.shown.selection;
        if let Some((tick, _)) = &self.picker {
            s.tick = *tick
        }
        s
    }

    fn drop_picker(&mut self, cx: &mut Context<Self>) {
        if let Some((_, tiles)) = self.picker.take() {
            for image in tiles.into_iter().flatten() {
                cx.drop_image(image, None)
            }
        }
    }
    fn key(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let m = key.modifiers;
        if key.key == "z"
            && !m.alt
            && !(m.platform && m.control)
            && self.proof.is_none()
            && self.pick_target.is_none()
        {
            if !event.is_held {
                self.notice = self.edits.restore(&mut self.cut, m.shift).into();
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if m.platform || m.control || m.alt {
            return;
        }
        if self.proof.is_some() {
            match key.key.as_str() {
                "escape" | "v" if !event.is_held => self.request(Action::Close, cx),
                "1" | "2" | "3" | "4" if !event.is_held => {
                    let index = usize::from(key.key.as_bytes()[0] - b'1');
                    self.open_boundary(index, cx);
                }
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        let step = if m.shift { 10 } else { 1 };
        let c = self.cut;
        let action = match key.key.as_str() {
            "v" if !event.is_held => Action::Proof,
            "m" if m.shift => match self.marks.last() {
                Some(t) => Action::Seek(*t),
                None => return,
            },
            "m" => Action::Bookmark,
            "[" | "]" => {
                let earlier = key.key == "[";
                let here = self.wanted.tick;
                let Some(&tick) = self
                    .marks
                    .iter()
                    .chain(self.archive.markers.iter().map(|m| &m.0))
                    .filter(|&&t| if earlier { t < here } else { t > here })
                    .min_by_key(|&&t| here.abs_diff(t))
                else {
                    return;
                };
                Action::Seek(tick)
            }
            s if self.picker.is_some()
                && matches!(s, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8") =>
            {
                let i = usize::from(s.as_bytes()[0] - b'1');
                if i >= self.archive.angles.len() {
                    return;
                }
                Action::Angle(self.pick_target.unwrap(), i)
            }
            "escape" => Action::Close,
            "1" => Action::Pick(0),
            "2" => Action::Pick(1),
            "left" => Action::Step(-step),
            "right" => Action::Step(step),
            "up" => Action::Step(50),
            "down" => Action::Step(-50),
            "s" => Action::Swap,
            "i" if m.shift => Action::Recall(c.at(c.first)),
            "o" if m.shift => Action::Recall(c.at(c.last)),
            "c" if m.shift => Action::Recall(c.at(c.switch)),
            "i" if self.archive.end - self.archive.first > 1 => Action::Mark(Mark::In),
            "o" if self.archive.end - self.archive.first > 1 => Action::Mark(Mark::Out),
            "c" if self.archive.end - self.archive.first > 1 => Action::Mark(Mark::Switch),
            _ => return,
        };
        self.request(action, cx);
        cx.stop_propagation();
    }
    fn request(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.proof.is_some() {
            if matches!(action, Action::Close) {
                self.close_proof(cx);
            }
            return;
        }
        if matches!(action, Action::Proof) {
            self.show_proof(cx);
            return;
        }
        self.notice.clear();
        cx.notify();
        if let Action::Pick(slot) = action {
            if self.pending {
                return;
            }
            self.pick_target = Some(slot);
            self.wanted = self.shown.selection;
            self.error = None;
        }
        match action {
            Action::Bookmark => {
                let tick = self.visible().tick;
                self.marks.retain(|&t| t != tick);
                if self.marks.len() == 64 {
                    self.marks.remove(0);
                }
                self.marks.push(tick);
                self.notice =
                    format!("Marked frame {tick} across all cameras   ·   Shift M to return");
                return;
            }
            Action::Close => {
                if self.pick_target.take().is_some() {
                    self.drop_picker(cx);
                    self.wanted = self.shown.selection;
                }
                return;
            }
            Action::Pick(_) | Action::Step(_) | Action::Seek(_) if self.pick_target.is_some() => {
                self.wanted = navigate(self.wanted, &self.archive, action);
                if self.pending
                    || self
                        .picker
                        .as_ref()
                        .is_some_and(|p| p.0 == self.wanted.tick)
                {
                    return;
                }
                self.pending = true;
                let tick = self.wanted.tick;
                let remote = self.remote.clone();
                let archive = self.archive.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { grid::display(&remote, &archive, tick) })
                        .await;
                    let _ = this.update(cx, |v, cx| {
                        v.pending = false;
                        if v.pick_target.is_none() || v.wanted.tick != tick {
                            v.request(Action::Step(0), cx);
                            return;
                        }
                        match result {
                            Ok(tiles) => {
                                v.drop_picker(cx);
                                v.picker = Some((tick, tiles));
                            }
                            Err(e) => {
                                v.wanted = v.visible();
                                if v.picker.is_none() {
                                    v.pick_target = None
                                }
                                v.notice = format!("Camera picker: {e:#}");
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                return;
            }
            Action::Mark(mark) => {
                if self.pick_target.is_some() {
                    self.notice = "Choose a camera before setting edit points".into();
                } else if self.pending
                    || self.error.is_some()
                    || self.shown.images.iter().any(Option::is_none)
                {
                    self.notice = "Wait for both pictures before marking".into();
                } else {
                    let mut next = self.cut;
                    match next.mark(mark, self.shown.selection) {
                        Ok(()) => self.edits.commit(&mut self.cut, next),
                        Err(e) => self.notice = e.to_string(),
                    }
                }
                return;
            }
            Action::Copy => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    self.cut.code(&self.archive),
                ));
                self.notice = "Copied cut code".into();
                return;
            }
            Action::Paste => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                match Cut::parse(&text, &self.archive) {
                    Ok(cut) => {
                        self.edits.commit(&mut self.cut, cut);
                        self.request(Action::Recall(cut.at(cut.switch)), cx);
                    }
                    Err(e) => self.notice = e.to_string(),
                }
                return;
            }
            _ => {}
        }
        if self.pick_target.take().is_some() {
            self.wanted = self.visible();
            self.drop_picker(cx);
        }
        self.wanted = navigate(self.wanted, &self.archive, action);
        self.error = None;
        cx.notify();
        if self.pending {
            return;
        }
        let target = self.wanted;
        if target == self.shown.selection && !matches!(action, Action::Retry) {
            return;
        }
        if !matches!(action, Action::Retry) {
            if self.shown.orient(target) {
                return;
            }
            if let Some(pair) = self.history.take(target) {
                self.replace_pair(pair, cx);
                return;
            }
        }
        self.pending = true;
        let remote = self.remote.clone();
        let archive = self.archive.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { Pair::fetch(&remote, &archive, target).map(Displayed::from) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.pending = false;
                if view.wanted != target {
                    view.request(Action::Step(0), cx);
                    return;
                }
                match result {
                    Err(e) => view.error = Some(format!("{e:#}")),
                    Ok(pair) => view.replace_pair(pair, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn replace_pair(&mut self, pair: Displayed, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.shown, pair);
        for image in old.images.iter().flatten() {
            cx.drop_image(image.clone(), None);
        }
        if !old.matches(self.shown.selection) {
            self.history.keep(old);
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        // Two 16:9 pictures after outer padding and the centre gutter.
        let fit = (f32::from(viewport.width) - 64.) * 9. / 32.;
        let height = f32::from(viewport.height);
        if let Some(proof) = &self.proof {
            return proof.view(self, fit.min((height - 212.) / 2.).clamp(112., 244.), cx);
        }
        let r = &self.archive;
        let shown = self.visible();
        let rendered_cut = self.cut;
        let picker = self.pick_target;
        let button = |id: usize, label: String, active: bool, action: Action| {
            div()
                .id(id)
                .rounded_md()
                .px_3()
                .py_2()
                .cursor_pointer()
                .bg(rgb(if active { 0x24665e } else { 0x223243 }))
                .hover(|s| s.bg(rgb(0x305164)))
                .child(label)
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.visible() == shown && v.cut == rendered_cut && v.pick_target == picker {
                        v.request(action, cx);
                    }
                }))
        };
        let row = || div().flex().items_center().gap_2().flex_wrap();
        let mut pictures = div().flex().gap_4();
        for (slot, image) in self.shown.images.iter().enumerate() {
            let mut panel = div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_color(rgb(MINT)).child(format!(
                    "{}   /   {}     ·     {}",
                    ["LEFT", "RIGHT"][slot],
                    r.angles[shown.angles[slot]],
                    shown.tick
                )));
            let mut screen = div()
                .id(("picture", slot))
                .cursor_pointer()
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.pick_target.is_none() && v.visible() == shown {
                        v.request(Action::Pick(slot), cx);
                    }
                }))
                .w_full()
                .h(px(fit.min(height - 420.).clamp(112., 288.)))
                .bg(rgb(0x060a10))
                .flex()
                .items_center()
                .justify_center();
            if let Some(image) = image {
                screen = screen.child(
                    img(image.clone())
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                );
            } else {
                screen = screen.child(
                    div()
                        .text_color(rgb(AMBER))
                        .child("Angle unavailable at this tick"),
                );
            }
            panel = panel.child(screen);
            pictures = pictures.child(panel);
        }
        let controls = row()
            .justify_between()
            .child(format!("Frame {}   /   50 Hz", shown.tick))
            .child(
                div()
                    .text_color(rgb(MUTED))
                    .child(if self.picker.is_some() {
                        "Jog all cameras   ·   Number selects a view   ·   Esc cancels"
                    } else {
                        "Click a picture or press 1 / 2 to change camera   ·   S to swap"
                    }),
            )
            .when(
                self.error.is_some() || self.shown.images.iter().any(Option::is_none),
                |row| row.child(button(7, "Reload".into(), false, Action::Retry)),
            );
        let mut root = div()
            .id("review")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(0x0e151e))
            .text_color(rgb(0xebf1f8))
            .p_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        row()
                            .justify_between()
                            .child(div().text_xl().child(r.title.clone()))
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .child("REMOTE REVIEW   /   READ ONLY"),
                            ),
                    )
                    .child(if let Some((_, tiles)) = &self.picker {
                        grid::picker(self.pick_target.unwrap(), tiles, r, shown, cx)
                    } else {
                        pictures
                    })
                    .child(controls)
                    .child(self.timeline(cx)),
            );
        let status = if self.pending && self.pick_target.is_some() {
            format!("Loading all cameras at {}…", self.wanted.tick)
        } else if self.pending || self.error.is_some() {
            format!(
                "Requested {} · {} / {}   —   {}",
                self.wanted.tick,
                r.angles[self.wanted.angles[0]],
                r.angles[self.wanted.angles[1]],
                self.error.as_deref().unwrap_or("Loading")
            )
        } else {
            if self.notice.is_empty() {
                "M   Mark this frame     ·     Shift M   Last mark     ·     [  ]   Previous / next mark".into()
            } else {
                self.notice.clone()
            }
        };
        root = root.child(
            div()
                .min_h(px(24.))
                .text_sm()
                .text_color(rgb(if self.error.is_some() { AMBER } else { MUTED }))
                .child(status),
        );
        let c = self.cut;
        if self.pick_target.is_some() {
            return root;
        }
        let group = || div().flex().items_center().gap_2().flex_none();
        let edit = row()
            .justify_between()
            .child(
                group()
                    .child(button(50, "I   In".into(), false, Action::Mark(Mark::In)))
                    .child(button(
                        51,
                        "C   Cut".into(),
                        true,
                        Action::Mark(Mark::Switch),
                    ))
                    .child(button(52, "O   Out".into(), false, Action::Mark(Mark::Out))),
            )
            .child(
                group()
                    .when(!self.pending, |row| {
                        row.child(button(62, "V   Check cut".into(), false, Action::Proof))
                    })
                    .child(button(60, "Copy cut".into(), false, Action::Copy))
                    .child(button(61, "Paste cut".into(), false, Action::Paste)),
            );
        root.when(r.end - r.first >= 2, |root| {
            root.child(div().mb_3().text_color(rgb(MINT)).child(c.summary(r))).child(edit)
                .child(div().mt_3().text_sm().text_color(rgb(MUTED)).child("← →  Step   ·   Shift ← →  10 frames   ·   ↓ ↑  50 frames   ·   Shift I / C / O  Recall   ·   Z / Shift Z  Undo / redo"))
        })
    }
}

pub fn open(remote: Remote, args: &[OsString]) -> Result<()> {
    let archive = Review::parse(&remote.review("manifest")?.report)?;
    let mut wanted = Selection {
        tick: archive.first,
        angles: [0, 1],
    };
    let export = matches!(args.last(),Some(x) if x=="--png");
    let mut cut = None;
    match &args[..args.len() - usize::from(export)] {
        [] => {}
        [flag, tick] if flag == "--angles" && export => {
            return grid::export(
                &remote,
                &archive,
                tick.to_str().context("invalid tick")?.parse()?,
            );
        }
        [flag, code] if flag == "--cut" => {
            let edit = Cut::parse(code.to_str().context("invalid cut code")?, &archive)?;
            if export {
                return edit.storyboard(&remote, &archive);
            }
            wanted = edit.at(edit.switch);
            cut = Some(edit);
        }
        [tick, a, b] => {
            wanted.tick = tick.to_str().context("invalid tick")?.parse()?;
            for (i, name) in [a, b].into_iter().enumerate() {
                wanted.angles[i] = archive
                    .angles
                    .iter()
                    .position(|s| Some(s.as_str()) == name.to_str())
                    .context("unknown angle")?;
            }
        }
        _ => anyhow::bail!(
            "--review HOST DIRECTORY [TICK LEFT RIGHT | --cut CODE] [--png] | --review HOST DIRECTORY --angles TICK --png"
        ),
    }
    let pair = Pair::fetch(&remote, &archive, wanted)?;
    if export {
        return pair.export();
    }
    Application::new().run(move |cx: &mut App| {
        let viewer = Viewer {
            history: history::History::default(),
            picker: None,
            pick_target: None,
            marks: vec![],
            proof: None,
            focus: cx.focus_handle(),
            cut: cut.unwrap_or_else(|| Cut::new(&archive, wanted)),
            edits: cut::Edits::default(),
            notice: String::new(),
            archive: Arc::new(archive),
            remote: Arc::new(remote),
            wanted,
            shown: pair.into(),
            pending: false,
            error: None,
        };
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
            |window, cx| {
                window.focus(&viewer.focus);
                cx.new(|_| viewer)
            },
        )
        .expect("open remote review");
        cx.activate(true);
    });
    Ok(())
}
