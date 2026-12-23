//! A proposed replay edit is separate from what actually played.
use super::*;

type Cut = (usize, usize, usize);

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Accepted,
    Late,
    Unheld,
}

#[test]
fn moving_only_the_cut_names_both_positions_and_the_actual_deadline() {
    let mut c = Receipt {
        previous: (1, 623, 5),
        requested: (1, 604, 5),
        first_change: Some(604),
        notice: 1,
        held: 255,
        start_us: 63,
        finish_us: 65,
        outcome: Outcome::Accepted,
    };
    assert_eq!(
        c.caption(|i| (127 + i - 574).to_string()),
        "B→F · Cut moved 176→157"
    );
    assert_eq!(c.decision_us(574, 15), 260065);
    c.finish_us = 20000;
    assert!(c.missed_at(Some(574), 604));
    assert!(!c.missed_at(Some(574), 574));
    c.notice = 0;
    c.outcome = Outcome::Late;
    assert_eq!(
        c.caption(|i| (127 + i - 574).to_string()),
        "B→F · Kept 176 · Too late"
    );
    assert!(!c.missed_at(Some(574), 604));
    c.first_change = None;
    assert_eq!(c.decision_us(574, 15), -300000);
}

#[test]
fn recut_receipt_binds_actual_holds_deadline_and_effective_edit() {
    let mut r = super::tests::fixture();
    r.held_camera_mask = Some(255);
    r.replay_start = Some(50);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    let mut c = Receipt {
        first_change: None,
        previous: (7, 64, 0),
        requested: (1, 57, 5),
        notice: 1,
        held: 255,
        start_us: 19_998,
        finish_us: 19_999,
        outcome: Outcome::Accepted,
    };
    assert!(c.valid(&r) && !c.late());
    c.finish_us = 20_000;
    assert!(c.valid(&r) && c.late());
    c.start_us = 20_000;
    assert!(!c.valid(&r));
    c.outcome = Outcome::Late;
    assert!(!c.valid(&r));
    r.grade.replay_cut = Some((50, 7, 64, 0));
    assert!(c.valid(&r) && c.late());
    c.notice = 0;
    assert!(c.valid(&r) && !c.late());
    c.notice = 2;
    c.outcome = Outcome::Unheld;
    assert!(!c.valid(&r));
    r.held_camera_mask = Some(223);
    assert!(!c.valid(&r));
    c.held = 223;
    assert!(c.valid(&r));
    c.requested = (8, 57, 5);
    assert!(!c.valid(&r));
    c.requested = (7, 61, 5);
    c.first_change = Some(61);
    assert!(c.valid(&r));
    c.first_change = Some(64);
    assert!(!c.valid(&r));
    c.requested = (7, 72, 5);
    assert!(c.valid(&r));
    c.first_change = Some(50);
    assert!(!c.valid(&r));
    // Legacy reports always closed admission at entry.
    c.first_change = None;
    assert!(c.valid(&r));
}

#[derive(Deserialize)]
pub(super) struct Receipt {
    first_change: Option<usize>,
    previous: Cut,
    requested: Cut,
    notice: u64,
    held: u8,
    start_us: u64,
    finish_us: u64,
    outcome: Outcome,
}

impl Receipt {
    fn decision_us(&self, start: usize, lead: usize) -> i128 {
        let elapsed = self.first_change.unwrap_or(start) - start;
        (elapsed as i128 - lead as i128 - 1 - i128::from(self.notice)) * i128::from(PERIOD)
            + i128::from(self.finish_us)
    }

    pub fn missed_at(&self, entry: Option<usize>, ordinal: usize) -> bool {
        self.late() && self.first_change.or(entry) == Some(ordinal)
    }

    pub fn late(&self) -> bool {
        self.notice != 0
            && (self.outcome == Outcome::Late || self.finish_us >= self.notice * PERIOD)
    }

    pub fn valid(&self, r: &Report) -> bool {
        let Some((start, a, t, b)) = r.grade.replay_cut else {
            return false;
        };
        let valid = |(x, i, y): Cut| {
            x < 8 && y < 8 && x != y && i > start && i < start + r.grade.replay_ticks()
        };
        if !valid(self.previous)
            || !valid(self.requested)
            || self.previous == self.requested
            || self.notice > 25
            || self.start_us > self.finish_us
            || self.held & !r.held_camera_mask.unwrap_or_default() != 0
        {
            return false;
        }
        let (x, _, y) = self.requested;
        let first = if self.previous.0 == x {
            self.previous.1.min(self.requested.1)
        } else {
            start
        };
        if self.first_change.is_some_and(|i| i != first) {
            return false;
        }
        let complete = [x, y].iter().all(|&id| self.held & (1 << id) != 0);
        let budget = self.notice * PERIOD;
        let effective = if self.outcome == Outcome::Accepted {
            self.requested
        } else {
            self.previous
        };
        (a, t, b) == effective
            && match self.outcome {
                Outcome::Accepted => complete && self.start_us < budget,
                Outcome::Unheld => !complete && self.start_us < budget,
                Outcome::Late => self.finish_us >= budget,
            }
    }

    fn pair((x, _, y): Cut) -> String {
        format!(
            "{}→{}",
            char::from(b'A' + x as u8),
            char::from(b'A' + y as u8)
        )
    }

    fn caption(&self, position: impl Fn(usize) -> String) -> String {
        let take = Self::pair(self.requested);
        let original = Self::pair(self.previous);
        if take == original && !self.late() {
            let old = position(self.previous.1);
            let new = position(self.requested.1);
            return match self.outcome {
                Outcome::Accepted => format!("{take} · Cut moved {old}→{new}"),
                Outcome::Late => format!("{take} · Kept {old} · Too late"),
                Outcome::Unheld => format!("{take} · Kept {old} · Missing HQ"),
            };
        }
        if self.late() {
            return format!(
                "{} · Recut deadline missed",
                if self.outcome == Outcome::Accepted {
                    take
                } else {
                    original
                }
            );
        }
        match self.outcome {
            Outcome::Accepted => format!(
                "Recut {take} · {:.3} ms spare",
                (self.notice * PERIOD - self.finish_us) as f64 / 1000.
            ),
            Outcome::Late => format!("Kept {original} · {take} too late"),
            Outcome::Unheld => {
                let absent: String = [self.requested.0, self.requested.2]
                    .into_iter()
                    .filter(|&id| self.held & (1 << id) == 0)
                    .map(|id| char::from(b'A' + id as u8))
                    .collect();
                format!("Kept {original} · {absent} not held")
            }
        }
    }
}

impl View {
    pub(super) fn recut_title(&self, default: String, cx: &Context<Self>) -> gpui::AnyElement {
        let r = &self.report;
        let (Some(c), Some((start, _, change, _))) = (&r.grade.recut, r.grade.replay_cut) else {
            return div().text_2xl().child(default).into_any_element();
        };
        let describe = |cut: Cut| format!("{} at {}", Receipt::pair(cut), r.replay_position(cut.1));
        let affected = c.first_change.unwrap_or(start);
        let decision_ms = c.decision_us(start, r.grade.input_slots) as f64 / 1000.;
        let mut tip = format!(
            "Original {} · Requested {}\nDispatch deadline: picture {} · {} ms notice\nDecision {:+.3} ms from scheduled entry",
            describe(c.previous),
            describe(c.requested),
            r.replay_position(affected),
            c.notice * 20,
            decision_ms
        );
        if let Some((id, i)) = r.omit_hq {
            tip.push_str(&format!("\nOmitted {} {i}", char::from(b'A' + id as u8)));
        }
        div()
            .id("recut")
            .text_2xl()
            .cursor_pointer()
            .child(format!("{} ›", c.caption(|i| r.replay_position(i))))
            .hover(|el| el.bg(rgb(0x25435b)))
            .tooltip(move |_, cx| cx.new(|_| super::super::TimelineTip(tip.clone())).into())
            .on_click(cx.listener(move |v, _, _, cx| {
                v.slot = change + v.report.delay(5);
                v.anchor = 5;
                cx.notify();
            }))
            .into_any_element()
    }
}
