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
fn recut_receipt_binds_actual_holds_deadline_and_effective_edit() {
    let mut r = super::tests::fixture();
    r.held_camera_mask = Some(255);
    r.replay_start = Some(50);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    let mut c = Receipt {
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
}

#[derive(Deserialize)]
pub(super) struct Receipt {
    previous: Cut,
    requested: Cut,
    notice: u64,
    held: u8,
    start_us: u64,
    finish_us: u64,
    outcome: Outcome,
}

impl Receipt {
    pub fn late(&self) -> bool {
        self.notice != 0
            && (self.outcome == Outcome::Late || self.finish_us >= self.notice * PERIOD)
    }

    pub fn valid(&self, r: &Report) -> bool {
        let Some((start, a, t, b)) = r.grade.replay_cut else {
            return false;
        };
        let valid =
            |(x, i, y): Cut| x < 8 && y < 8 && x != y && i > start && i < start + r.mark_len();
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

    fn caption(&self) -> String {
        let take = Self::pair(self.requested);
        let original = Self::pair(self.previous);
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
        let describe = |cut: Cut| {
            format!(
                "{} at {}",
                Receipt::pair(cut),
                r.mark().start + cut.1 - start
            )
        };
        let mut tip = format!(
            "Original {} · Requested {} · {} ms notice · Decision +{:.3} ms",
            describe(c.previous),
            describe(c.requested),
            c.notice * 20,
            c.finish_us as f64 / 1000.
        );
        if let Some((id, i)) = r.omit_hq {
            tip.push_str(&format!(" · Omitted {} {i}", char::from(b'A' + id as u8)));
        }
        div()
            .id("recut")
            .text_2xl()
            .cursor_pointer()
            .child(format!("{} ›", c.caption()))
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
