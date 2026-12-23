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

#[derive(Deserialize)]
struct Report {
    capture_lag: usize,
    #[serde(default)]
    publication_offset: usize,
    maximum_lag: usize,
    proxy_flows: [String; 2],
    input_flows: [String; 2],
    sample: Sample,
}

/// A preflight tests availability, not recording. A simulated write
/// costs one extra tick; a missed first HQ sample is skipped permanently
/// in this rehearsal, even if the diagnostic follow-up succeeded.
#[derive(Clone, Copy, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProbeWindow {
    first_grain: u64,
    capture_lag: u16,
    proxy_misses: usize,
}

impl ProbeWindow {
    pub fn validate(self, trace: Option<&ArrivalTrace>) -> Result<()> {
        ensure!(
            (1..=1800).contains(&self.capture_lag)
                && self
                    .first_grain
                    .checked_add(FRAMES as u64 + u64::from(self.capture_lag))
                    .is_some()
                && self.proxy_misses <= FRAMES
                && trace.is_some_and(|t| t
                    .iter()
                    .flatten()
                    .flatten()
                    .all(|&n| n == self.capture_lag + 1)),
            "Invalid simulated probe window"
        );
        Ok(())
    }
    pub fn label(self, slot: usize) -> String {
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
            ensure!(
                id.len() == 36
                    && id
                        .bytes()
                        .enumerate()
                        .all(|(j, c)| if matches!(j, 8 | 13 | 18 | 23) {
                            c == b'-'
                        } else {
                            c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
                        })
                    && !ids[..i].contains(id),
                "Invalid paired Flow"
            );
        }
        let ordered = |xs: &[usize], limit| {
            xs.windows(2).all(|p| p[0] < p[1]) && xs.last().is_none_or(|&n| n < limit)
        };
        for (_, lane) in s.lanes() {
            ensure!(
                ordered(&lane.unavailable, s.frames)
                    && ordered(&lane.seen_one_tick_later, s.frames)
                    && lane.seen_one_tick_later.iter().all(|&i| lane.missing(i)),
                "Invalid sample indices"
            );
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
        } else if s.clean {
            "All windows passed. This checks local availability, not desk delivery or recording."
                .into()
        } else if self.capture_lag < self.maximum_lag && late > 0 {
            format!(
                "{late} HQ seen next tick, {absent} absent twice. Test more lag within history and recheck output delay."
            )
        } else {
            "Check HQ publication and history. Two failed reads do not prove loss.".into()
        }
    }
}

const PAGE: usize = 200;
struct View {
    report: Report,
    slot: usize,
    focus: gpui::FocusHandle,
    failed: bool,
}

impl View {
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
        let (name, lane) = sample.lanes()[index];
        let start = self.slot / PAGE * PAGE;
        let n = self.report.sample.frames;
        let end = (start + PAGE).min(n);
        let mut plot = div().flex().w_full().h(px(24.)).bg(rgb(PANEL));
        for i in start..end {
            let (_, color) = sample.status(index, i);
            plot = plot.child(
                div()
                    .id((name, i))
                    .flex_1()
                    .h_full()
                    .cursor_pointer()
                    .bg(rgb(if i == self.slot {
                        0xffffff
                    } else if color == MINT {
                        0x27645d
                    } else {
                        color
                    }))
                    .hover(|el| el.bg(rgb(0xc7d6df)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.slot = i;
                        cx.notify();
                    })),
            );
        }
        let (state, color) = sample.status(index, self.slot);
        let counts = if index < 2
            && let Some(c) = &sample.current
        {
            format!(
                "{name}    {} current   ·   {} at +20 ms",
                n - c.unavailable[index].len(),
                n - lane.unavailable.len()
            )
        } else {
            format!("{name}    {} / {n} available", n - lane.unavailable.len())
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
        let n = s.frames;
        let slot = self.slot;
        let start = slot / PAGE * PAGE;
        let grain = s.first_grain + slot as u64;
        let complete = (0..n).filter(|&i| !s.missing(i)).count();
        let verdict = if s.clean {
            text("Sample passed", MINT)
        } else {
            text("Sample failed", AMBER)
        };
        let mut body=div().flex().flex_col().gap_2().p_4()
            .child(row().flex_wrap().child(div().text_2xl().child("Paired input preflight")).child(verdict.text_xl()).child(self.action(cx)))
            .child(text(format!("HQ lag {} ticks   ·   History limit {}   ·   Earliest output +{} ms",r.capture_lag,r.maximum_lag,(r.capture_lag+2)*20),MUTED))
            .child(format!("{complete} / {n} complete sets   ·   {} probe overruns   ·   Baseline peak {:.2} ms",s.overruns(),s.peak_finish_us as f64/1000.))
            .child(text(r.advice(),if s.clean{MUTED}else{AMBER}))
            .child(row().flex_wrap().child(format!("Source frame {slot}   ·   Grain {grain}"))
                .child(text(format!("Showing {start}–{}",(start+PAGE).min(n)-1),MUTED)));
        for i in 0..4 {
            if i == 0 || i == 2 {
                let label = if i == 0
                    && let Some(c) = &s.current
                {
                    format!(
                        "PROXY    Current (wait until +12 ms)   ·   Peak {:.2} ms   ·   +20 ms at tick {}",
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
        div().id("preflight").size_full().overflow_y_scroll().bg(rgb(0x0e1722)).text_sm().text_color(rgb(0xf2f6fa))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v,e:&gpui::KeyDownEvent,_,cx|{
                if e.keystroke.key=="r" && !e.is_held {v.rehearse(cx);return;}
                let s=&v.report.sample;
                v.slot=match e.keystroke.key.as_str(){
                    "left"=>v.slot.saturating_sub(1),"right"=>(v.slot+1).min(s.frames-1),
                    "pageup"=>v.slot.saturating_sub(PAGE),"pagedown"=>(v.slot+PAGE).min(s.frames-1),
                    "home"=>0,"end"=>s.frames-1,"m"=>s.next(v.slot+1).unwrap_or(v.slot),_=>return
                };cx.notify();
            }))
            .child(body.child(row().flex_wrap().child(text("Green · available",MINT)).child(text("Blue · seen later",BLUE)).child(text("Amber · unavailable",AMBER)))
            .child(text("Click or ← → inspect   ·   M next incomplete set   ·   Page Up / Down   ·   Home / End",MUTED)))
    }
}

fn load(path: &Path) -> Result<Report> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(131073)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 131072, "Probe exceeds 128 KiB");
    let report: Report = serde_json::from_slice(&bytes)?;
    report.validate()?;
    Ok(report)
}

pub(super) fn rehearsal(path: &Path, slot: usize) -> Result<super::Setup> {
    load(path)?.rehearsal(slot)
}

pub(super) fn open(path: &Path) -> Result<()> {
    let report = load(path)?;
    let slot = report.sample.next(0).unwrap_or(0);
    Application::new().run(move |cx| {
        let bounds = Bounds::centered(None, size(px(820.), px(574.)), cx);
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
            capture_lag: 54,
            publication_offset: 50,
            maximum_lag: 59,
            proxy_flows: [id(1), id(2)],
            input_flows: [id(3), id(4)],
            sample: Sample {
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
