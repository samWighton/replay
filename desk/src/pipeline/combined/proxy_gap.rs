//! Count missing original Grains separately from their presentations.
use super::*;

#[derive(Debug, PartialEq)]
pub(super) struct Gap {
    originals: usize,
    outputs: usize,
    pub(super) resume: Option<usize>,
    cut: bool,
}

impl Report {
    pub(super) fn proxy_gap(&self, i: usize) -> Option<Gap> {
        let first = self.replay_start?;
        let end = first + self.grade.replay_ticks();
        if !(first..end).contains(&i) {
            return None;
        }
        let camera = self.grade.camera(i);
        let missing = |at| self.grade.camera(at) == camera && self.replay_faults(at).1;
        if !missing(i) {
            return None;
        }
        let mut start = i;
        while start > first && missing(start - 1) {
            start -= 1;
        }
        let mut next = i + 1;
        while next < end && missing(next) {
            next += 1;
        }
        let cut = next < end && self.grade.camera(next) != camera;
        Some(Gap {
            originals: self.replayed(next - 1)? - self.replayed(start)? + 1,
            outputs: next - start,
            resume: (next < end && !cut).then_some(next),
            cut,
        })
    }
}

impl View {
    pub(super) fn gap_panel(&self, gap: Gap, cx: &Context<Self>) -> gpui::Div {
        let detail = format!(
            "Missing camera samples: {}  ·  Affected outputs: {}",
            gap.originals, gap.outputs
        );
        let panel = div()
            .w_full()
            .h(px(240.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .bg(rgb(0x253547))
            .child(text(detail, AMBER));
        if let Some(next) = gap.resume {
            panel.child(
                text("C   First camera sample after gap ›", BLUE)
                    .id("proxy-resume")
                    .cursor_pointer()
                    .on_click(cx.listener(move |v, _, _, cx| {
                        cx.stop_propagation();
                        v.stop_scan();
                        v.slot = next + v.report.delay(v.anchor);
                        cx.notify();
                    })),
            )
        } else {
            panel.child(text(
                if gap.cut {
                    "Missing up to the cut"
                } else {
                    "Missing through replay end"
                },
                MUTED,
            ))
        }
    }
}

#[test]
fn gap_counts_only_presentations_on_the_selected_angle() {
    let mut r = super::super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_len = Some(26);
    r.grade.replay_repeats = Some(4);
    r.grade.replay_cut = Some((50, 1, 99, 5));
    r.desk.missing_masks = (20..29).map(|s| (s, 34)).collect();
    assert_eq!(
        r.proxy_gap(98),
        Some(Gap {
            originals: 1,
            outputs: 1,
            resume: None,
            cut: true
        })
    );
    for at in 99..134 {
        assert_eq!(
            r.proxy_gap(at),
            Some(Gap {
                originals: 9,
                outputs: 35,
                resume: Some(134),
                cut: false
            })
        );
        assert_eq!(r.return_step(at, "c"), Some(134));
    }
    assert_eq!(r.proxy_gap(134), None);
    r.desk.missing_masks.push((33, 32));
    assert_eq!(
        r.proxy_gap(153),
        Some(Gap {
            originals: 1,
            outputs: 4,
            resume: None,
            cut: false
        })
    );
}
