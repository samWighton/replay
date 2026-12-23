//! Trace an insert back to the selected camera's original capture.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Trace {
    output: usize,
    lane: usize,
    input_lane: usize,
    capture: usize,
    missing: bool,
}

#[derive(Deserialize)]
pub(super) struct Retrospective {
    command: Option<Command>,
    #[serde(default)]
    pub rolling_loans: bool,
    pub after: usize,
    capture: usize,
    finish_us: [u64; 8],
}

#[derive(Deserialize)]
struct Command {
    observed_hold: Option<(u64, u8)>,
    last_grain: u64,
    fallback_after: usize,
    request_us: u64,
    finish_us: u64,
    after: usize,
    outcome: String,
}

impl Command {
    fn valid(&self, r: &Report, m: &Retrospective) -> bool {
        m.rolling_loans
            && self.after == m.after
            && (3..=16 + r.retained_extra_ticks).contains(&self.fallback_after)
            && r.first_grain
                .and_then(|base| base.checked_add((r.mark().end - 1) as u64))
                == Some(self.last_grain)
            && self.request_us <= self.finish_us
            && self.observed_hold.is_none_or(|(us, mask)| {
                Some(mask) == r.held_camera_mask
                    && us >= PERIOD
                    && m.finish_us.iter().all(|&t| t <= us)
            })
            && match self.outcome.as_str() {
                "scheduled" => {
                    self.after < self.fallback_after
                        && self.after as u64 == 2 + self.finish_us / PERIOD
                }
                "timeout" | "late" | "unavailable" | "invalid" => self.after == self.fallback_after,
                _ => false,
            }
    }
}

impl Retrospective {
    pub(super) fn automatic_hold(&self) -> bool {
        self.command_fault(self.capture).is_some()
    }
    pub(super) fn command_fault(&self, i: usize) -> Option<&'static str> {
        let c = self.command.as_ref()?;
        if i != self.capture || c.outcome == "scheduled" {
            return None;
        }
        Some(match c.outcome.as_str() {
            "late" => "Late mark · Automatic hold",
            "timeout" => "Mark timeout · Automatic hold",
            "invalid" => "Invalid mark · Automatic hold",
            _ => "Mark unavailable · Automatic hold",
        })
    }
    fn label(&self) -> String {
        let action = match &self.command {
            None => "Mark",
            Some(c) if c.outcome == "scheduled" => "Triggered",
            Some(_) => "Automatic hold",
        };
        format!("{action} +{} ms", self.after * 20)
    }
}

impl Report {
    pub(super) fn valid_mark_time(&self) -> bool {
        let Some(mark) = &self.retrospective_mark else {
            return self.schema != "replay-window-13";
        };
        let Some(&ingest) = self
            .ingest_finish_us
            .as_ref()
            .and_then(|rows| rows.get(mark.capture))
        else {
            return false;
        };
        self.schema == "replay-window-13"
            && (!mark.rolling_loans || self.grade.loan && self.grade.early_loans.is_some())
            && (1..=16 + self.retained_extra_ticks).contains(&mark.after)
            && mark.capture == self.mark().end - 1 + mark.after
            && mark.command.as_ref().is_none_or(|c| c.valid(self, mark))
            && mark
                .finish_us
                .iter()
                .all(|&us| us >= self.capture_phase_us.unwrap_or_default() && us <= ingest)
            && mark
                .finish_us
                .chunks(8 / self.shards)
                .all(|group| group.is_sorted())
    }
    // Keep each pointer target at least as wide as the original
    // one-second strip. The last page may contain a partial second.
    pub(super) fn replay_page(&self, selected: usize) -> std::ops::Range<usize> {
        let start = self.replay_start.unwrap();
        let first = start + (selected - start) / 50 * 50;
        first..(first + 50).min(start + self.grade.replay_ticks())
    }
    pub(super) fn speed_label(&self) -> &'static str {
        match self.grade.replay_repeats {
            Some(2) => "½× ",
            Some(4) => "¼× ",
            _ => "",
        }
    }
    pub(super) fn speed_at(&self, i: usize) -> &'static str {
        if self.grade.slow_section.is_some_and(|(a, b)| {
            self.replayed(i)
                .is_some_and(|source| !(a..b).contains(&(source - self.mark().start)))
        }) {
            "1× "
        } else {
            self.speed_label()
        }
    }
    pub(super) fn replay_position(&self, i: usize) -> String {
        let source = self.replayed(i).unwrap();
        let span = self.insert().unwrap().presentations(source as u64).unwrap();
        let repeats = span.end - span.start;
        if repeats > 1 {
            let phase = i as u64 - span.start + 1;
            format!("{source} ({phase}/{repeats})")
        } else {
            source.to_string()
        }
    }
    pub(super) fn valid_length(&self) -> bool {
        if (self.schema == "replay-window-13") != self.retrospective_mark.is_some() {
            return false;
        }
        if let Some((a, b)) = self.grade.slow_section {
            return matches!(
                self.schema.as_str(),
                "replay-window-12" | "replay-window-13"
            ) && matches!(self.grade.replay_repeats, Some(2 | 4))
                && self
                    .grade
                    .replay_len
                    .is_some_and(|n| (2..=50).contains(&n) && a < b && b <= n && (a, b) != (0, n));
        }
        if self.schema == "replay-window-12" {
            return false;
        }
        if matches!(
            self.schema.as_str(),
            "replay-window-11" | "replay-window-13"
        ) {
            return matches!(self.grade.replay_len, Some(2..=50))
                && matches!(self.grade.replay_repeats, None | Some(2 | 4));
        }
        if matches!(self.schema.as_str(), "replay-window-9" | "replay-window-10")
            || self.grade.replay_repeats.is_some()
        {
            return matches!(self.grade.replay_repeats, Some(2 | 4))
                && matches!(self.grade.replay_len, Some(2..=50))
                && self.schema
                    == if self.grade.replay_ticks() <= 50 {
                        "replay-window-9"
                    } else {
                        "replay-window-10"
                    };
        }
        match self.grade.replay_len {
            Some(n) if n != 25 => self.schema == "replay-window-8" && (2..=50).contains(&n),
            _ => {
                self.schema != "replay-window-8"
                    && (self.replay_start.is_some() || self.grade.replay_len.is_none())
            }
        }
    }
    pub(super) fn awaiting_hold(&self, i: usize) -> bool {
        if let Some(mark) = &self.retrospective_mark {
            // Loan reservations remain conservative until the preflighted
            // fallback turn, even if the mark was triggered sooner.
            let known = mark
                .command
                .as_ref()
                .map_or(mark.capture, |c| self.mark().end - 1 + c.fallback_after);
            return i + READ + self.retained_extra_ticks < known;
        }
        self.mark().contains(&i) && i + READ + self.retained_extra_ticks + 1 < self.mark().end
    }
    pub(super) fn valid_omission(&self) -> bool {
        self.omit_hq.is_none_or(|(id, source)| {
            self.grade.replay_cut.is_some()
                && id < 8
                && (self.mark().contains(&source)
                    || self.verified_resident_slots.is_some()
                        && (self.frames.saturating_sub(16 + self.retained_extra_ticks)
                            ..self.frames)
                            .contains(&source))
                && mask(&self.missing_masks, source) & (1 << id) != 0
        })
    }

    fn gap_detail(&self, camera: usize, source: usize) -> String {
        let kind = if self.omit_hq == Some((camera, source)) {
            "HQ omitted"
        } else {
            "First HQ gap"
        };
        let proxy = if mask(&self.desk.missing_masks, source) & (1 << camera) == 0 {
            "proxy sampled"
        } else {
            "proxy missed"
        };
        format!("{kind} at {source} · {proxy}")
    }

    pub(super) fn valid_replay_cut(&self) -> bool {
        let Some(version) = self.window_version() else {
            return false;
        };
        if version < 12 && (version == 11) != self.grade.second_cut.is_some() {
            return false;
        }
        let Some((start, a, change, b)) = self.grade.replay_cut else {
            return version < 7;
        };
        version >= 7
            && self.replay_start == Some(start)
            && self.replay_source.is_some()
            && self.grade.camera_cycle == Some([0, 2, 4, 6, 1, 3, 5, 7])
            && self.cut_slip_us == 0
            && self.grade.programme.cut_slip_us == 0
            && a < 8
            && b < 8
            && a != b
            && start < MAX_FRAMES
            && change > start
            && change < start + self.grade.replay_ticks()
            && self.grade.second_cut.is_none_or(|(next, c)| {
                next > change && next < start + self.grade.replay_ticks() && c < 8 && c != b
            })
    }
    fn replay_cell(&self, output: usize) -> Option<ReplayCell> {
        let source = self.replayed(output)?;
        let programme = &self.grade.programme;
        let returned = programme.monitor.as_ref()?.turn_us.get(output)?.2;
        Some(ReplayCell {
            position: self.replay_position(output),
            proxy_missing: mask(&self.desk.missing_masks, source)
                & (1 << self.grade.camera(output))
                != 0,
            camera: self.grade.angle(output),
            cut: self.replay_start != Some(output)
                && self.grade.camera(output - 1) != self.grade.camera(output),
            fault: programme.fault_at(output),
            returned,
        })
    }
    pub(super) fn mark_gap(&self, output: usize) -> Option<usize> {
        let camera = self.grade.camera(output);
        self.mark()
            .find(|&i| mask(&self.missing_masks, i) & (1 << camera) != 0)
    }
    fn trace(&self, slot: usize, lane: usize) -> Option<Trace> {
        if lane < 4 {
            return None;
        }
        let output = slot.checked_sub(self.delay(lane))?;
        let picture = self.replayed(output)?;
        let gap = self.mark_gap(output);
        Some(Trace {
            output,
            lane,
            input_lane: 3,
            capture: gap.unwrap_or(picture),
            missing: gap.is_some(),
        })
    }

    pub(super) fn proxy_trace(&self, output: usize) -> Option<Trace> {
        let capture = self.replayed(output)?;
        Some(Trace {
            output,
            lane: 5,
            input_lane: 1,
            capture,
            missing: mask(&self.desk.missing_masks, capture) & (1 << self.grade.camera(output))
                != 0,
        })
    }
}

struct ReplayCell {
    position: String,
    proxy_missing: bool,
    camera: char,
    cut: bool,
    fault: Option<&'static str>,
    returned: Option<u64>,
}
impl ReplayCell {
    fn tip(&self) -> String {
        let delivery = match self.returned {
            None => "No return".into(),
            Some(us) => format!(
                "{}return +{:.3} ms",
                if us >= PERIOD { "Late " } else { "" },
                us as f64 / 1000.
            ),
        };
        format!(
            "{} picture {}{} · Programme: {} · {delivery}",
            self.camera,
            self.position,
            if self.proxy_missing {
                " · Proxy missing"
            } else {
                ""
            },
            self.fault.unwrap_or("On time")
        )
    }
}

impl Trace {
    fn target(self, r: &Report, back: bool) -> (usize, usize) {
        if back {
            (self.output + r.delay(self.lane), self.lane)
        } else {
            (self.capture + r.delay(self.input_lane), self.input_lane)
        }
    }
}

impl View {
    pub(super) fn retention_row(
        &self,
        label: String,
        color: u32,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let r = &self.report;
        let selected = self.slot - r.delay(self.anchor);
        let active = self.anchor >= 4 && r.replayed(selected).is_some();
        let mut bar = row().flex_wrap();
        let mut caption = label.clone();
        if active {
            let age = selected + r.programme_delay() - r.replayed(selected).unwrap();
            caption = format!(
                "I  After replay ›   ·   {}{:.2} s old",
                r.speed_at(selected),
                age as f64 / 50.
            );
        }
        if self.showing_return {
            bar = bar.child(text("Proxy / Programme / Return", MUTED));
        } else {
            bar = bar.child(text(caption, color).id("retention").when(
                r.replay_start.is_some(),
                |el| {
                    el.cursor_pointer()
                        .bg(rgb(PANEL))
                        .px_2()
                        .hover(|el| el.bg(rgb(0x25435b)))
                        .when(active, |el| {
                            el.tooltip(move |_, cx| {
                                cx.new(|_| super::super::TimelineTip(label.clone())).into()
                            })
                        })
                        .on_click(cx.listener(|v, _, _, cx| v.jump_insert(cx)))
                },
            ));
        }
        if active && let Some(start) = r.replay_start {
            let mut strip = div().flex().flex_1().h(px(18.));
            let len = r.grade.replay_ticks();
            let page = r.replay_page(selected);
            for output in page.clone() {
                let Some(cell) = r.replay_cell(output) else {
                    continue;
                };
                let tip = cell.tip();
                let upper = if cell.fault.is_some() {
                    AMBER
                } else {
                    0x227970
                };
                let lower = if cell.returned.is_some_and(|v| v < PERIOD) {
                    0x37648c
                } else {
                    AMBER
                };
                strip = strip.child(
                    div()
                        .id(("replay-picture", output))
                        .flex_1()
                        .h_full()
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .border_l_1()
                        .border_color(rgb(if cell.cut { 0xf2f6fa } else { PANEL }))
                        .when(self.showing_return, |el| {
                            el.child(div().h(px(4.)).bg(rgb(if cell.proxy_missing {
                                AMBER
                            } else {
                                0x758ca2
                            })))
                        })
                        .child(div().flex_1().bg(rgb(upper)))
                        .child(div().h(px(5.)).bg(rgb(lower)))
                        .when(output == selected, |el| {
                            el.border_2().border_color(rgb(0xffffff))
                        })
                        .when(output != selected, |el| {
                            el.hover(|el| el.border_1().border_color(rgb(BLUE)))
                                .tooltip(move |_, cx| {
                                    cx.new(|_| super::super::TimelineTip(tip.clone())).into()
                                })
                        })
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if v.anchor >= 4 {
                                v.stop_scan();
                                v.slot = output + v.report.delay(v.anchor);
                                cx.notify();
                            }
                        })),
                );
            }
            let angle = r.grade.angle(page.start);
            let end = r.grade.angle(page.end - 1);
            if len > 50 {
                bar = bar.child(text(
                    format!("{}–{}", page.start - start + 1, page.end - start),
                    MUTED,
                ));
            }
            bar = bar
                .child(text(format!("{angle}"), MUTED))
                .child(strip)
                .child(
                    text(format!("{end}   {}/{len}", selected - start + 1), BLUE)
                        .w(px(if len >= 100 { 90. } else { 65. })),
                );
        }
        if self.showing_return {
            return bar;
        }
        if active {
            bar = bar.children(self.return_button(cx));
        }
        bar.children(self.trace_button(cx))
    }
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
        // A JPEG miss already has its own sampling diagnosis and Tab
        // navigation. Keep those visible during a camera proof trace.
        if trace.input_lane == 1 {
            return None;
        }
        let camera = self.report.grade.angle(trace.output);
        let picture = self.report.replay_position(trace.output);
        let line = if trace.missing {
            let gap = self
                .report
                .gap_detail(self.report.grade.camera(trace.output), trace.capture);
            format!("{camera} replay {picture} unavailable · {gap} · Entire {camera} mark rejected")
        } else if let Some((tick, us)) = self
            .report
            .audit_receipt(trace.capture, self.report.grade.camera(trace.output))
        {
            let when = self
                .report
                .retrospective_mark
                .as_ref()
                .map_or(String::new(), |mark| format!(" · {}", mark.label()));
            format!(
                "{camera} replay {picture}{when} · Full HQ rechecked at capture {tick} in {us} µs"
            )
        } else if let Some(mark) = &self.report.retrospective_mark {
            let us = mark.finish_us[self.report.grade.camera(trace.output)];
            format!(
                "{camera} replay {picture} · Held at capture {} +{:.3} ms · {}",
                mark.capture,
                us as f64 / 1000.,
                mark.label()
            )
        } else {
            format!(
                "{camera} replay {picture} · Original HQ captured and held · Programme tick {}",
                self.report.grade.programme.first + trace.output as u64
            )
        };
        Some((line, trace.missing))
    }
    pub(super) fn input_origin(&self) -> Option<String> {
        let (t, true) = self.capture_trace()? else {
            return None;
        };
        let camera = self.report.grade.angle(t.output);
        let source = self.report.replay_position(t.output);
        let kind = if t.input_lane == 1 { "JPEG" } else { "HQ" };
        Some(format!("{kind} {camera} {} · Replay {source}", t.capture))
    }
    pub(super) fn trace_hq(&mut self, cx: &mut Context<Self>) {
        if let Some((trace, back)) = self.capture_trace() {
            self.stop_scan();
            self.showing_return = false;
            (self.slot, self.anchor) = trace.target(&self.report, back);
            self.trace = (!back).then_some(trace);
            cx.notify();
        }
    }
    pub(super) fn trace_button(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let (trace, back) = self.capture_trace()?;
        let camera = self.report.grade.angle(trace.output);
        let label = if back {
            format!(
                "H  Replay {camera} {}",
                self.report.replay_position(trace.output)
            )
        } else if trace.missing {
            format!("H  Gap {camera} at {}", trace.capture)
        } else {
            format!("H  Capture {camera} {}", trace.capture)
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
fn slow_motion_retains_original_mark_and_distinguishes_repeat_cuts() {
    let mut r = super::tests::fixture();
    r.schema = "replay-window-9".into();
    r.replay_start = Some(574);
    r.replay_source = Some(127);
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    r.grade.replay_cut = Some((574, 1, 591, 5));
    for (repeat, n) in [(2, 25), (4, 12)] {
        r.grade.replay_repeats = Some(repeat);
        r.grade.replay_len = Some(n);
        assert!(r.valid_length() && r.valid_replay_cut());
        assert_eq!(r.mark(), 127..127 + n);
        assert_eq!(r.replayed(590), r.replayed(591));
        assert_eq!(r.grade.angle(590), 'B');
        assert_eq!(r.grade.angle(591), 'F');
        assert_eq!(
            r.replay_position(591),
            format!("{} (2/{repeat})", 127 + 16 / repeat)
        );
        assert_eq!(r.replayed(573 + n * repeat), Some(126 + n));
        assert_eq!(r.replayed(574 + n * repeat), None);
        r.grade.replay_len = Some(n + 1);
        assert!(!r.valid_length());
        r.schema = "replay-window-10".into();
        assert!(r.valid_length());
        r.grade.replay_len = Some(50);
        assert!(r.valid_length() && r.valid_replay_cut());
        assert_eq!(r.replayed(573 + 50 * repeat), Some(176));
        r.grade.replay_len = Some(51);
        assert!(!r.valid_length());
        r.schema = "replay-window-9".into();
    }
    r.grade.replay_len = Some(10);
    for invalid in [None, Some(0), Some(1), Some(3), Some(usize::MAX)] {
        r.grade.replay_repeats = invalid;
        assert!(!r.valid_length());
    }
    r.schema = "replay-window-8".into();
    r.grade.replay_repeats = Some(2);
    assert!(!r.valid_length());
}

#[test]
fn mark_length_moves_the_return_and_the_first_safe_loan_together() {
    let mut r = super::tests::fixture();
    r.schema = "replay-window-8".into();
    r.replay_start = Some(574);
    r.replay_source = Some(127);
    r.retained_extra_ticks = 23;
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    r.grade.replay_cut = Some((574, 1, 623, 5));
    for n in [0, 1, 25, 51, usize::MAX] {
        r.grade.replay_len = Some(n);
        assert!(!r.valid_length());
    }
    for n in [2, 36, 37, 50] {
        r.grade.replay_len = Some(n);
        assert!(r.valid_length());
        assert_eq!(
            r.mark().filter(|&i| r.awaiting_hold(i)).count(),
            n.saturating_sub(36)
        );
        assert_eq!(r.replayed(573 + n), Some(126 + n));
        assert_eq!(r.replayed(574 + n), None);
        assert_eq!(r.valid_replay_cut(), n == 50);
    }
    assert_eq!(r.grade.angle(623), 'F');
    assert_eq!(r.grade.angle(624), 'C');
}

#[test]
fn omitted_hq_requires_an_observed_gap_and_has_independent_proxy_evidence() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    r.omit_hq = Some((1, 32));
    assert!(!r.valid_omission());
    r.missing_masks = vec![(32, 2), (33, 2)];
    assert!(r.valid_omission());
    assert_eq!(r.gap_detail(1, 32), "HQ omitted at 32 · proxy sampled");
    r.desk.missing_masks = vec![(32, 2)];
    assert_eq!(r.gap_detail(1, 32), "HQ omitted at 32 · proxy missed");
    for invalid in [(0, 32), (8, 32), (1, 33)] {
        r.omit_hq = Some(invalid);
        assert!(!r.valid_omission());
    }
    r.missing_masks = vec![(183, 128), (184, 128), (199, 128)];
    r.omit_hq = Some((7, 199));
    assert!(!r.valid_omission());
    r.verified_resident_slots = Some([16; 8]);
    assert!(r.valid_omission());
    r.omit_hq = Some((7, 184));
    assert!(r.valid_omission());
    r.omit_hq = Some((7, 183));
    assert!(!r.valid_omission());
}

#[test]
fn rolling_loans_cover_every_delivered_picture_before_the_hold() {
    let mut r = super::tests::fixture();
    r.grade.loan = true;
    r.replay_start = Some(65);
    r.replay_source = Some(10);
    r.grade.replay_len = Some(25);
    r.retained_extra_ticks = 23;
    r.held_camera_mask = Some(255);
    r.grade.immutable = Some(0);
    r.grade.early_loans = Some(38);
    r.grade.reclaimed = Some(36);
    r.grade.finish_us.samples = vec![Some(100); 120];
    r.retrospective_mark = Some(Retrospective {
        command: None,
        rolling_loans: true,
        after: 39,
        capture: 73,
        finish_us: [6000; 8],
    });
    assert!(r.valid_early_loans(120));
    r.grade.finish_us.samples[7] = None;
    assert!(!r.valid_early_loans(120));
    r.grade.early_loans = Some(37);
    assert!(r.valid_early_loans(120));
    r.retrospective_mark.as_mut().unwrap().rolling_loans = false;
    assert!(!r.valid_early_loans(120));
    r.grade.early_loans = Some(0);
    r.grade.reclaimed = Some(0);
    assert!(r.valid_early_loans(120));
}

#[test]
fn retrospective_receipt_checks_capture_order_and_the_last_possible_hold() {
    let mut r = super::tests::fixture();
    r.schema = "replay-window-13".into();
    r.replay_start = Some(547);
    r.replay_source = Some(100);
    r.grade.replay_len = Some(25);
    r.retained_extra_ticks = 23;
    r.shards = 4;
    r.ingest_finish_us = Some(vec![9000; 800]);
    r.capture_phase_us = Some(4000);
    assert!(!r.valid_length());
    r.retrospective_mark = Some(Retrospective {
        command: None,
        rolling_loans: false,
        after: 39,
        capture: 163,
        finish_us: [5000, 6000, 4500, 7200, 4200, 4800, 7000, 9000],
    });
    assert!(r.valid_length() && r.valid_mark_time());
    assert!(r.awaiting_hold(127));
    assert!(!r.awaiting_hold(128));
    for bad in [3999, 9001, 6999] {
        r.retrospective_mark.as_mut().unwrap().finish_us[7] = bad;
        assert!(!r.valid_mark_time());
    }
    let mark = r.retrospective_mark.as_mut().unwrap();
    mark.finish_us[7] = 8000;
    mark.capture = 164;
    assert!(!r.valid_mark_time());
    r.retrospective_mark.as_mut().unwrap().after = 40;
    assert!(!r.valid_mark_time());
    r.schema = "replay-window-11".into();
    assert!(!r.valid_length());
}

#[test]
fn earlier_trigger_does_not_change_the_rolling_loan_reserve() {
    let mut r = super::tests::fixture();
    r.first_grain = Some(1000);
    r.replay_start = Some(547);
    r.replay_source = Some(100);
    r.retained_extra_ticks = 23;
    let mut m = Retrospective {
        command: Some(Command {
            observed_hold: None,
            last_grain: 1124,
            fallback_after: 39,
            request_us: 70,
            finish_us: 99999,
            after: 6,
            outcome: "scheduled".into(),
        }),
        rolling_loans: true,
        after: 6,
        capture: 130,
        finish_us: [7000; 8],
    };
    assert!(m.command.as_ref().unwrap().valid(&r, &m));
    assert!(m.command_fault(130).is_none());
    r.held_camera_mask = Some(127);
    for (us, mask, valid) in [(20001, 127, true), (19999, 127, false), (20000, 255, false)] {
        m.command.as_mut().unwrap().observed_hold = Some((us, mask));
        assert_eq!(m.command.as_ref().unwrap().valid(&r, &m), valid);
    }
    m.command.as_mut().unwrap().observed_hold = None;
    m.command.as_mut().unwrap().finish_us += 1;
    assert!(!m.command.as_ref().unwrap().valid(&r, &m));
    m.command.as_mut().unwrap().finish_us -= 1;
    m.command.as_mut().unwrap().last_grain += 1;
    assert!(!m.command.as_ref().unwrap().valid(&r, &m));
    m.command.as_mut().unwrap().last_grain -= 1;
    r.retrospective_mark = Some(m);
    assert!(r.awaiting_hold(127));
    assert!(!r.awaiting_hold(128));
    let m = r.retrospective_mark.as_mut().unwrap();
    m.command.as_mut().unwrap().outcome = "timeout".into();
    m.after = 39;
    m.capture = 163;
    m.command.as_mut().unwrap().after = 39;
    assert!(m.command_fault(163).is_some());
    assert!(m.command_fault(130).is_none());
}

#[test]
fn versions_require_canonical_known_numbers() {
    let mut r = super::tests::fixture();
    for version in 1..=13 {
        r.schema = format!("replay-window-{version}");
        assert_eq!(r.window_version(), Some(version));
    }
    for suffix in ["", "0", "01", "+1", "12 ", "-1", "14", "256", "1.0"] {
        r.schema = format!("replay-window-{suffix}");
        assert_eq!(r.window_version(), None);
        assert!(!r.valid_retention());
    }
}

#[test]
fn two_cuts_are_versioned_and_bounded_by_the_same_mark() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(0);
    r.grade.replay_len = Some(25);
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    r.schema = "replay-window-11".into();
    assert!(!r.valid_replay_cut());
    for invalid in [(56, 1), (57, 1), (74, 5), (75, 1), (60, 8), (usize::MAX, 1)] {
        r.grade.second_cut = Some(invalid);
        assert!(!r.valid_replay_cut());
    }
    for i in 58..75 {
        r.grade.second_cut = Some((i, 1));
        assert!(r.valid_replay_cut() && r.valid_length());
        assert!(
            r.cuts()
                .eq((1..r.frames - READ).filter(|&at| r.angle_change(at)))
        );
    }
    r.schema = "replay-window-7".into();
    assert!(!r.valid_replay_cut());
}

#[test]
fn scripted_replay_replaces_the_running_cut_and_checks_the_return() {
    let mut r = super::tests::fixture();
    r.schema = "replay-window-7".into();
    r.replay_source = Some(0);
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    r.replay_start = Some(50);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    assert!(r.valid_replay_cut());
    assert_eq!(
        r.cuts()
            .filter(|i| (50..=75).contains(i))
            .collect::<Vec<_>>(),
        [50, 57, 75]
    );
    assert_eq!(r.grade.angle(56), 'B');
    assert_eq!(r.grade.angle(57), 'F');
    r.grade.programme.black_staged = vec![57, 63, 75];
    assert_eq!(
        r.grade
            .programme
            .continuity(|i| r.angle_change(i))
            .missed_cuts,
        [57, 75]
    );
    for invalid in [
        (49, 1, 57, 5),
        (50, 1, 50, 5),
        (50, 1, 75, 5),
        (50, 1, 57, 1),
        (50, 1, 57, 8),
    ] {
        r.grade.replay_cut = Some(invalid);
        assert!(!r.valid_replay_cut());
    }
}

#[test]
fn cut_navigation_matches_the_actual_angle_on_every_insert_boundary() {
    let mut r = super::tests::fixture();
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    for start in 38..63 {
        r.replay_start = Some(start);
        for (len, after) in [(2, 1), (25, 1), (25, 7), (25, 24), (36, 20), (50, 49)] {
            r.grade.replay_len = Some(len);
            for (a, b) in [(2, 4), (4, 6), (7, 1)] {
                r.grade.replay_cut = Some((start, a, start + after, b));
                let changes =
                    (1..r.frames - READ).filter(|&i| r.grade.camera(i - 1) != r.grade.camera(i));
                assert!(r.cuts().eq(changes));
            }
        }
    }
}

#[test]
fn replay_strip_keeps_output_and_confidence_independent() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.programme.black_staged = vec![51];
    let mut turns = vec![(100, 200, Some(300), 1200); 188];
    turns[52] = (100, 200, None, 0);
    r.grade.programme.monitor = Some(
        serde_json::from_value(serde_json::json!({
            "phase_us":100,"turn_us":turns,"received":187,"late":0,"black":[51],"clean":false
        }))
        .unwrap(),
    );
    assert!(r.replay_cell(49).is_none());
    let black = r.replay_cell(51).unwrap();
    assert_eq!(black.position, "9");
    assert_eq!(black.fault, Some("Black"));
    assert_eq!(black.returned, Some(300));
    let missed = r.replay_cell(52).unwrap();
    assert_eq!(missed.fault, None);
    assert_eq!(missed.returned, None);
    assert!(r.replay_cell(63).unwrap().cut);
    assert!(r.replay_cell(75).is_none());
}

#[test]
fn proof_trace_returns_to_the_insert_even_when_the_same_source_also_played_live() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(574);
    r.replay_source = Some(127);
    r.grade.replay_cut = Some((574, 1, 591, 5));
    r.desk.missing_masks = vec![(144, 32)];
    r.missing_masks = vec![(127, 32)];
    assert!(r.proxy_trace(573).is_none());
    let t = r.proxy_trace(591).unwrap();
    assert!(t.missing);
    assert_eq!(t.target(&r, false), (144, 1));
    assert_eq!(t.target(&r, true), (591, 5));
    assert_eq!(r.trace(591, 5).unwrap().target(&r, false), (127, 3));
    r.release = true;
    assert_eq!(t.target(&r, false), (144, 1));
    assert_eq!(t.target(&r, true), (591 + r.programme_delay(), 5));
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
