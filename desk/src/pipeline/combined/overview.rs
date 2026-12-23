//! Keep the cut and faults outside the current 50-output strip visible.
use super::*;

#[derive(Debug, PartialEq)]
struct Segment {
    label: String,
    affected: usize,
    target: usize,
}

impl Report {
    fn segment(&self, at: usize) -> Segment {
        let first = self.replay_start.unwrap();
        let page = self.replay_page(at);
        let cut = self
            .grade
            .replay_cut
            .map(|(_, _, i, _)| i)
            .filter(|i| page.contains(i));
        let mut affected = 0;
        let mut fault = None;
        for i in page.clone() {
            if self.replay_faults(i) != (None, false, None) {
                affected += 1;
                fault.get_or_insert(i);
            }
        }
        let angle = cut.map_or_else(
            || self.grade.angle(page.start).to_string(),
            |i| {
                format!(
                    "{}→{} at {:.2} s",
                    self.grade.angle(i - 1),
                    self.grade.angle(i),
                    (i - first) as f64 / 50.
                )
            },
        );
        let label = format!("{}–{}   {angle}", page.start - first + 1, page.end - first);
        Segment {
            label,
            affected,
            target: fault.or(cut).unwrap_or(page.start),
        }
    }
}

impl View {
    pub(super) fn replay_overview(&self, i: usize, cx: &Context<Self>) -> impl IntoElement {
        let r = &self.report;
        let first = r.replay_start.unwrap();
        let page = r.replay_page(i);
        row().children(
            (first..first + r.grade.replay_ticks())
                .step_by(50)
                .map(|at| {
                    let Segment {
                        label,
                        affected,
                        target,
                    } = r.segment(at);
                    let active = page.contains(&at);
                    let color = if affected > 0 {
                        AMBER
                    } else if active {
                        BLUE
                    } else {
                        MUTED
                    };
                    let title = if affected > 0 {
                        format!("{label}  ·  {affected} affected")
                    } else {
                        label
                    };
                    div()
                        .id(("replay-segment", at))
                        .flex_1()
                        .cursor_pointer()
                        .border_b_2()
                        .border_color(rgb(if active { BLUE } else { PANEL }))
                        .bg(rgb(PANEL))
                        .px_2()
                        .py_1()
                        .hover(|el| el.bg(rgb(0x25435b)))
                        .child(text(title, color))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.stop_scan();
                            v.slot = target + v.report.delay(v.anchor);
                            cx.notify();
                        }))
                }),
        )
    }
}

#[test]
fn cut_on_page_boundary_and_continuing_gap_remain_visible() {
    let mut r = super::super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_len = Some(26);
    r.grade.replay_repeats = Some(4);
    r.grade.replay_cut = Some((50, 1, 100, 5));
    assert_eq!(
        r.segment(99),
        Segment {
            label: "1–50   B".into(),
            affected: 0,
            target: 50
        }
    );
    assert_eq!(
        r.segment(100),
        Segment {
            label: "51–100   B→F at 1.00 s".into(),
            affected: 0,
            target: 100
        }
    );
    r.grade.programme.black_staged = (147..154).collect();
    r.desk.missing_masks = vec![(33, 32)];
    assert_eq!(r.segment(100).target, 147);
    assert_eq!(r.segment(100).affected, 3);
    assert_eq!(
        r.segment(153),
        Segment {
            label: "101–104   F".into(),
            affected: 4,
            target: 150
        }
    );
}
