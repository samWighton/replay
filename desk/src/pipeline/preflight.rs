//! Read-only paired MXL probe. Align the two sampling windows by source
//! index. Overruns are clock events, not evidence of a missing picture.
use super::{AMBER, BLUE, MINT, MUTED, PANEL, row, text};
use anyhow::{Result, ensure};
use gpui::{
    Application, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size,
};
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

#[derive(Deserialize)]
struct Sample {
    first_grain: u64,
    first_probe_tick: u64,
    frames: usize,
    angles: [Lane; 2],
    proxies: [Lane; 2],
    overruns: Vec<usize>,
    peak_finish_us: u64,
    clean: bool,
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
    fn lanes(&self) -> [(&'static str, &Lane); 4] {
        [
            ("Proxy A", &self.proxies[0]),
            ("Proxy B", &self.proxies[1]),
            ("HQ A", &self.angles[0]),
            ("HQ B", &self.angles[1]),
        ]
    }
    fn missing(&self, i: usize) -> bool {
        self.lanes().iter().any(|(_, lane)| lane.missing(i))
    }
    fn next(&self, from: usize) -> Option<usize> {
        (from..self.frames)
            .chain(0..from)
            .find(|&i| self.missing(i))
    }
}

impl Report {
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
        ensure!(
            ordered(&s.overruns, s.frames + self.capture_lag)
                && s.overruns.is_empty() == (s.peak_finish_us < 20_000)
                && s.clean == (s.overruns.is_empty() && s.next(0).is_none()),
            "Inconsistent probe verdict"
        );
        Ok(())
    }
    fn advice(&self) -> String {
        let s = &self.sample;
        let late: usize = s.angles.iter().map(|l| l.seen_one_tick_later.len()).sum();
        let absent = s.angles.iter().map(|l| l.unavailable.len()).sum::<usize>() - late;
        if let Some(turn) = s.overruns.first() {
            format!(
                "Probe exceeded 20 ms at tick {}. Repeat before judging input timing.",
                s.first_probe_tick + *turn as u64
            )
        } else if s.proxies.iter().any(|l| !l.unavailable.is_empty()) {
            "Check proxy delivery first. Increasing HQ lag cannot help the early picture.".into()
        } else if s.clean {
            "Both windows passed. This checks local availability, not desk delivery or recording."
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
}

impl View {
    fn strip(&self, name: &'static str, lane: &Lane, cx: &Context<Self>) -> gpui::Div {
        let start = self.slot / PAGE * PAGE;
        let n = self.report.sample.frames;
        let end = (start + PAGE).min(n);
        let mut plot = div().flex().w_full().h(px(24.)).bg(rgb(PANEL));
        for i in start..end {
            let (_, color) = lane.status(i);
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
        let (state, color) = lane.status(self.slot);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                row()
                    .flex_wrap()
                    .child(format!(
                        "{name}    {} / {n} available",
                        n - lane.unavailable.len()
                    ))
                    .child(text(state, color)),
            )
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
        let mut body=div().flex().flex_col().gap_3().p_4()
            .child(row().flex_wrap().child(div().text_2xl().child("Paired input preflight")).child(verdict.text_xl()))
            .child(text(format!("HQ lag {} ticks   ·   History limit {}   ·   Earliest output +{} ms",r.capture_lag,r.maximum_lag,(r.capture_lag+2)*20),MUTED))
            .child(format!("{complete} / {n} complete sets   ·   {} probe overruns   ·   Peak pass finish {:.2} ms",s.overruns.len(),s.peak_finish_us as f64/1000.))
            .child(text(r.advice(),if s.clean{MUTED}else{AMBER}))
            .child(row().flex_wrap().child(format!("Source frame {slot}   ·   Grain {grain}"))
                .child(text(format!("Showing {start}–{}",(start+PAGE).min(n)-1),MUTED)));
        for (i, (name, lane)) in s.lanes().into_iter().enumerate() {
            if i == 0 || i == 2 {
                let label = if i == 0 {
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
            body = body.child(self.strip(name, lane, cx));
        }
        div().id("preflight").size_full().overflow_y_scroll().bg(rgb(0x0e1722)).text_sm().text_color(rgb(0xf2f6fa))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v,e:&gpui::KeyDownEvent,_,cx|{
                let s=&v.report.sample;
                v.slot=match e.keystroke.key.as_str(){
                    "left"=>v.slot.saturating_sub(1),"right"=>(v.slot+1).min(s.frames-1),
                    "pageup"=>v.slot.saturating_sub(PAGE),"pagedown"=>(v.slot+PAGE).min(s.frames-1),
                    "home"=>0,"end"=>s.frames-1,"m"=>s.next(v.slot+1).unwrap_or(v.slot),_=>return
                };cx.notify();
            }))
            .child(body.child(row().flex_wrap().child(text("Green · available",MINT)).child(text("Blue · seen next tick",BLUE)).child(text("Amber · absent twice",AMBER)))
            .child(text("Click or ← → inspect   ·   M next incomplete set   ·   Page Up / Down   ·   Home / End",MUTED)))
    }
}

pub(super) fn open(path: &Path) -> Result<()> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(131073)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 131072, "Probe exceeds 128 KiB");
    let report: Report = serde_json::from_slice(&bytes)?;
    report.validate()?;
    let slot = report.sample.next(0).unwrap_or(0);
    Application::new().run(move |cx| {
        let bounds = Bounds::centered(None, size(px(820.), px(574.)), cx);
        cx.on_window_closed(|cx| cx.quit()).detach();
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

    #[test]
    fn followup_does_not_clear_a_miss_or_move_it_to_another_picture() {
        let lane = || Lane {
            unavailable: vec![],
            seen_one_tick_later: vec![],
        };
        let id = |i| format!("d3586f72-e702-40da-9a38-20462854410{i}");
        let mut r = Report {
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
                angles: [lane(), lane()],
                overruns: vec![],
                peak_finish_us: 8000,
                clean: false,
            },
        };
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
