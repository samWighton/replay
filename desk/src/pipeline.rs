//! Offline design desk. Changes recompute the model, never send a command.
use crate::{AMBER, MINT, MUTED};
use gpui::{
    App, Application, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px,
    rgb, size,
};
use replay_pipeline::rehearsal::{ArrivalTrace, Change, FRAMES, Miss, Report, Scenario};
mod combined;
mod paced;
mod preflight;
mod recipe;
mod sample;
mod sweep;
pub use recipe::run;

const PANEL: u32 = 0x172331;
const BLUE: u32 = 0x87caff;

struct TimelineTip(String);

impl Render for TimelineTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .bg(rgb(PANEL))
            .rounded_md()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(rgb(0xf2f6fa))
            .child(self.0.clone())
    }
}
const FIELDS: [&str; 10] = [
    "HQ arrival",
    "Output delay",
    "Render ahead",
    "Capacity",
    "Interruption",
    "Edit",
    "Edit notice",
    "Read time",
    "Render time",
    "Retain HQ inputs",
];
const HELP: [&str; 10] = [
    "Time from capture to recorded HQ. Proxy delivery runs independently.",
    "Time from capture to transmission. More delay allows later HQ arrivals.",
    "Maximum prepared lead. Each extra frame costs 5.53 MB per output.",
    "Render starts per second under load. Output stays at 50 fps.",
    "Two worker stalls start 25 frames apart. Prepared pictures cover the gap.",
    "Cut to B, grade A, or cut to graded B. Inspect a frame and press I to set the edit.",
    "Allow read and render time plus one frame for handoff.",
    "Each read occupies one of eight slots per camera until consumed.",
    "Time for one picture. Capacity sets how often new pictures can start.",
    "Keep recent processor inputs for grade changes. Each slot costs 5.53 MB.",
];

struct Setup {
    draft: Scenario,
    inspect: Option<usize>,
    trace: Option<Box<ArrivalTrace>>,
    probe: Option<preflight::ProbeWindow>,
}

struct Lab {
    reset: Scenario,
    probe: Option<preflight::ProbeWindow>,
    undo: std::collections::VecDeque<Scenario>,
    redo: Vec<Scenario>,
    sweep: sweep::Search,
    trace: Option<Box<ArrivalTrace>>,
    sample: Option<sample::Monitor>,
    inspect: Option<usize>,
    focus: gpui::FocusHandle,
    field: usize,
    draft: Scenario,
    model: Option<Model>,
    notice: Option<(&'static str, u32)>,
}

struct Model {
    report: Report,
    misses: [usize; 3],
}

impl Model {
    fn next_risk(&self, after: Option<usize>) -> usize {
        let start = after.map_or(0, |i| i + 1);
        // None sorts before every completed picture. Among equal margins
        // choose the next frame after the playhead, wrapping at the end.
        (start..FRAMES)
            .chain(0..start)
            .min_by_key(|&i| {
                let f = &self.report.frames[i];
                f.finished.map(|tick| f.plan.render_by - tick)
            })
            .unwrap()
    }

    fn new(s: Scenario, trace: Option<&ArrivalTrace>) -> Option<Self> {
        let report = s.run_with(trace).ok()?;
        let count = |variant: Scenario| {
            if variant == s {
                Some(report.misses)
            } else {
                Some(variant.run_with(trace).ok()?.misses)
            }
        };
        let misses = [
            count(Scenario { ahead: 0, ..s })?,
            count(Scenario {
                capacity_fps: 50,
                ..s
            })?,
            count(Scenario {
                capacity_fps: 100,
                ..s
            })?,
        ];
        Some(Self { report, misses })
    }
}

fn adjust(s: &mut Scenario, field: usize, up: bool) {
    let step = |value: u8, by, low, high| {
        if up {
            value.saturating_add(by)
        } else {
            value.saturating_sub(by)
        }
        .clamp(low, high)
    };
    match field {
        0 => {
            s.arrival = if up {
                (s.arrival + 50).min(1500)
            } else {
                s.arrival.saturating_sub(50)
            }
        }
        1 => s.delay_seconds = step(s.delay_seconds, 5, 10, 30),
        2 => s.ahead = step(s.ahead, 5, 0, 50),
        3 => {
            let rates = [16, 50, 57, 65, 75, 84, 90, 100];
            s.capacity_fps = if up {
                rates
                    .into_iter()
                    .find(|&n| n > s.capacity_fps)
                    .unwrap_or(100)
            } else {
                rates
                    .into_iter()
                    .rev()
                    .find(|&n| n < s.capacity_fps)
                    .unwrap_or(s.capacity_fps.min(16))
            };
        }
        4 => s.stall = step(s.stall, 1, 0, 25),
        5 => {
            s.change = match (s.change, up) {
                (Change::Angle, true) | (Change::GradedCut, false) => Change::Grade,
                (_, true) => Change::GradedCut,
                (_, false) => Change::Angle,
            }
        }
        6 => s.notice = step(s.notice, 1, 0, 60),
        7 => s.read_ticks = step(s.read_ticks, 1, 1, 16),
        8 => s.render_ticks = step(s.render_ticks, 1, 1, 16),
        9 => s.reuse = step(s.reuse, 1, 0, 16),
        _ => unreachable!(),
    }
}

fn value(s: Scenario, field: usize) -> String {
    match field {
        0 => crate::operator::seconds(s.arrival.into()),
        1 => format!("{} s", s.delay_seconds),
        2 if s.ahead == 1 => "1 frame".into(),
        2 => format!("{} frames", s.ahead),
        3 => format!("{} fps", s.capacity_fps),
        4 if s.stall == 0 => "None".into(),
        4 => format!("2 × {} fr", s.stall),
        5 => match s.change {
            Change::Angle => "A → B",
            Change::Grade => "Grade A",
            Change::GradedCut => "Grade B",
        }
        .into(),
        6 if s.notice == 1 => "1 frame".into(),
        6 => format!("{} frames", s.notice),
        7 => format!("{} ms", u16::from(s.read_ticks) * 20),
        8 => format!("{} ms", u16::from(s.render_ticks) * 20),
        9 if s.reuse == 0 => "Off".into(),
        9 if s.reuse == 1 => "1 slot".into(),
        9 => format!("{} slots", s.reuse),
        _ => unreachable!(),
    }
}

fn text(label: impl Into<String>, color: u32) -> gpui::Div {
    div().text_color(rgb(color)).child(label.into())
}

fn row() -> gpui::Div {
    div().flex().items_center().justify_between().gap_2()
}

impl Lab {
    fn set_edit(&mut self, at: usize) {
        if at < self.draft.end {
            self.replace(Scenario { at, ..self.draft });
            self.inspect = Some(at);
        }
    }

    fn set_return(&mut self, at: usize) {
        if at > self.draft.at && at <= FRAMES {
            let inspect = self.inspect;
            self.replace(Scenario {
                end: at,
                ..self.draft
            });
            self.inspect = inspect;
        }
    }

    fn allow_read(&mut self) {
        self.field = 6;
        self.replace(Scenario {
            notice: self.draft.minimum_notice(),
            ..self.draft
        });
    }

    fn replace(&mut self, draft: Scenario) {
        self.notice = None;
        if self.draft != draft {
            if self.undo.len() == 64 {
                self.undo.pop_front();
            }
            self.undo.push_back(self.draft);
            self.redo.clear();
            self.restore(draft);
        }
    }

    fn history(&mut self, redo: bool) {
        if redo {
            if let Some(next) = self.redo.pop() {
                self.undo.push_back(self.draft);
                self.restore(next);
            }
        } else if let Some(prev) = self.undo.pop_back() {
            self.redo.push(self.draft);
            self.restore(prev);
        }
    }

    fn restore(&mut self, draft: Scenario) {
        self.notice = None;
        self.sweep.invalidate();
        // Editing a timing assumption must not silently move away from
        // the inspected Grain in an imported timing trace.
        if self.probe.is_none() {
            self.inspect = None;
        }
        self.model = Model::new(draft, self.trace.as_deref());
        self.draft = draft;
    }

    fn key(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.control || key.modifiers.platform {
            match key.key.as_str() {
                "z" if !event.is_held => {
                    self.history(key.modifiers.shift);
                    cx.notify();
                }
                "c" => self.share(false, cx),
                "v" if !event.is_held => self.share(true, cx),
                _ => (),
            }
            return;
        }
        if event.keystroke.key == "enter" && self.draft.notice < self.draft.minimum_notice() {
            self.allow_read();
            cx.notify();
            return;
        }
        let mut draft = self.draft;
        let step = if key.modifiers.shift { 10 } else { 1 };
        match event.keystroke.key.as_str() {
            "g" if !event.is_held => {
                if let Some(m) = &mut self.sample {
                    m.cycle(cx);
                }
                return;
            }
            "j" if !event.is_held => {
                self.joint_action(cx);
                return;
            }
            "d" if !event.is_held => {
                self.delay_action(cx);
                return;
            }
            "h" if !event.is_held => {
                self.margin_action(cx);
                return;
            }
            "l" if !event.is_held => {
                self.lead_action(cx);
                return;
            }
            "escape" => self.inspect = None,
            "," | "." if self.model.is_some() => {
                let at = self.inspect.unwrap_or(draft.at);
                self.inspect = Some(if key.key == "," {
                    at.saturating_sub(1)
                } else {
                    (at + 1).min(FRAMES - 1)
                });
            }
            "m" => {
                if let Some(model) = &self.model {
                    self.inspect = Some(model.next_risk(self.inspect));
                }
            }
            "up" => self.field = self.field.saturating_sub(1),
            "down" => self.field = (self.field + 1).min(FIELDS.len() - 1),
            "left" | "right" => adjust(&mut draft, self.field, event.keystroke.key == "right"),
            "r" => draft = self.reset,
            "[" | "{" => draft.at = draft.at.saturating_sub(step),
            "]" | "}" => draft.at = (draft.at + step).min(draft.end - 1),
            "i" => {
                if let Some(i) = self.inspect {
                    self.set_edit(i);
                }
                cx.notify();
                return;
            }
            "o" => {
                if let Some(i) = self.inspect {
                    self.set_return(i);
                }
                cx.notify();
                return;
            }
            _ => return,
        }
        self.replace(draft);
        cx.notify();
    }

    fn inspector(&self, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let draft = self.draft;
        let mut list = div()
            .w(px(302.))
            .when(compact, |el| el.w_full())
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1();
        for (i, label) in FIELDS.iter().enumerate() {
            let mut next = draft;
            adjust(&mut next, i, true);
            let mut prev = draft;
            adjust(&mut prev, i, false);
            let arrow = |up: bool, target: Scenario| {
                let enabled = target != draft;
                text(
                    if up { "›" } else { "‹" },
                    if enabled { BLUE } else { 0x526071 },
                )
                .id(20 + i * 2 + usize::from(up))
                .text_xl()
                .w(px(28.))
                .text_center()
                .rounded_md()
                .when(enabled, |el| {
                    el.cursor_pointer()
                        .hover(|el| el.bg(rgb(0x36526b)))
                        .on_click(cx.listener(move |lab, _, _, cx| {
                            if lab.draft == draft {
                                lab.field = i;
                                lab.replace(target);
                                cx.notify();
                            }
                        }))
                })
            };
            list = list.child(
                row()
                    .rounded_md()
                    .px_2()
                    .py_1()
                    .bg(rgb(if i == self.field { 0x25435b } else { PANEL }))
                    .child(
                        div()
                            .id(i)
                            .flex_1()
                            .cursor_pointer()
                            .child(if i == 0 && self.probe.is_some() {
                                "Extra HQ wait"
                            } else {
                                *label
                            })
                            .on_click(cx.listener(move |lab, _, _, cx| {
                                lab.field = i;
                                cx.notify();
                            })),
                    )
                    .child(arrow(false, prev))
                    .child(div().w(px(80.)).text_center().child(value(draft, i)))
                    .child(arrow(true, next)),
            );
        }
        let help = if self.field == 0 && self.probe.is_some() {
            "Additional delay after the assumed write. Missed HQ samples stay missing."
        } else {
            HELP[self.field]
        };
        list.child(text(help, MUTED).pt_2())
    }
}

fn lead_chart(
    s: Scenario,
    report: &Report,
    inspect: Option<usize>,
    cx: &Context<Lab>,
) -> gpui::Div {
    let mut bars = recipe::chart(s, cx)
        .flex()
        .items_end()
        .w_full()
        .h(px(74.))
        .bg(rgb(0x0b1420));
    let lead = |frame: &replay_pipeline::rehearsal::Outcome| {
        frame.finished.map(|tick| frame.plan.render_by - tick)
    };
    for run in report
        .frames
        .chunk_by(|a, b| a.plan.decision.revision == b.plan.decision.revision && lead(a) == lead(b))
    {
        let (height, color) = match lead(&run[0]) {
            None => (74., AMBER),
            Some(n) => (
                4. + n as f32 * 1.4,
                if run[0].plan.decision.revision == 0 {
                    BLUE
                } else {
                    MINT
                },
            ),
        };
        bars = bars.child(
            div()
                .w(gpui::relative(run.len() as f32 / FRAMES as f32))
                .h(px(height))
                .bg(rgb(color)),
        );
    }
    bars.child(recipe::marker(s.at, 0xffffff))
        .when(s.end < FRAMES, |el| el.child(recipe::marker(s.end, BLUE)))
        .when_some(inspect, |el, at| el.child(recipe::marker(at, 0xee82ff)))
}

fn summary(s: Scenario, report: &Report) -> (u32, String, String) {
    if report.misses == 0 {
        let margin =
            |i: usize| (report.frames[i].plan.render_by - report.frames[i].finished.unwrap()) * 20;
        let closest = (0..FRAMES).min_by_key(|&i| margin(i)).unwrap();
        let at_deadline = (0..FRAMES).filter(|&i| margin(i) == 0).count();
        let tight = if at_deadline == 0 {
            format!(
                "Least spare time: {} ms at frame {closest}",
                margin(closest)
            )
        } else {
            format!("At deadline: {at_deadline}   ·   First at frame {closest}")
        };
        (
            MINT,
            format!("{FRAMES} / {FRAMES} on time"),
            format!(
                "{tight}\nEdit margin: {} ms   ·   Peak ready: {:.1} MB",
                margin(s.at),
                report.peak_ready as f64 * 5.5296
            ),
        )
    } else {
        let first = report
            .frames
            .iter()
            .position(|f| f.finished.is_none())
            .unwrap();
        let [lost, late, read, render] = [Miss::Lost, Miss::LateArrival, Miss::Read, Miss::Render]
            .map(|cause| {
                report
                    .frames
                    .iter()
                    .filter(|f| f.miss() == Some(cause))
                    .count()
            });
        let advice = if late > 0 && lost > 0 {
            "More delay can help late arrivals, not missing HQ samples."
        } else if lost > 0 {
            "HQ missing at capture. Check ingest timing before changing output delay."
        } else if late > 0 {
            "HQ arrives too late. Increase output delay."
        } else if read > 0 && s.read_ticks > 8 {
            "Read time exceeds the 8-slot budget. Try ≤160 ms."
        } else if s.capacity_fps < 50 {
            "Below output rate. Try at least 50 fps."
        } else if report.frames.iter().any(|f| {
            f.miss().is_some()
                && !f.reused
                && f.superseded
                    .is_some_and(|(_, grain)| grain == f.plan.production)
        }) {
            "Grade needed HQ again. Try retaining inputs or compare leads with L."
        } else if read > 0 {
            "Shorten reads or reduce contention."
        } else if s.capacity_fps < 100 && s.ahead >= s.stall {
            "Increase capacity to rebuild lead between stalls."
        } else {
            "Increase render ahead or shorten the interruption."
        };
        (
            AMBER,
            format!("{} missed / {FRAMES}", report.misses),
            format!(
                "First: {first}   ·   Missing {lost}   ·   Late HQ {late}   ·   Read {read}   ·   Render {render}\n{advice}"
            ),
        )
    }
}

fn results(s: Scenario, model: &Model, inspect: Option<usize>, cx: &Context<Lab>) -> gpui::Div {
    let report = &model.report;
    let (color, summary, hint) = summary(s, report);
    let boundary = |label: &str, at: usize, color| {
        if report.frames[at].finished.is_none() {
            text(format!("{label} {at} missed"), AMBER)
        } else {
            text(format!("{label} {at}"), color)
        }
    };
    let mut panel = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap_2()
        .child(text(summary, color).text_2xl())
        .child(text(hint, MUTED).min_h(px(44.)))
        .child(
            row()
                .child(text("LEAD   /   0–50 frames", MUTED))
                .child(text("Amber = missed", AMBER)),
        )
        .child(lead_chart(s, report, inspect, cx))
        .child(
            row()
                .flex_wrap()
                .child(boundary("Edit", s.at, MINT))
                .when_some(inspect.filter(|&i| i < s.end && i != s.at), |el, i| {
                    el.child(
                        text(format!("I · Set edit at {i}"), BLUE)
                            .id("set-edit")
                            .cursor_pointer()
                            .hover(|el| el.bg(rgb(0x25435b)))
                            .on_click(cx.listener(move |lab, _, _, cx| {
                                if lab.draft == s && lab.inspect == Some(i) {
                                    lab.set_edit(i);
                                    cx.notify();
                                }
                            })),
                    )
                })
                .when(s.end < FRAMES, |el| {
                    el.child(
                        row().child(boundary("Return A", s.end, BLUE)).child(
                            text("Clear", MUTED)
                                .id("clear-return")
                                .cursor_pointer()
                                .hover(|el| el.bg(rgb(0x25435b)))
                                .on_click(cx.listener(move |lab, _, _, cx| {
                                    if lab.draft == s {
                                        lab.set_return(FRAMES);
                                        cx.notify();
                                    }
                                })),
                        ),
                    )
                })
                .map(|el| match inspect {
                    Some(i) if i > s.at && i != s.end => el.child(
                        text(format!("O · Return to A at {i}"), BLUE)
                            .id("set-return")
                            .cursor_pointer()
                            .hover(|el| el.bg(rgb(0x25435b)))
                            .on_click(cx.listener(move |lab, _, _, cx| {
                                if lab.draft == s && lab.inspect == Some(i) {
                                    lab.set_return(i);
                                    cx.notify();
                                }
                            })),
                    ),
                    _ if inspect.is_none() => el.child(text("Click a frame to inspect", BLUE)),
                    _ => el,
                }),
        )
        .child(text(
            format!(
                "Peak ready: {}   ·   Discarded: {}   ·   Read pressure: {} ticks",
                report.peak_ready, report.invalidated, report.pressure_ticks
            ),
            MUTED,
        ))
        .when(s.reuse > 0, |el| {
            let hits = report.frames.iter().filter(|f| f.reused).count();
            el.child(text(
                format!(
                    "Processor inputs: {:.1} MB reserved   ·   {hits} reused",
                    f64::from(s.reuse) * 5.5296
                ),
                if hits == 0 { MUTED } else { BLUE },
            ))
        })
        .child(text(
            if report.misses == 0 {
                "[ ] nudge edit   ·   , . step   ·   M least margin"
            } else {
                "[ ] nudge edit   ·   , . step   ·   M next miss"
            },
            BLUE,
        ));
    if let Some(i) = inspect {
        return inspection(panel, report, i, cx);
    }
    panel = panel.child(text("SAME INPUTS   /   MISSES", MUTED).pt_1());
    for (label, misses) in [
        "Just in time",
        "Current lead at 50 fps",
        "Current lead at 100 fps",
    ]
    .into_iter()
    .zip(model.misses)
    {
        panel = panel.child(row().child(label).child(text(
            misses.to_string(),
            if misses == 0 { MINT } else { AMBER },
        )));
    }
    panel
}

fn inspection(panel: gpui::Div, report: &Report, i: usize, cx: &Context<Lab>) -> gpui::Div {
    let f = report.frames[i];
    let p = f.plan;
    let tick = |t: Option<u64>| t.map_or_else(|| "—".to_string(), |n| n.to_string());
    let state = match f.miss() {
        Some(Miss::Lost) => "HQ missing from trace".to_string(),
        Some(Miss::LateArrival) => "HQ arrived too late".to_string(),
        Some(Miss::Read) => "Read missed latest start".to_string(),
        Some(Miss::Render) => "No render start in time".to_string(),
        None if f.finished == Some(p.render_by) => "Ready at deadline".to_string(),
        None => format!(
            "Ready {} ms early",
            (p.render_by - f.finished.unwrap()) * 20
        ),
    };
    panel
        .child(
            row()
                .child(text(
                    format!("Frame {i}   ·   {state}"),
                    if f.finished.is_some() { MINT } else { AMBER },
                ))
                .child(
                    text("Esc · Close", BLUE)
                        .id("close-inspection")
                        .cursor_pointer()
                        .on_click(cx.listener(|lab, _, _, cx| {
                            lab.inspect = None;
                            cx.notify();
                        })),
                ),
        )
        .child(format!(
            "Recorded {}   →   Ready {}   →   Start {}   →   Finish {}",
            tick(f.recorded),
            tick(f.resident),
            tick(f.started),
            tick(f.finished)
        ))
        .when_some(f.superseded, |el, (start, grain)| {
            let input = if f.reused {
                "Reused HQ input"
            } else if f.plan.production == grain {
                "Same HQ requested again"
            } else {
                "Changed input"
            };
            el.child(text(format!("Discarded start {start}   ·   {input}"), BLUE))
        })
        .when(f.capacity_wait + f.pool_wait > 0, |el| {
            el.child(text(
                format!(
                    "Wait after read   ·   Capacity {} ticks   ·   Result pool {} ticks",
                    f.capacity_wait, f.pool_wait
                ),
                MUTED,
            ))
        })
        .child(text(
            format!(
                "Start by {}   ·   Hand off {}   ·   Present {}",
                p.delivery, p.render_by, p.decision.presentation
            ),
            MUTED,
        ))
}

impl Render for Lab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = self.draft;
        let width = window.viewport_size().width;
        let span = if s.end == FRAMES {
            format!("from {}", s.at)
        } else {
            crate::operator::pictures(s.at as u64, s.end as u64)
        };
        let compact = width < px(780.);
        let report = match &self.model {
            Some(model) => results(s, model, self.inspect, cx).when(self.inspect.is_none(), |el| {
                el.children(self.delay_result(cx))
            }),
            None if s.notice >= s.minimum_notice() => {
                text("Model capacity exceeded. Reset the scenario.", AMBER)
            }
            None => div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_2()
                .child(text("Edit too late", AMBER).text_2xl())
                .child(format!(
                    "{} frames needed: {} read + {} render + 1 handoff",
                    s.minimum_notice(),
                    s.read_ticks,
                    s.render_ticks
                ))
                .child(text("No revised output simulated.", MUTED))
                .child(
                    text(
                        format!("Enter · Set notice to {} frames", s.minimum_notice()),
                        MINT,
                    )
                    .id("allow-read")
                    .rounded_md()
                    .p_2()
                    .bg(rgb(PANEL))
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(move |lab, _, _, cx| {
                        if lab.draft == s {
                            lab.allow_read();
                            cx.notify();
                        }
                    })),
                ),
        };
        div().id("pipeline").size_full().overflow_y_scroll().track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key)).bg(rgb(0x0e1722)).text_color(rgb(0xf2f6fa)).text_sm()
            .child(div().p_4().flex().flex_col().gap_3()
                .child(self.header(cx))
                .children(self.sample.as_ref().and_then(|m| m.controls(cx)))
                .when_some(self.probe,|el,p|el.child(row().flex_wrap()
                    .child(text(p.label(self.inspect.unwrap_or(s.at)),BLUE))
                    .when_some(p.rotation,|el,cut|el.child(text(format!("Inspect original {} · {} ›",if cut.same_angle{"grade"}else{"cut"},cut.frame),BLUE)
                        .id("original-cut").px_2().bg(rgb(PANEL)).cursor_pointer()
                        .hover(|el|el.bg(rgb(0x25435b)))
                        .on_click(cx.listener(move|lab,_,_,cx| {
                            lab.inspect=Some(cut.frame);
                            cx.notify();
                        }))))))
                .when(self.trace.is_some() && self.probe.is_none(), |el| el.child(text("A/B arrival trace added to HQ arrival   ·   Copy recipe excludes trace", BLUE)))
                .when_some(self.probe.and_then(|p|p.rotation).filter(|_|self.sample.is_some()),|el,cut|
                    el.child(row().flex_wrap().child(cut.verdict()).child(text("Below: local simulation",MUTED))))
                .child(if let Some(sample) = &mut self.sample {
                    sample.panel(s, self.model.as_ref(), self.inspect, width, cx)
                } else {
                    let panel=div().rounded_md().bg(rgb(PANEL)).p_3().flex().flex_col().gap_1();
                    if let Some(cut)=self.probe.and_then(|p|p.rotation) {
                        panel.child(cut.verdict())
                            .child(format!("Simulation · {} {span} · Programme +{} s · Capture gaps only, no original output stalls",value(s,5),s.delay_seconds))
                    } else {
                        panel.child(text("Cameras A + B    →    Proxy    →    Desk decisions", BLUE))
                            .child(format!("HQ    →    Store    →    {} {span}    →    Render    →    Programme +{} s", value(s, 5), s.delay_seconds))
                    }
                })
                .child(if compact {
                    div().flex().flex_col().gap_3().child(report.flex_none()).child(self.inspector(true, cx))
                } else {
                    div().flex().gap_5().child(self.inspector(false, cx)).child(report)
                })
                .child(row().flex_wrap().child(text("↑ ↓  Select      ← →  Adjust", MUTED))
                    .children(self.lead_control(cx))
                    .child(text(if self.probe.is_some() {"R   Reset test"} else {"R   Reset"}, BLUE).id("reset").cursor_pointer()
                        .on_click(cx.listener(|lab, _, _, cx| { lab.replace(lab.reset); cx.notify(); })))))
    }
}

fn open(setup: Setup, sample: Option<sample::Monitor>) -> anyhow::Result<()> {
    Application::new().run(move |cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        window(cx, setup, sample).expect("open pipeline rehearsal");
        cx.activate(true);
    });
    Ok(())
}

fn window(cx: &mut App, setup: Setup, sample: Option<sample::Monitor>) -> anyhow::Result<()> {
    let Setup {
        draft,
        trace,
        inspect,
        probe,
    } = setup;
    let height = match (sample.is_some(), probe.is_some()) {
        (true, true) => 872.,
        (true, false) => 808.,
        (false, _) => 704.,
    };
    let bounds = Bounds::centered(None, size(px(940.), px(height)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus);
            cx.new(|_| Lab {
                // The generic recipe would silently add 50 HQ ticks
                // and move the edit away from the selected transition.
                reset: if probe.is_some() {
                    draft
                } else {
                    Scenario::default()
                },
                probe,
                undo: Default::default(),
                redo: Vec::new(),
                sweep: Default::default(),
                sample,
                inspect,
                focus,
                field: 2,
                draft,
                model: Model::new(draft, trace.as_deref()),
                trace,
                notice: None,
            })
        },
    )?;
    Ok(())
}
