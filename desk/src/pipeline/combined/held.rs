//! Trace an insert back to the selected camera's original capture.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Trace {
    output: usize,
    lane: usize,
    capture: usize,
    missing: bool,
}

impl Report {
    fn trace(&self, slot: usize, lane: usize) -> Option<Trace> {
        if lane < 4 {
            return None;
        }
        let output = slot.checked_sub(self.delay(lane))?;
        let picture = self.replayed(output)?;
        let camera = self.grade.camera(output);
        let gap = self
            .mark()
            .find(|&i| mask(&self.missing_masks, i) & (1 << camera) != 0);
        Some(Trace {
            output,
            lane,
            capture: gap.unwrap_or(picture),
            missing: gap.is_some(),
        })
    }
}

impl Trace {
    fn target(self, r: &Report, back: bool) -> (usize, usize) {
        if back {
            (self.output + r.delay(self.lane), self.lane)
        } else {
            (self.capture + r.delay(3), 3)
        }
    }
}

impl View {
    fn capture_trace(&self) -> Option<(Trace, bool)> {
        self.report
            .trace(self.slot, self.anchor)
            .map(|t| (t, false))
            .or_else(|| {
                self.trace
                    .filter(|t| t.target(&self.report, false) == (self.slot, self.anchor))
                    .map(|t| (t, true))
            })
    }
    pub(super) fn traced_capture(&self) -> Option<(String, bool)> {
        let (trace, true) = self.capture_trace()? else {
            return None;
        };
        let camera = self.report.grade.angle(trace.output);
        let picture = self.report.replayed(trace.output)?;
        let line = if trace.missing {
            format!(
                "{camera} replay {picture} unavailable · First missing HQ: {} · Entire mark rejected for {camera}",
                trace.capture
            )
        } else {
            format!(
                "{camera} replay {picture} · Original HQ captured and held · Programme tick {}",
                self.report.grade.programme.first + trace.output as u64
            )
        };
        Some((line, trace.missing))
    }
    pub(super) fn trace_hq(&mut self, cx: &mut Context<Self>) {
        if let Some((trace, back)) = self.capture_trace() {
            (self.slot, self.anchor) = trace.target(&self.report, back);
            self.trace = (!back).then_some(trace);
            cx.notify();
        }
    }
    pub(super) fn trace_button(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let (trace, back) = self.capture_trace()?;
        let camera = self.report.grade.angle(trace.output);
        let label = if back {
            format!("H  {camera} replay {}", self.report.replayed(trace.output)?)
        } else if trace.missing {
            format!("H  {camera} gap at {}", trace.capture)
        } else {
            format!("H  {camera} capture {}", trace.capture)
        };
        Some(
            text(
                format!("{label} ›"),
                if !back && trace.missing { AMBER } else { BLUE },
            )
            .id("held-input")
            .cursor_pointer()
            .bg(rgb(PANEL))
            .px_2()
            .hover(|el| el.bg(rgb(0x25435b)))
            .on_click(cx.listener(move |v, _, _, cx| {
                if v.capture_trace() == Some((trace, back)) {
                    v.trace_hq(cx);
                }
            }))
            .into_any_element(),
        )
    }
}

#[test]
fn trace_checks_only_the_replayed_camera_and_survives_clock_changes() {
    let mut r = super::tests::fixture();
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    r.replay_start = Some(447);
    r.missing_masks = vec![(2, 1), (13, 64), (14, 64)];
    let e = r.trace(450, 4).unwrap();
    assert!(!e.missing);
    assert_eq!(e.target(&r, false), (3, 3));
    let g = r.trace(464, 6).unwrap();
    assert!(g.missing);
    assert_eq!(g.target(&r, false), (13, 3));
    assert!(r.trace(464, 3).is_none());
    assert!(r.trace(472, 5).is_none());
    r.release = true;
    assert_eq!(g.target(&r, true), (464 + r.programme_delay(), 6));
    assert_eq!(g.target(&r, false), (13 + r.delay(3), 3));
    r.replay_source = Some(127);
    r.missing_masks.push((138, 64));
    let later = r.trace(464 + r.delay(6), 6).unwrap();
    assert_eq!(later.capture, 138);
    assert!(later.missing);
    assert_eq!(r.trace(450 + r.delay(4), 4).unwrap().capture, 130);
}
