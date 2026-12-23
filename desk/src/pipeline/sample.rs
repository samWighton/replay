//! Paired raw clips or repeated stills. Only the timing is simulated.
use super::{AMBER, BLUE, FRAMES, Lab, MINT, MUTED, Model, PANEL, Scenario, row, text};
use crate::compare::image_from_bgra;
use anyhow::{Context as _, Result, ensure};
use gpui::{Pixels, RenderImage, div, img, prelude::*, px, rgb};
use replay_pipeline::rehearsal::{Change, Picture};
use replay_processing::{clf, v210};
use serde_json::{Value, json};
use std::{fs::File, io::Write, os::unix::fs::FileExt, path::Path, sync::Arc};
mod bank;
pub(super) use bank::{Bank, Loop};

pub(super) struct Fixture {
    a: Arc<File>,
    b: Arc<File>,
    clips: bool,
    bank: Option<Loop>,
    transform: Arc<clf::Transform>,
    second: Option<clf::Transform>,
    names: [String; 2],
    initial: Order,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    First,
    Second,
    Both,
    Reverse,
}

impl Fixture {
    pub fn load(a: &Path, b: &Path, file: &Path, then: Option<&Path>, clips: bool) -> Result<Self> {
        let input = |path: &Path| -> Result<File> {
            let file = File::open(path)?;
            let meta = file.metadata()?;
            let bytes = v210::FRAME_BYTES as u64;
            ensure!(
                meta.is_file() && meta.len() >= bytes,
                "expected a regular v210 picture file"
            );
            if clips {
                ensure!(
                    meta.len() == bytes * FRAMES as u64,
                    "expected exactly {FRAMES} packed 1080p v210 pictures"
                );
            }
            Ok(file)
        };
        let a = input(a).context("Source A")?;
        let b = input(b).context("Source B")?;
        let transform = clf::load(file)?;
        let second = then.map(clf::load).transpose()?;
        ensure!(
            second.as_ref().is_none_or(|t| t.id != transform.id),
            "choose distinct ProcessList IDs for the two stages"
        );
        let name = |p: &Path| {
            p.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .chars()
                .filter(|c| !c.is_control())
                .take(30)
                .collect::<String>()
        };
        Ok(Self {
            a: Arc::new(a),
            b: Arc::new(b),
            clips,
            bank: None,
            transform: Arc::new(transform),
            initial: if second.is_some() {
                Order::Both
            } else {
                Order::First
            },
            second,
            names: [name(file), then.map_or_else(String::new, name)],
        })
    }

    fn read(&self, file: &File, at: usize) -> Result<Vec<u8>> {
        let mut frame = vec![0; v210::FRAME_BYTES];
        let offset = if let Some(bank) = self.bank {
            bank.index(at) * v210::FRAME_BYTES
        } else if self.clips {
            at * v210::FRAME_BYTES
        } else {
            0
        };
        file.read_exact_at(&mut frame, offset as u64)
            .with_context(|| format!("reading v210 frame {at}"))?;
        Ok(frame)
    }

    fn stages(&self, order: Order) -> Vec<&clf::Transform> {
        let first = &self.transform;
        match order {
            Order::First => vec![first],
            Order::Second => vec![self.second.as_ref().unwrap()],
            Order::Both => vec![first, self.second.as_ref().unwrap()],
            Order::Reverse => vec![self.second.as_ref().unwrap(), first],
        }
    }

    fn selection(&self, order: Order) -> Selection {
        Selection {
            clips: self.clips,
            bank: self.bank,
            process_lists: self
                .stages(order)
                .into_iter()
                .map(|t| t.id.clone())
                .collect(),
        }
    }

    pub(super) fn selected(&self) -> Selection {
        self.selection(self.initial)
    }

    fn resolve(&self, selection: &Selection) -> Result<Order> {
        [Order::First, Order::Second, Order::Both, Order::Reverse]
            .into_iter()
            .filter(|o| *o == Order::First || self.second.is_some())
            .find(|&o| self.selection(o) == *selection)
            .context("Expected matching fixture type and CLF ProcessList IDs")
    }

    pub(super) fn restore(&mut self, selection: &Selection) -> Result<()> {
        self.initial = self.resolve(selection)?;
        Ok(())
    }

    fn grade(&self, src: &[u8], order: Order) -> Result<Vec<u8>> {
        let mut dst = vec![0; v210::FRAME_BYTES];
        let first = &self.transform;
        match (order, &self.second) {
            (Order::First, _) => first.frame(src, &mut dst)?,
            (Order::Second, Some(next)) => next.frame(src, &mut dst)?,
            (Order::Both, Some(next)) => first.frame_then(next, src, &mut dst)?,
            (Order::Reverse, Some(next)) => next.frame_then(first, src, &mut dst)?,
            _ => anyhow::bail!("no second grade loaded"),
        }
        Ok(dst)
    }

    pub fn describe(&self, s: Scenario) -> Result<Value> {
        let name = match s.change {
            Change::Angle => "b",
            Change::Grade => "graded_a",
            Change::GradedCut => "graded_b",
        };
        let a = self.read(&self.a, s.at)?;
        let candidate = match s.change {
            Change::Angle => self.read(&self.b, s.at)?,
            Change::Grade => self.grade(&a, self.initial)?,
            Change::GradedCut => self.grade(&self.read(&self.b, s.at)?, self.initial)?,
        };
        let stages = self
            .stages(self.initial)
            .into_iter()
            .filter(|_| s.change != Change::Angle)
            .map(|t| json!({"id":t.id,"edge":t.edge(),"clipping":t.clipping.token()}))
            .collect::<Vec<_>>();
        Ok(json!({
            "mode": if self.bank.is_some() {"local_unstamped_loop"} else if self.clips { "paired_clips" } else { "repeated_stills" },
            "frame": s.at,
            "candidate": name,
            "process_list": (stages.len() == 1).then(||&stages[0]["id"]),
            "stages": stages,
            "candidate_vs_a": v210::difference(&a, &candidate)?,
        }))
    }

    pub fn export(
        &self,
        s: Scenario,
        trace: Option<&super::ArrivalTrace>,
        at: usize,
    ) -> Result<()> {
        let report = s
            .run_with(trace)
            .map_err(|e| anyhow::anyhow!("edit refused: {e:?}"))?;
        let picture = expected(s, at);
        ensure!(
            report.frames[at].picture() == Some(picture),
            "no HQ handoff at frame {at}"
        );
        let pixels = match picture {
            Picture::Original => self.read(&self.a, at)?,
            Picture::Revised(Change::Angle) => self.read(&self.b, at)?,
            Picture::Revised(Change::Grade) => {
                self.grade(&self.read(&self.a, at)?, self.initial)?
            }
            Picture::Revised(Change::GradedCut) => {
                self.grade(&self.read(&self.b, at)?, self.initial)?
            }
        };
        std::io::stdout().lock().write_all(&pixels)?;
        Ok(())
    }

    fn pictures(&self, at: usize) -> Result<Pictures> {
        let a = self.read(&self.a, at)?;
        let b = self.read(&self.b, at)?;
        Ok(Pictures {
            a: proxy(&a)?,
            b: proxy(&b)?,
            raw: [Arc::new(a), Arc::new(b)],
            grades: [None, None],
            clips: self.clips,
            bank: self.bank,
        })
    }
}

fn proxy(frame: &[u8]) -> Result<Arc<RenderImage>> {
    let mut pixels = vec![0; v210::PROXY_BYTES];
    v210::thumbnail(frame, &mut pixels)?;
    image_from_bgra(pixels)
}

fn expected(s: Scenario, at: usize) -> Picture {
    if (s.at..s.end).contains(&at) {
        Picture::Revised(s.change)
    } else {
        Picture::Original
    }
}

#[derive(PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) bank: Option<Loop>,
    clips: bool,
    process_lists: Vec<String>,
}

pub(super) struct Monitor {
    order: Order,
    source: Arc<Fixture>,
    shown: Option<(usize, Result<Pictures>)>,
    pending: bool,
    grading: bool,
}

impl Monitor {
    pub(super) fn selected(&self) -> Selection {
        self.source.selection(self.order)
    }
    pub fn new(source: Fixture) -> Self {
        let order = source.initial;
        Self::with_order(Arc::new(source), order)
    }

    pub(super) fn fork(&self, selection: &Selection) -> Result<Self> {
        Ok(Self::with_order(
            self.source.clone(),
            self.source.resolve(selection)?,
        ))
    }

    fn with_order(source: Arc<Fixture>, order: Order) -> Self {
        Self {
            order,
            source,
            shown: None,
            pending: false,
            grading: false,
        }
    }

    pub fn cycle(&mut self, cx: &mut gpui::Context<Lab>) {
        if self.source.second.is_none() {
            return;
        }
        self.order = match self.order {
            Order::Both => Order::First,
            Order::First => Order::Second,
            Order::Second => Order::Reverse,
            Order::Reverse => Order::Both,
        };
        if let Some((_, Ok(pair))) = &mut self.shown {
            for grade in &mut pair.grades {
                if let Some(Ok(image)) = grade.take() {
                    cx.drop_image(image, None);
                }
            }
        }
        cx.notify();
    }

    fn chain(&self) -> String {
        let edge = self.source.transform.edge();
        let Some(second) = &self.source.second else {
            return format!("{edge}³ CLF");
        };
        let other = second.edge();
        match self.order {
            Order::First => format!("1 · {edge}³"),
            Order::Second => format!("2 · {other}³"),
            Order::Both => format!("1 → 2 · {edge}³ + {other}³"),
            Order::Reverse => format!("2 → 1 · {other}³ + {edge}³"),
        }
    }

    pub fn controls(&self, cx: &gpui::Context<Lab>) -> Option<gpui::Div> {
        self.source.second.as_ref()?;
        let [a, b] = &self.source.names;
        let order = self.order;
        Some(
            row()
                .flex_wrap()
                .child(text(format!("1  {a}    /    2  {b}"), MUTED))
                .child(
                    text(format!("G · Grade order: {}", self.chain()), BLUE)
                        .id("grade-order")
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(0x25435b)))
                        .on_click(cx.listener(move |lab, _, _, cx| {
                            if let Some(m) = &mut lab.sample
                                && m.order == order
                            {
                                m.cycle(cx);
                            }
                        })),
                ),
        )
    }

    pub fn panel(
        &mut self,
        s: Scenario,
        model: Option<&Model>,
        inspect: Option<usize>,
        width: Pixels,
        cx: &mut gpui::Context<Lab>,
    ) -> gpui::Div {
        let at = inspect.unwrap_or(s.at);
        let index = if self.source.clips { at } else { 0 };
        let compact = width < px(840.);
        let reserved = if compact { 68. } else { 236. };
        let monitor_width = ((width - px(reserved)) / 3.).clamp(px(88.), px(320.));
        let height = monitor_width * (9. / 16.) + px(if compact { 68. } else { 40. });
        let placeholder = |label, color| {
            text(label, color)
                .bg(rgb(PANEL))
                .rounded_md()
                .h(height)
                .p_3()
        };
        if let Some((i, result)) = &self.shown
            && *i == index
        {
            return match result {
                Ok(pictures) => {
                    if !self.grading
                        && let Some(camera) = grade_camera(expected(s, at))
                        && pictures.grades[camera].is_none()
                        && model
                            .is_some_and(|m| m.report.frames[at].picture() == Some(expected(s, at)))
                    {
                        self.grading = true;
                        let raw = pictures.raw[camera].clone();
                        let input = raw.clone();
                        let source = self.source.clone();
                        let order = self.order;
                        cx.spawn(async move |this, cx| {
                            let result = cx
                                .background_executor()
                                .spawn(async move { proxy(&source.grade(&input, order)?) })
                                .await;
                            let _ = this.update(cx, |lab, cx| {
                                let Some(monitor) = &mut lab.sample else {
                                    return;
                                };
                                monitor.grading = false;
                                if monitor.order == order
                                    && let Some((_, Ok(pair))) = &mut monitor.shown
                                    && Arc::ptr_eq(&pair.raw[camera], &raw)
                                {
                                    pair.grades[camera] = Some(result);
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                    pictures.panel(s, model, inspect, compact, monitor_width, &self.chain())
                }
                Err(error) => placeholder(format!("Frame {at} unavailable: {error:#}"), AMBER),
            };
        }
        // One outstanding pair. When scrubbing, the next render requests only
        // the newest selection. Never label an older pair with a newer tick.
        if !self.pending {
            self.pending = true;
            let source = self.source.clone();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move { source.pictures(index) })
                    .await;
                let _ = this.update(cx, |lab, cx| {
                    let Some(monitor) = &mut lab.sample else {
                        return;
                    };
                    monitor.pending = false;
                    if (!monitor.source.clips || lab.inspect.unwrap_or(lab.draft.at) == index)
                        && let Some((_, Ok(old))) = monitor.shown.replace((index, result))
                    {
                        for image in [old.a, old.b]
                            .into_iter()
                            .chain(old.grades.into_iter().flatten().flatten())
                        {
                            cx.drop_image(image, None);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        placeholder(format!("Loading frame {at}…"), MUTED)
    }
}

struct Pictures {
    bank: Option<Loop>,
    a: Arc<RenderImage>,
    b: Arc<RenderImage>,
    raw: [Arc<Vec<u8>>; 2],
    grades: [Option<Result<Arc<RenderImage>>>; 2],
    clips: bool,
}

fn grade_camera(picture: Picture) -> Option<usize> {
    match picture {
        Picture::Revised(Change::Grade) => Some(0),
        Picture::Revised(Change::GradedCut) => Some(1),
        _ => None,
    }
}

impl Pictures {
    fn panel(
        &self,
        s: Scenario,
        model: Option<&Model>,
        inspect: Option<usize>,
        compact: bool,
        width: Pixels,
        chain: &str,
    ) -> gpui::Div {
        let monitor = |label: &str, picture: Option<&Arc<RenderImage>>, color| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(text(label, color).when(compact, |el| el.text_xs()))
                .child(
                    div()
                        .w(width)
                        .h(width * (9. / 16.))
                        .bg(rgb(0x0b1420))
                        .when_some(picture, |el, p| el.child(img(p.clone()).size_full())),
                )
        };
        let at = inspect.unwrap_or(s.at);
        let picture = expected(s, at);
        let stage = match picture {
            Picture::Original if at >= s.end => "Return to A".to_owned(),
            Picture::Original => "Original A".to_owned(),
            Picture::Revised(Change::Angle) => "Cut to B".to_owned(),
            Picture::Revised(Change::Grade) => format!("Grade A · {chain}"),
            Picture::Revised(Change::GradedCut) => format!("Grade B · {chain}"),
        };
        let result_label = if compact {
            "HQ · scaled"
        } else {
            "HQ result · scaled"
        };
        let (label, image, color) = match model {
            None => ("Edit refused", None, AMBER),
            Some(m) if m.report.frames[at].picture() != Some(expected(s, at)) => {
                ("Missed handoff", None, AMBER)
            }
            Some(_) => match grade_camera(picture) {
                Some(camera) => match &self.grades[camera] {
                    Some(Ok(image)) => (result_label, Some(image), MINT),
                    Some(Err(_)) => ("Grade failed", None, AMBER),
                    None => ("Grading…", None, MUTED),
                },
                None => (
                    result_label,
                    Some(if picture == Picture::Original {
                        &self.a
                    } else {
                        &self.b
                    }),
                    MINT,
                ),
            },
        };
        let kind = if self.bank.is_some() {
            "LOCAL LOOP"
        } else if self.clips {
            "PAIRED CLIPS"
        } else {
            "REPEATED STILLS"
        };
        let details = row()
            .when(compact, |el| el.w_full().text_xs().flex_wrap())
            .when(!compact, |el| el.flex_col().items_start().gap_1())
            .child(text(kind, MUTED))
            .child(stage)
            .child(format!("Frame {at} → +{} s", s.delay_seconds));
        let [a, b] = self.bank.map_or_else(
            || ["A · proxy".to_string(), "B · proxy".to_string()],
            |bank| {
                let [a, b] = bank.cameras;
                [
                    format!("A · Camera {a} proxy"),
                    format!("B · Camera {b} proxy"),
                ]
            },
        );
        let monitors =
            row()
                .child(monitor(&a, Some(&self.a), BLUE))
                .child(monitor(&b, Some(&self.b), BLUE));
        let output = monitor(label, image, color);
        let panel = if compact {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(monitors.child(output))
                .child(details)
        } else {
            monitors.child(details).child(output)
        };
        panel.rounded_md().bg(rgb(PANEL)).p_2()
    }
}
