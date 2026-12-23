//! Read-only paired MXL probe. Align the two sampling windows by source
//! index. Overruns are clock events, not evidence of a missing picture.
use super::{AMBER, BLUE, MINT, MUTED, PANEL, row, text};
use anyhow::{Result, ensure};
use gpui::{
    Application, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size,
};
use replay_pipeline::rehearsal::{ArrivalTrace, FRAMES, Scenario};
use serde::Deserialize;
use std::{io::Read, path::Path};
mod graded;

#[derive(Deserialize)]
struct Report {
    history: Option<[usize; 2]>,
    capture_lag: usize,
    #[serde(default)]
    publication_offset: usize,
    maximum_lag: usize,
    proxy_flows: [String; 2],
    input_flows: [String; 2],
    input_sources: Option<[Option<String>; 2]>,
    sample: Sample,
}

// Saved probes can predate the SDK tail-slot correction. Keep the
// original observations but never advise using the writer's slot.
fn lag_limit(history: Option<[usize; 2]>, offset: usize, reported: usize) -> usize {
    history.map_or(reported, |[a, b]| {
        reported.min(offset.saturating_add(a.min(b).saturating_sub(2)))
    })
}

/// A preflight tests availability, not recording. A simulated write
/// costs one extra tick; a missed first HQ sample is skipped permanently
/// in this rehearsal, even if the diagnostic follow-up succeeded.
#[derive(Clone, Copy, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeWindow {
    pub(super) first_grain: u64,
    pub(super) capture_lag: u16,
    pub(super) proxy_misses: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) rotation: Option<super::combined::WindowCut>,
}

impl ProbeWindow {
    pub fn validate(self, trace: Option<&ArrivalTrace>) -> Result<()> {
        let trace =
            trace.ok_or_else(|| anyhow::anyhow!("Probe window requires an arrival trace"))?;
        ensure!(
            (1..=1800).contains(&self.capture_lag)
                && self
                    .first_grain
                    .checked_add(FRAMES as u64 + u64::from(self.capture_lag))
                    .is_some()
                && self.proxy_misses <= FRAMES
                && trace
                    .iter()
                    .flatten()
                    .flatten()
                    .all(|&n| n == self.capture_lag + 1),
            "Invalid simulated probe window"
        );
        if let Some(cut) = self.rotation {
            cut.validate(self.first_grain, self.capture_lag, trace)?;
        }
        Ok(())
    }
    pub fn label(self, slot: usize) -> String {
        if let Some(cut) = self.rotation {
            return cut.label(
                self.first_grain + slot as u64,
                self.capture_lag,
                self.proxy_misses,
            );
        }
        format!(
            "Grain {}   ·   HQ sample +{} ms   ·   Assumed write 20 ms   ·   Proxy misses: {} (outside model)",
            self.first_grain + slot as u64,
            self.capture_lag * 20,
            self.proxy_misses
        )
    }
}

#[derive(Deserialize)]
struct Sample {
    #[serde(default)]
    slowest_checks: Vec<Check>,
    first_grain: u64,
    first_probe_tick: u64,
    frames: usize,
    angles: [Lane; 2],
    proxies: [Lane; 2],
    current: Option<Current>,
    overruns: Vec<usize>,
    peak_finish_us: u64,
    clean: bool,
}

#[derive(Deserialize)]
struct Check {
    turn: usize,
    wake_us: u64,
    after_proxy_us: u64,
    after_first_hq_us: Option<u64>,
    after_hq_us: u64,
    finish_us: u64,
    followups: usize,
}

fn overrun_detail(checks: &[Check], overruns: &[usize], first: u64, peak: u64) -> Option<String> {
    let c = checks.first()?;
    let tick = first.checked_add(c.turn as u64)?;
    let first_hq = c.after_first_hq_us.unwrap_or(c.after_proxy_us);
    let ends = [
        c.wake_us,
        c.after_proxy_us,
        first_hq,
        c.after_hq_us,
        c.finish_us,
    ];
    if c.finish_us != peak || !overruns.contains(&c.turn) || !ends.is_sorted() || c.followups > 4 {
        return None;
    }
    let names = ["wake", "proxies", "HQ 1", "HQ 2", "follow-up / reporting"];
    let mut prev = 0;
    let (name, us) = names
        .into_iter()
        .zip(ends)
        .map(|(name, end)| {
            let elapsed = end - prev;
            prev = end;
            (name, elapsed)
        })
        .max_by_key(|&(_, us)| us)?;
    Some(format!(
        "Tick {tick}: {:.3} ms total, longest interval {name} {:.3} ms",
        peak as f64 / 1000.,
        us as f64 / 1000.
    ))
}

#[derive(Deserialize)]
struct Current {
    unavailable: [Vec<usize>; 2],
    wait_until_us: u64,
    peak_wake_us: u64,
    peak_finish_us: u64,
    overruns: Vec<usize>,
}

#[derive(Deserialize)]
struct Lane {
    unavailable: Vec<usize>,
    seen_one_tick_later: Vec<usize>,
}

impl Lane {
    fn valid(&self, n: usize) -> bool {
        ordered(&self.unavailable, n)
            && ordered(&self.seen_one_tick_later, n)
            && self.seen_one_tick_later.iter().all(|&i| self.missing(i))
    }
    fn missing(&self, i: usize) -> bool {
        self.unavailable.binary_search(&i).is_ok()
    }
    fn status(&self, i: usize) -> (&'static str, u32) {
        if !self.missing(i) {
            ("Available", MINT)
        } else if self.seen_one_tick_later.binary_search(&i).is_ok() {
            ("Seen 20 ms later", BLUE)
        } else {
            ("Absent on both checks", AMBER)
        }
    }
}

fn ordered(xs: &[usize], limit: usize) -> bool {
    xs.windows(2).all(|p| p[0] < p[1]) && xs.last().is_none_or(|&n| n < limit)
}

pub(super) fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(j, c)| {
            if matches!(j, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
            }
        })
}

impl Sample {
    fn status(&self, lane: usize, i: usize) -> (&'static str, u32) {
        let baseline = self.lanes()[lane].1;
        if lane < 2
            && let Some(current) = &self.current
        {
            let early = current.unavailable[lane].binary_search(&i).is_err();
            return match (early, baseline.missing(i)) {
                (true, false) => ("Both available", MINT),
                (false, false) => ("Missed current · available at +20 ms", BLUE),
                (true, true) => ("Current available · missed +20 ms", AMBER),
                (false, true) if baseline.seen_one_tick_later.binary_search(&i).is_ok() => {
                    ("Missed both · seen at +40 ms", BLUE)
                }
                (false, true) => ("Absent on all checks", AMBER),
            };
        }
        baseline.status(i)
    }
    fn overruns(&self) -> usize {
        self.overruns.len() + self.current.as_ref().map_or(0, |v| v.overruns.len())
    }
    fn lanes(&self) -> [(&'static str, &Lane); 4] {
        [
            ("Proxy A", &self.proxies[0]),
            ("Proxy B", &self.proxies[1]),
            ("HQ A", &self.angles[0]),
            ("HQ B", &self.angles[1]),
        ]
    }
    fn missing(&self, i: usize) -> bool {
        self.angles.iter().any(|lane| lane.missing(i)) || self.proxy_missed(i)
    }
    fn proxy_missed(&self, i: usize) -> bool {
        self.proxies.iter().any(|lane| lane.missing(i))
            || self
                .current
                .as_ref()
                .is_some_and(|v| v.unavailable.iter().any(|m| m.binary_search(&i).is_ok()))
    }
    fn next(&self, from: usize) -> Option<usize> {
        (from..self.frames)
            .chain(0..from)
            .find(|&i| self.missing(i))
    }
}

impl Report {
    fn limit(&self) -> usize {
        lag_limit(self.history, self.publication_offset, self.maximum_lag)
    }
    fn rehearsal(&self, slot: usize) -> Result<super::Setup> {
        let s = &self.sample;
        ensure!(
            s.overruns() == 0,
            "Repeat the probe without clock overruns first"
        );
        ensure!(
            s.frames >= FRAMES,
            "Sample at least 200 pictures to rehearse a cut"
        );
        ensure!(slot < s.frames, "Frame outside input sample");
        let start = slot.saturating_sub(FRAMES / 2).min(s.frames - FRAMES);
        let probe = ProbeWindow {
            rotation: None,
            first_grain: s.first_grain + start as u64,
            capture_lag: self.capture_lag.try_into()?,
            proxy_misses: (start..start + FRAMES)
                .filter(|&i| s.proxy_missed(i))
                .count(),
        };
        let trace = std::array::from_fn(|i| {
            std::array::from_fn(|camera| {
                (!s.angles[camera].missing(start + i)).then_some(probe.capture_lag + 1)
            })
        });
        let at = slot - start;
        // Allow half a second beyond sampling, rounded up to a whole
        // second in the lab's 10–30 second presentation range.
        let draft = Scenario {
            at,
            arrival: 0,
            stall: 0,
            delay_seconds: u8::try_from((self.capture_lag + 25).div_ceil(50).clamp(10, 30))?,
            ..Scenario::default()
        };
        Ok(super::Setup {
            draft,
            trace: Some(Box::new(trace)),
            inspect: Some(at),
            probe: Some(probe),
        })
    }

    fn validate(&self) -> Result<()> {
        let s = &self.sample;
        ensure!(
            (1..=1500).contains(&s.frames)
                && self.publication_offset < self.capture_lag
                && self.capture_lag <= self.maximum_lag
                && self.maximum_lag <= 1800,
            "Invalid paired timing"
        );
        ensure!(
            s.first_grain
                .checked_add((s.frames + self.capture_lag) as u64)
                .is_some()
                && s.first_probe_tick == s.first_grain + 1,
            "Invalid proxy origin"
        );
        let ids = [
            &self.proxy_flows[0],
            &self.proxy_flows[1],
            &self.input_flows[0],
            &self.input_flows[1],
        ];
        for (i, id) in ids.iter().enumerate() {
            ensure!(uuid(id) && !ids[..i].contains(id), "Invalid paired Flow");
        }
        for (_, lane) in s.lanes() {
            ensure!(lane.valid(s.frames), "Invalid sample indices");
        }
        if let Some(current) = &s.current {
            ensure!(
                current.wait_until_us == 12_000
                    && current.peak_wake_us <= current.peak_finish_us
                    && current.unavailable.iter().all(|m| ordered(m, s.frames))
                    && ordered(&current.overruns, s.frames)
                    && current.overruns.is_empty() == (current.peak_finish_us < 20_000),
                "Invalid current proxy check"
            );
        }
        ensure!(
            ordered(&s.overruns, s.frames + self.capture_lag)
                && s.overruns.is_empty() == (s.peak_finish_us < 20_000)
                && s.clean == (s.overruns() == 0 && s.next(0).is_none()),
            "Inconsistent probe verdict"
        );
        Ok(())
    }
    fn advice(&self) -> String {
        let s = &self.sample;
        let late: usize = s.angles.iter().map(|l| l.seen_one_tick_later.len()).sum();
        let absent = s.angles.iter().map(|l| l.unavailable.len()).sum::<usize>() - late;
        if let Some(turn) = s.current.as_ref().and_then(|c| c.overruns.first()) {
            format!(
                "Current proxy probe exceeded 20 ms at Grain {}. Repeat before judging availability.",
                s.first_grain + *turn as u64
            )
        } else if let Some(turn) = s.overruns.first() {
            if let Some(detail) = overrun_detail(
                &s.slowest_checks,
                &s.overruns,
                s.first_probe_tick,
                s.peak_finish_us,
            ) {
                return format!("{detail}. Repeat the probe.");
            }
            format!(
                "Probe exceeded 20 ms at tick {}. Repeat before judging input timing.",
                s.first_probe_tick + *turn as u64
            )
        } else if s
            .current
            .as_ref()
            .is_some_and(|c| c.peak_wake_us >= c.wait_until_us)
        {
            "A current probe started after the wait cutoff. Repeat before judging the producer."
                .into()
        } else if s.proxies.iter().any(|l| !l.unavailable.is_empty()) {
            "Check proxy delivery first. Increasing HQ lag cannot help the early picture.".into()
        } else if s
            .current
            .as_ref()
            .is_some_and(|v| v.unavailable.iter().any(|m| !m.is_empty()))
        {
            "Current proxies missed, but +20 ms passed. Try the default one-tick camera lookback."
                .into()
        } else if self.limit() <= self.publication_offset {
            "Legacy history cannot fit one tick of sampling slack. Increase producer history."
                .into()
        } else if self.capture_lag > self.limit() {
            format!(
                "Legacy HQ lag reaches the writer slot. Retest at ≤{} ticks or increase history.",
                self.limit()
            )
        } else if s.clean {
            "All windows passed. This checks local availability, not desk delivery or recording."
                .into()
        } else if self.capture_lag < self.limit() && late > 0 {
            format!(
                "{late} HQ seen next tick, {absent} absent twice. Test more lag within history and recheck output delay."
            )
        } else if late > 0 && self.capture_lag == 1800 {
            "At maximum lag. Check producer timing before retesting.".into()
        } else if late > 0 {
            format!("{late} HQ seen next tick. Increase producer history before testing more lag.")
        } else {
            "Check HQ publication and history. Two failed reads do not prove loss.".into()
        }
    }
}

const PAGE: usize = 200;
struct View {
    alternate: Option<graded::Comparison>,
    delta: Option<graded::Delta>,
    comparison: Option<graded::Comparison>,
    report: Report,
    slot: usize,
    focus: gpui::FocusHandle,
    failed: bool,
}

impl View {
    fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.alternate.is_some() {
            std::mem::swap(&mut self.comparison, &mut self.alternate);
            cx.notify();
        }
    }
    fn range(&self) -> std::ops::Range<usize> {
        self.comparison
            .as_ref()
            .map_or(0..self.report.sample.frames, |c| c.start..c.end)
    }
    fn status(&self, lane: usize, i: usize) -> (&'static str, u32) {
        if lane < 4 {
            return self.report.sample.status(lane, i);
        }
        let (l, j) = self.comparison.as_ref().unwrap().lane(lane - 4, i);
        l.status(j)
    }
    fn navigate(&mut self, key: &str) {
        let range = self.range();
        self.slot = match key {
            "left" => self.slot.saturating_sub(1),
            "right" => self.slot + 1,
            "pageup" => self.slot.saturating_sub(PAGE),
            "pagedown" => self.slot + PAGE,
            "home" => range.start,
            "end" => range.end - 1,
            "m" => match &self.comparison {
                Some(c) => c.next(&self.report, self.slot + 1),
                None => self.report.sample.next(self.slot + 1),
            }
            .unwrap_or(self.slot),
            _ => return,
        }
        .clamp(range.start, range.end - 1);
    }
    fn rehearse(&mut self, cx: &mut Context<Self>) {
        if let Ok(setup) = self.report.rehearsal(self.slot) {
            self.failed = super::window(cx, setup, None).is_err();
            cx.notify();
        }
    }

    fn action(&self, cx: &Context<Self>) -> gpui::Div {
        if self.failed {
            return text("Unable to open rehearsal", AMBER);
        }
        let slot = self.slot;
        let s = &self.report.sample;
        if s.frames < FRAMES {
            return text("Sample 200+ frames to rehearse a cut", MUTED);
        }
        if s.overruns() != 0 {
            return text("Repeat without overruns to rehearse", AMBER);
        }
        div().child(
            text("R   Rehearse A → B here", BLUE)
                .id("rehearse-cut")
                .cursor_pointer()
                .rounded_md()
                .px_2()
                .py_1()
                .bg(rgb(PANEL))
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.slot == slot {
                        v.rehearse(cx)
                    }
                })),
        )
    }
    fn strip(&self, index: usize, cx: &Context<Self>) -> gpui::Div {
        let sample = &self.report.sample;
        let name = match index {
            4 => "Relay",
            5 => "Grade",
            _ => sample.lanes()[index].0,
        };
        let range = self.range();
        let n = range.len();
        let start = range.start + (self.slot - range.start) / PAGE * PAGE;
        let end = (start + PAGE).min(range.end);
        let height = if self.comparison.is_some() { 17. } else { 24. };
        let mut plot = div().flex().w_full().h(px(height)).bg(rgb(PANEL));
        for i in start..end {
            let (_, color) = self.status(index, i);
            let grain = sample.first_grain + i as u64;
            plot = plot.child(
                div()
                    .id((name, i))
                    .tooltip(move |_, cx| {
                        cx.new(|_| super::TimelineTip(format!("Frame {i} · Grain {grain}")))
                            .into()
                    })
                    .w(gpui::relative(1. / PAGE as f32))
                    .h_full()
                    .cursor_pointer()
                    .bg(rgb(if color == MINT { 0x27645d } else { color }))
                    .when(i == self.slot, |el| {
                        el.border_1().border_color(rgb(0xffffff))
                    })
                    .hover(|el| el.border_1().border_color(rgb(0xc7d6df)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.slot = i;
                        cx.notify();
                    })),
            );
        }
        let (state, color) = self.status(index, self.slot);
        let available = range
            .clone()
            .filter(|&i| {
                if index < 4 {
                    !sample.lanes()[index].1.missing(i)
                } else {
                    let (lane, j) = self.comparison.as_ref().unwrap().lane(index - 4, i);
                    !lane.missing(j)
                }
            })
            .count();
        let counts = if index < 2
            && let Some(c) = &sample.current
        {
            format!(
                "{name}    {} current   ·   {} at +20 ms",
                range
                    .filter(|i| c.unavailable[index].binary_search(i).is_err())
                    .count(),
                available
            )
        } else {
            format!("{name}    {available} / {n} available")
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(row().flex_wrap().child(counts).child(text(state, color)))
            .child(plot)
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let r = &self.report;
        let s = &r.sample;
        let range = self.range();
        let n = range.end;
        let slot = self.slot;
        let start = range.start + (slot - range.start) / PAGE * PAGE;
        let grain = s.first_grain + slot as u64;
        let complete = (0..n).filter(|&i| !s.missing(i)).count();
        let verdict = if r.capture_lag > r.limit() {
            text("Legacy lag · Retest", AMBER)
        } else if s.clean {
            text("Sample passed", MINT)
        } else {
            text("Sample failed", AMBER)
        };
        let mut body = if let Some(c) = &self.comparison {
            let legacy = c.lag > c.limit || r.capture_lag > r.limit();
            let passed = c.complete == range.len() && !legacy;
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_4()
                .child(
                    row()
                        .flex_wrap()
                        .child(
                            div()
                                .text_2xl()
                                .child(format!("Proxy → HQ → grade {}", c.camera)),
                        )
                        .child(
                            text(
                                format!(
                                    "Lag {} ticks   ·   {} / {} complete{}",
                                    c.lag,
                                    c.complete,
                                    range.len(),
                                    if self.delta.is_some() { "   L ›" } else { "" }
                                ),
                                if passed { MINT } else { AMBER },
                            )
                            .text_xl()
                            .id("active-receiver")
                            .when(self.delta.is_some(), |el| {
                                el.cursor_pointer()
                                    .hover(|el| el.bg(rgb(PANEL)))
                                    .on_click(cx.listener(|v, _, _, cx| v.toggle(cx)))
                            }),
                        ),
                )
                .when(legacy, |el| {
                    el.child(text(
                        "Legacy lag reaches a writer slot · Increase history and repeat before use",
                        AMBER,
                    ))
                })
                .child(text(
                    format!(
                        "Frames {}–{} of {}   ·   Availability only   ·   Process {}",
                        range.start,
                        range.end - 1,
                        s.frames,
                        c.process
                    ),
                    MUTED,
                ))
                .child(
                    row()
                        .flex_wrap()
                        .child(format!("Source frame {slot}   ·   Grain {grain}"))
                        .child(text(
                            format!("Showing {start}–{}", (start + PAGE).min(n) - 1),
                            MUTED,
                        )),
                )
        } else {
            div().flex().flex_col().gap_2().p_4()
            .child(row().flex_wrap().child(div().text_2xl().child("Paired input preflight")).child(verdict.text_xl()).child(self.action(cx)))
            .child(text(format!("HQ lag {} ticks   ·   History limit {}   ·   Earliest output +{} ms",r.capture_lag,r.limit(),(r.capture_lag+2)*20),if r.capture_lag>r.limit(){AMBER}else{MUTED}))
            .child(format!("{complete} / {n} complete sets   ·   {} probe overruns   ·   Baseline peak {:.2} ms",s.overruns(),s.peak_finish_us as f64/1000.))
            .child(text(r.advice(),if s.clean && r.capture_lag<=r.limit(){MUTED}else{AMBER}))
            .child(row().flex_wrap().child(format!("Source frame {slot}   ·   Grain {grain}"))
                .child(text(format!("Showing {start}–{}",(start+PAGE).min(n)-1),MUTED)))
        };
        for i in 0..4 {
            if i == 0 || i == 2 {
                let label = if i == 0
                    && let Some(c) = &s.current
                {
                    format!(
                        "PROXY    Current (wait until +12 ms)   ·   Probe peak {:.2} ms   ·   +20 ms at tick {}",
                        c.peak_finish_us as f64 / 1000.,
                        grain + 1
                    )
                } else if i == 0 {
                    format!("PROXY    +20 ms   ·   Tick {}", grain + 1)
                } else {
                    format!(
                        "HQ    +{} ms   ·   Tick {}   ·   {} ms sampling slack",
                        r.capture_lag * 20,
                        grain + r.capture_lag as u64,
                        (r.capture_lag - r.publication_offset) * 20
                    )
                };
                body = body.child(text(label, MUTED));
            }
            body = body.child(self.strip(i, cx));
        }
        if let Some(c) = &self.comparison {
            body = body
                .child(text(
                    format!(
                        "RECEIVER {}    +{} ms   ·   Tick {}   ·   {} ms after HQ sample",
                        c.camera,
                        c.lag * 20,
                        grain + c.lag as u64,
                        (c.lag - r.capture_lag) * 20
                    ),
                    MUTED,
                ))
                .child(self.strip(4, cx))
                .child(self.strip(5, cx));
        }
        if let Some(c) = &self.comparison {
            let (message, color) = c.diagnosis(r, slot);
            body = body.child(text(message, color));
            if let Some(delta) = &self.delta {
                body = body.child(
                    text(delta.label(c.lag), BLUE)
                        .id("compare-lag")
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(PANEL)))
                        .on_click(cx.listener(|v, _, _, cx| v.toggle(cx))),
                );
            }
        }
        div().id("preflight").size_full().overflow_y_scroll().bg(rgb(0x0e1722)).text_sm().text_color(rgb(0xf2f6fa))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v,e:&gpui::KeyDownEvent,_,cx|{
                if e.keystroke.key=="r" && !e.is_held && v.comparison.is_none() {v.rehearse(cx);return;}
                if e.keystroke.key=="l" && !e.is_held {v.toggle(cx);return;}
                v.navigate(&e.keystroke.key);cx.notify();
            }))
            .child(body.child(row().flex_wrap().child(text("Green · available",MINT)).child(text("Blue · seen later",BLUE)).child(text("Amber · unavailable",AMBER)))
            .child(text("Click or ← → inspect   ·   M next incomplete set   ·   Page Up / Down   ·   Home / End",MUTED)))
    }
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(131073)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 131072, "Probe exceeds 128 KiB");
    Ok(serde_json::from_slice(&bytes)?)
}
fn load(path: &Path) -> Result<Report> {
    let report: Report = read(path)?;
    report.validate()?;
    Ok(report)
}

pub(super) fn rehearsal(path: &Path, slot: usize) -> Result<super::Setup> {
    load(path)?.rehearsal(slot)
}

pub(super) fn open(
    path: &Path,
    receiver: Option<&Path>,
    later: Option<&Path>,
    json: bool,
) -> Result<()> {
    let report = load(path)?;
    let mut comparison = receiver
        .map(|path| read::<graded::Receiver>(path)?.join(&report))
        .transpose()?;
    let mut alternate = later
        .map(|path| read::<graded::Receiver>(path)?.join(&report))
        .transpose()?;
    let delta = match (&mut comparison, &mut alternate) {
        (Some(a), Some(b)) => Some(a.compare(&report, b)?),
        _ => None,
    };
    if json {
        ensure!(delta.is_some(), "Expected two receiver probes");
        println!("{}", serde_json::to_string(&delta)?);
        return Ok(());
    }
    let slot = match &comparison {
        Some(c) => c.next(&report, c.start).unwrap_or(c.start),
        None => report.sample.next(0).unwrap_or(0),
    };
    Application::new().run(move |cx| {
        let bounds = Bounds::centered(
            None,
            if alternate.is_some() {
                size(px(880.), px(650.))
            } else if comparison.is_some() {
                size(px(880.), px(610.))
            } else {
                size(px(820.), px(574.))
            },
            cx,
        );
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
                let focus = cx.focus_handle();
                window.focus(&focus);
                cx.new(|_| View {
                    alternate,
                    delta,
                    comparison,
                    report,
                    failed: false,
                    slot,
                    focus,
                })
            },
        )
        .expect("open input probe");
        cx.activate(true);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paired() -> Report {
        let lane = || Lane {
            unavailable: vec![],
            seen_one_tick_later: vec![],
        };
        let id = |i| format!("d3586f72-e702-40da-9a38-20462854410{i}");
        Report {
            history: Some([10, 10]),
            capture_lag: 54,
            publication_offset: 50,
            maximum_lag: 59,
            proxy_flows: [id(1), id(2)],
            input_flows: [id(3), id(4)],
            input_sources: Some([Some(id(5)), Some(id(6))]),
            sample: Sample {
                slowest_checks: vec![],
                frames: 201,
                first_grain: 1000,
                first_probe_tick: 1001,
                proxies: [lane(), lane()],
                current: None,
                angles: [lane(), lane()],
                overruns: vec![],
                peak_finish_us: 8000,
                clean: false,
            },
        }
    }

    #[test]
    fn probe_diagnosis_uses_one_turn_and_rejects_backwards_intervals() {
        let mut checks = [Check {
            turn: 31,
            wake_us: 3100,
            after_proxy_us: 3200,
            after_first_hq_us: Some(5100),
            after_hq_us: 20990,
            finish_us: 21000,
            followups: 0,
        }];
        let detail = overrun_detail(&checks, &[7, 31], 1000, 21000).unwrap();
        assert_eq!(
            detail,
            "Tick 1031: 21.000 ms total, longest interval HQ 2 15.890 ms"
        );
        assert!(overrun_detail(&checks, &[7], 1000, 21000).is_none());
        checks[0].after_first_hq_us = Some(3000);
        assert!(overrun_detail(&checks, &[31], 1000, 21000).is_none());
    }

    #[test]
    fn diagnosis_names_only_missed_current_proxies_that_passed_at_twenty_ms() {
        let mut input = paired();
        input.sample.current = Some(Current {
            unavailable: [vec![25], vec![25, 26]],
            wait_until_us: 12000,
            peak_wake_us: 30,
            peak_finish_us: 15000,
            overruns: vec![],
        });
        input.validate().unwrap();
        let comparison = serde_json::from_value::<graded::Receiver>(receiver(&input))
            .unwrap()
            .join(&input)
            .unwrap();
        assert!(comparison.diagnosis(&input, 25).0.contains("A + B"));
        assert!(
            comparison
                .diagnosis(&input, 26)
                .0
                .contains("proxy B missed")
        );
        input.sample.proxies[1].unavailable.push(26);
        assert!(
            !comparison
                .diagnosis(&input, 26)
                .0
                .contains("available at +20 ms")
        );
    }

    #[test]
    fn later_probe_preserves_new_misses_and_never_rescues_an_input_gap() {
        let mut input = paired();
        input.sample.proxies[1].unavailable = vec![26];
        input.validate().unwrap();
        let early = receiver(&input);
        let mut late = early.clone();
        late["capture_lag"] = 59.into();
        late["sample"]["first_grain"] = 1025.into();
        late["sample"]["first_probe_tick"] = 1084.into();
        let join = |doc| {
            serde_json::from_value::<graded::Receiver>(doc)
                .unwrap()
                .join(&input)
                .unwrap()
        };
        let mut a = join(early.clone());
        let mut b = join(late.clone());
        let delta = a.compare(&input, &mut b).unwrap();
        assert_eq!((a.start, a.end, b.start, b.end), (25, 120, 25, 120));
        assert_eq!(delta.gained, vec![1027]);
        assert_eq!(delta.lost, vec![1032]);
        assert_eq!(delta.failed_both, vec![1026]);
        assert_eq!(a.next(&input, 27), Some(27));
        assert_eq!(b.next(&input, 27), Some(32));
        assert!(b.compare(&input, &mut a).is_err());
        late["grades"][0]["process_list"] = "different".into();
        assert!(join(early).compare(&input, &mut join(late)).is_err());
    }

    #[test]
    fn historical_history_limit_does_not_recommend_the_reserved_tail() {
        let mut r = paired();
        r.history = Some([10, 6]);
        assert_eq!(r.limit(), 54);
        r.sample.angles[0].unavailable = vec![0];
        r.sample.angles[0].seen_one_tick_later = vec![0];
        r.validate().unwrap();
        assert!(r.advice().contains("Increase producer history"));
        r.capture_lag = 55;
        assert!(r.advice().contains("writer slot"));
        let mut doc = receiver(&r);
        doc["history"] = serde_json::json!([9, 10]);
        let c = serde_json::from_value::<graded::Receiver>(doc)
            .unwrap()
            .join(&r)
            .unwrap();
        assert_eq!((c.lag, c.limit), (58, 57));
    }

    #[test]
    fn receiver_offsets_use_the_same_absolute_grain_in_both_directions() {
        let mut input = paired();
        input.sample.angles[0].unavailable = vec![2, 24];
        input.validate().unwrap();
        let mut doc = receiver(&input);
        let join = |doc: &serde_json::Value| {
            serde_json::from_value::<graded::Receiver>(doc.clone())
                .unwrap()
                .join(&input)
                .unwrap()
        };
        let c = join(&doc);
        assert_eq!((c.camera, c.start, c.end, c.complete), ('B', 20, 120, 98));
        assert_eq!(c.next(&input, 20), Some(24));
        assert_eq!(c.next(&input, 25), Some(27));
        assert_eq!(c.next(&input, 28), Some(24));
        let (lane, i) = c.lane(1, 27);
        assert!(lane.missing(i));
        assert_eq!(lane.status(i).0, "Seen 20 ms later");
        doc["sample"]["first_grain"] = 995.into();
        doc["sample"]["first_probe_tick"] = 1053.into();
        let c = join(&doc);
        assert_eq!((c.start, c.end, c.complete), (0, 95, 93));
        let (lane, i) = c.lane(1, 2);
        assert!(lane.missing(i));
    }

    fn receiver(input: &Report) -> serde_json::Value {
        let flow = "162ed7ca-b92b-405e-b23f-ae0eb2972183";
        let parent = &input.input_flows[1];
        let source = &input.input_sources.as_ref().unwrap()[1];
        serde_json::json!({
            "capture_lag":58,"maximum_lag":59,"publication_offset":50,
            "input_sources":[source,source],"input_flows":[parent,flow],
            "grades":[{"parents":[parent],"flow":flow,"process_list":"test-1"}],
            "sample":{"first_grain":1020,"first_probe_tick":1078,"frames":100,"overruns":[],
                "peak_finish_us":7000,"clean":false,"angles":[
                    {"unavailable":[],"seen_one_tick_later":[]},
                    {"unavailable":[7],"seen_one_tick_later":[7]}]}
        })
    }

    #[test]
    fn receiver_refuses_wrong_lineage_time_and_unreliable_checks() {
        let mut input = paired();
        input.sample.clean = true;
        input.validate().unwrap();
        for path in [
            "/input_sources/0",
            "/input_sources/1",
            "/grades/0/parents/0",
            "/grades/0/flow",
            "/input_flows/0",
        ] {
            let mut doc = receiver(&input);
            *doc.pointer_mut(path).unwrap() = input.input_flows[0].clone().into();
            assert!(
                serde_json::from_value::<graded::Receiver>(doc)
                    .unwrap()
                    .join(&input)
                    .is_err(),
                "{path}"
            );
        }
        for (first, tick) in [(1201, 1259), (1020, 1079), (u64::MAX, 57)] {
            let mut doc = receiver(&input);
            doc["sample"]["first_grain"] = first.into();
            doc["sample"]["first_probe_tick"] = tick.into();
            assert!(
                serde_json::from_value::<graded::Receiver>(doc)
                    .unwrap()
                    .join(&input)
                    .is_err()
            );
        }
        let mut doc = receiver(&input);
        doc["sample"]["overruns"] = serde_json::json!([3]);
        doc["sample"]["peak_finish_us"] = 20000.into();
        assert!(
            serde_json::from_value::<graded::Receiver>(doc)
                .unwrap()
                .join(&input)
                .is_err()
        );
    }

    #[test]
    fn rehearsal_centres_or_clamps_without_using_late_rescues_or_proxy_gaps_as_hq() {
        let mut r = paired();
        r.sample.frames = 400;
        r.sample.proxies[1].unavailable = vec![197];
        r.sample.angles[1].unavailable = vec![198, 199, 399];
        r.sample.angles[1].seen_one_tick_later = vec![199];
        r.validate().unwrap();
        for (slot, start, at, misses) in [(0, 0, 0, 2), (199, 99, 100, 1), (399, 200, 199, 1)] {
            let setup = r.rehearsal(slot).unwrap();
            assert_eq!(setup.draft.at, at);
            let p = setup.probe.unwrap();
            assert_eq!(p.first_grain, 1000 + start);
            assert_eq!(p.proxy_misses, usize::from(slot != 399));
            p.validate(setup.trace.as_deref()).unwrap();
            let model = setup.draft.run_with(setup.trace.as_deref()).unwrap();
            assert_eq!(model.misses, misses);
            assert_eq!(model.frames[0].recorded, Some(55));
        }
        assert!(r.rehearsal(400).is_err());
        r.sample.overruns.push(16);
        assert!(r.rehearsal(0).is_err());
        r.sample.overruns.clear();
        r.sample.frames = 199;
        assert!(r.rehearsal(0).is_err());
    }

    #[test]
    fn current_probe_never_hides_a_failed_baseline_or_turns_a_late_check_into_success() {
        let mut r = paired();
        r.sample.current = Some(Current {
            unavailable: [vec![], vec![50]],
            wait_until_us: 12_000,
            peak_wake_us: 35,
            peak_finish_us: 12_150,
            overruns: vec![],
        });
        r.validate().unwrap();
        assert_eq!(r.sample.next(0), Some(50));
        assert_eq!(r.sample.status(1, 50).1, BLUE);
        assert!(r.advice().contains("one-tick"));
        r.sample.clean = true;
        assert!(r.validate().is_err());
        r.sample.clean = false;
        r.sample.proxies[0].unavailable.push(11);
        assert_eq!(r.sample.next(0), Some(11));
        assert_eq!(r.sample.status(0, 11).1, AMBER);
        assert!(!r.advice().contains("one-tick"));
        r.sample.current.as_mut().unwrap().unavailable[1].push(201);
        assert!(r.validate().is_err());
    }

    #[test]
    fn followup_does_not_clear_a_miss_or_move_it_to_another_picture() {
        let mut r = paired();
        r.sample.angles[1].unavailable = vec![0, 200];
        r.sample.angles[1].seen_one_tick_later = vec![200];
        r.validate().unwrap();
        assert_eq!(r.sample.next(1), Some(200));
        assert_eq!(r.sample.next(201), Some(0));
        assert_eq!(r.sample.angles[1].status(200).1, BLUE);
        assert_eq!(r.sample.proxies[1].status(200).1, MINT);
        r.sample.clean = true;
        assert!(r.validate().is_err());
        r.sample.clean = false;
        r.sample.angles[1].seen_one_tick_later = vec![199];
        assert!(r.validate().is_err());
    }
}
