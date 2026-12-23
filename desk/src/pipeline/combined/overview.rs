//! Keep the cut and faults outside the current 50-output strip visible.
use super::*;

#[derive(Debug, PartialEq)]
struct Segment {
    label: String,
    affected: usize,
    target: usize,
}

impl Report {
    fn shot(&self, i: usize) -> Option<(String, usize, String)> {
        let (start, _, cut, _) = self.grade.replay_cut?;
        let end = start + self.grade.replay_ticks();
        if !(start..end).contains(&i) {
            return None;
        }
        let last = self.grade.second_cut.map_or(end, |(at, _)| at);
        let count = if last == end { 2 } else { 3 };
        let (number, first, after) = if i < cut {
            (1, start, cut)
        } else if i < last {
            (2, cut, last)
        } else {
            (3, last, end)
        };
        let length = after - first;
        let duration = if length < 50 {
            format!("{} ms", length * 20)
        } else {
            format!("{:.2} s", length as f64 / 50.)
        };
        let detail = format!(
            "Shot {number}/{count}  ·  {}  ·  {duration}  ·  Output {}/{length}",
            self.grade.angle(i),
            i - first + 1
        );
        let target = self.return_step(i, "j")?;
        let action = if target == i {
            "At cut"
        } else if target < i {
            "First cut"
        } else {
            "Next cut"
        };
        let label = format!(
            "{action}  ·  {}→{} at {:.2} s",
            self.grade.angle(target - 1),
            self.grade.angle(target),
            (target - start) as f64 / 50.
        );
        Some((detail, target, label))
    }

    fn segment(&self, at: usize) -> Segment {
        let first = self.replay_start.unwrap();
        let page = self.replay_page(at);
        let mut cuts = self
            .grade
            .replay_cut
            .map(|(_, _, i, _)| i)
            .into_iter()
            .chain(self.grade.second_cut.map(|(i, _)| i))
            .filter(|i| page.contains(i));
        let cut = cuts.next();
        let second = cuts.next();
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
                if let Some(j) = second {
                    return format!(
                        "{}→{}→{}",
                        self.grade.angle(i - 1),
                        self.grade.angle(i),
                        self.grade.angle(j)
                    );
                }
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

#[test]
fn cut_navigation_cycles_between_repeats_and_overview_shows_both() {
    let mut r = super::super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_len = Some(26);
    r.grade.replay_repeats = Some(4);
    r.grade.replay_cut = Some((50, 1, 99, 5));
    r.grade.second_cut = Some((101, 1));
    assert_eq!(r.segment(100).label, "51–100   F→B at 1.02 s");
    assert_eq!(r.segment(100).target, 101);
    assert_eq!(r.return_step(99, "j"), Some(101));
    assert_eq!(r.return_step(101, "j"), Some(99));
    r.grade.second_cut = Some((100, 1));
    assert_eq!(r.segment(100).target, 100);
    r.grade.replay_cut = Some((50, 1, 98, 5));
    r.grade.second_cut = Some((99, 1));
    assert_eq!(r.segment(50).label, "1–50   B→F→B");
    assert_eq!(r.return_step(98, "j"), Some(99));
    assert_eq!(r.replayed(98), r.replayed(99));
    assert_eq!(
        r.shot(98),
        Some((
            "Shot 2/3  ·  F  ·  20 ms  ·  Output 1/1".into(),
            99,
            "Next cut  ·  F→B at 0.98 s".into()
        ))
    );
    assert_eq!(r.shot(99).unwrap().2, "First cut  ·  B→F at 0.96 s");
    assert!(r.shot(49).is_none() && r.shot(154).is_none());
    r.grade.second_cut = None;
    assert_eq!(r.shot(98).unwrap().2, "At cut  ·  B→F at 0.96 s");
}

impl View {
    pub(super) fn section_row(&self, i: usize, cx: &Context<Self>) -> Option<gpui::Div> {
        let r = &self.report;
        let (a, b) = r.grade.slow_section?;
        let first = r.mark().start;
        let duration = (b - a) * r.grade.replay_repeats?;
        let active = (first + a..first + b).contains(&r.replayed(i)?);
        let label = format!(
            "{} · Originals {}–{}  ·  {:.2} s",
            r.speed_label().trim(),
            first + a,
            first + b - 1,
            duration as f64 / 50.
        );
        Some(
            row()
                .justify_between()
                .child(text(label, if active { MINT } else { MUTED }))
                .when_some(r.return_step(i, "s"), |bar, target| {
                    let time = (target - r.replay_start.unwrap()) as f64 / 50.;
                    bar.child(
                        text(
                            format!("S  {} at {time:.2} s ›", r.speed_at(target).trim()),
                            BLUE,
                        )
                        .id("speed-boundary")
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(0x25435b)))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.stop_scan();
                            v.slot = target + v.report.delay(v.anchor);
                            cx.notify();
                        })),
                    )
                }),
        )
    }

    pub(super) fn edit_row(&self, i: usize, cx: &Context<Self>) -> Option<gpui::Div> {
        let r = &self.report;
        let receipt = r.grade.recut.as_ref()?;
        let entry = r.replay_start?;
        Some(
            row()
                .justify_between()
                .child(text(receipt.difference_label(i), MUTED))
                .when_some(receipt.alternate_issue(r, i), |line, issue| {
                    line.child(text(issue, AMBER))
                })
                .when_some(r.return_step(i, "d"), |line, target| {
                    let at = (target - entry) as f64 / 50.;
                    line.child(
                        text(format!("D  Edit difference at {at:.2} s ›"), BLUE)
                            .id("next-edit-difference")
                            .cursor_pointer()
                            .hover(|el| el.bg(rgb(0x25435b)))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.stop_scan();
                                v.slot = target + v.report.delay(v.anchor);
                                cx.notify();
                            })),
                    )
                }),
        )
    }

    pub(super) fn shot_row(&self, i: usize, cx: &Context<Self>) -> Option<gpui::Div> {
        let (detail, target, label) = self.report.shot(i)?;
        Some(row().justify_between().child(detail).child(if i == target {
            text(label, MINT).into_any_element()
        } else {
            text(format!("J  {label} ›"), BLUE)
                .id("next-replay-cut")
                .cursor_pointer()
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.stop_scan();
                    v.slot = target + v.report.delay(v.anchor);
                    cx.notify();
                }))
                .into_any_element()
        }))
    }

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
