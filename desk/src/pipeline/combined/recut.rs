//! A proposed replay edit is separate from what actually played.
use super::*;

type Cut = (usize, usize, usize);

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Accepted,
    Late,
    Unheld,
    Kept,
}

#[derive(Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Take,
    Keep,
    Invalid,
    Timeout,
    Unavailable,
}

#[test]
fn local_replies_bind_the_dispatch_grain_and_cannot_apply_a_refused_edit() {
    let mut r = super::tests::fixture();
    r.first_grain = Some(1000);
    r.replay_start = Some(50);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    r.held_camera_mask = Some(255);
    let mut c = Receipt {
        controller: Some(Reply::Keep),
        dispatch_grain: Some(1050 + r.release_delay(4) as u64),
        previous_second: None,
        requested_second: None,
        first_change: Some(50),
        previous: (1, 57, 5),
        requested: (7, 64, 0),
        notice: 25,
        held: 255,
        start_us: 200,
        finish_us: 210,
        outcome: Outcome::Kept,
    };
    assert!(c.valid(&r) && c.problem().is_none());
    assert_eq!(c.caption(|_| String::new()), "Operator kept B→F");
    for reply in [Reply::Invalid, Reply::Timeout, Reply::Unavailable] {
        c.controller = Some(reply);
        assert!(c.valid(&r) && c.missed_at(Some(50), 50));
        assert!(!c.missed_at(Some(50), 57));
    }
    c.controller = Some(Reply::Take);
    assert!(!c.valid(&r));
    c.outcome = Outcome::Accepted;
    assert!(!c.valid(&r));
    r.grade.replay_cut = Some((50, 7, 64, 0));
    assert!(c.valid(&r));
    c.dispatch_grain = Some(1050);
    assert!(!c.valid(&r));
    c.dispatch_grain = None;
    assert!(!c.valid(&r));
}

#[test]
fn suffix_recut_binds_both_shots_and_the_earliest_changed_output() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(0);
    r.grade.replay_len = Some(25);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    r.grade.second_cut = Some((70, 7));
    r.held_camera_mask = Some(255);
    let mut c = Receipt {
        controller: None,
        dispatch_grain: None,
        previous: (1, 57, 5),
        requested: (1, 57, 5),
        previous_second: Some((73, 0)),
        requested_second: Some((70, 7)),
        first_change: Some(70),
        notice: 1,
        held: 255,
        start_us: 60,
        finish_us: 61,
        outcome: Outcome::Accepted,
    };
    assert!(c.valid(&r));
    assert!(c.caption(|i| i.to_string()).contains("B→F→H"));
    assert_eq!(c.next_difference(50, 75, 50), Some(70));
    assert_eq!(c.next_difference(50, 75, 70), Some(73));
    assert_eq!(c.next_difference(50, 75, 74), Some(70));
    assert_eq!(c.difference_label(70), "Recut accepted · F → H");
    assert_eq!(c.difference_label(73), "Recut accepted · A → H");
    assert_eq!(c.other_camera(69), None);
    assert_eq!(c.other_camera(70), Some(5));
    assert_eq!(c.other_camera(73), Some(0));
    c.held = 254;
    r.missing_masks = vec![(0, 1), (1, 1), (2, 128)];
    assert_eq!(
        c.alternate_issue(&r, 73).as_deref(),
        Some("A mark missing HQ at 0")
    );
    assert_eq!(c.alternate_issue(&r, 70), None);
    assert_eq!(c.alternate_issue(&r, 57), None);
    c.held = 255;
    r.missing_masks.clear();
    c.first_change = Some(57);
    assert!(!c.valid(&r));
    c.first_change = Some(70);
    c.held = 127;
    assert!(!c.valid(&r));
    c.outcome = Outcome::Unheld;
    assert!(!c.valid(&r));
    r.grade.second_cut = c.previous_second;
    assert!(c.valid(&r));
    assert_eq!(c.caption(|i| i.to_string()), "Kept B→F→A · H not held");
    assert_eq!(c.difference_label(73), "Kept A · Proposed H");
    assert_eq!(c.other_camera(73), Some(7));
    assert_eq!(
        c.alternate_issue(&r, 73).as_deref(),
        Some("H hold unconfirmed at decision")
    );
    r.missing_masks = vec![(0, 1), (24, 128)];
    assert_eq!(
        c.alternate_issue(&r, 70).as_deref(),
        Some("H mark missing HQ at 24")
    );
    r.missing_masks.clear();
    for invalid in [
        None,
        Some((57, 7)),
        Some((75, 7)),
        Some((70, 5)),
        Some((70, 8)),
    ] {
        c.requested_second = invalid;
        assert!(!c.valid(&r));
    }
    c.requested_second = Some((70, 7));
    c.requested = (1, 56, 5);
    assert!(!c.valid(&r));
    c.first_change = Some(56);
    assert!(c.valid(&r));
    assert_eq!(c.next_difference(50, 75, 56), Some(70));
    assert_eq!(c.difference_label(57), "Same camera in both edits");
    r.grade.recut = Some(c);
    assert_eq!(r.return_step(73, "d"), Some(56));
}

#[test]
fn moving_only_the_cut_names_both_positions_and_the_actual_deadline() {
    let mut c = Receipt {
        controller: None,
        dispatch_grain: None,
        previous_second: None,
        requested_second: None,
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
        controller: None,
        dispatch_grain: None,
        previous_second: None,
        requested_second: None,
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
    controller: Option<Reply>,
    dispatch_grain: Option<u64>,
    previous_second: Option<(usize, usize)>,
    requested_second: Option<(usize, usize)>,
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
    pub(super) fn request_turn(&self, entry: usize, delay: usize) -> usize {
        (self.first_change.unwrap_or(entry) + delay).saturating_sub(self.notice as usize)
    }
    fn difference(&self, i: usize) -> Option<(char, char)> {
        let camera = |(a, k, b): Cut, last: Option<(usize, usize)>| {
            let id = if i < k {
                a
            } else if let Some((_, c)) = last.filter(|(at, _)| i >= *at) {
                c
            } else {
                b
            };
            char::from(b'A' + id as u8)
        };
        let old = camera(self.previous, self.previous_second);
        let new = camera(self.requested, self.requested_second);
        (old != new).then_some((old, new))
    }
    // Old cut positions can matter even while the effective shot continues.
    // Exclude shared stretches, including any rejoin between two changes.
    pub(super) fn next_difference(&self, start: usize, end: usize, i: usize) -> Option<usize> {
        (i + 1..end).chain(start..i).find(|&at| {
            self.difference(at).is_some()
                && (at == start || self.difference(at) != self.difference(at - 1))
        })
    }
    pub(super) fn difference_label(&self, i: usize) -> String {
        match self.difference(i) {
            None => "Same camera in both edits".into(),
            Some((old, new)) if self.outcome == Outcome::Accepted => {
                format!("Recut accepted · {old} → {new}")
            }
            Some((old, new)) => format!("Kept {old} · Proposed {new}"),
        }
    }
    pub(super) fn other_camera(&self, i: usize) -> Option<usize> {
        let (old, new) = self.difference(i)?;
        let camera = if self.outcome == Outcome::Accepted {
            old
        } else {
            new
        };
        Some(usize::from(camera as u8 - b'A'))
    }
    // H follows the selected angle. Explain the other edit here, including
    // a gap outside the part of its mark which that edit would have used.
    pub(super) fn alternate_issue(&self, r: &Report, i: usize) -> Option<String> {
        let id = self.other_camera(i)?;
        let camera = char::from(b'A' + id as u8);
        let bit = 1 << id;
        if self.held & bit != 0 {
            return None;
        }
        Some(
            match r
                .mark()
                .find(|&source| mask(&r.missing_masks, source) & bit != 0)
            {
                Some(source) => format!("{camera} mark missing HQ at {source}"),
                None => format!("{camera} hold unconfirmed at decision"),
            },
        )
    }
    fn decision_us(&self, start: usize, lead: usize) -> i128 {
        let elapsed = self.first_change.unwrap_or(start) - start;
        (elapsed as i128 - lead as i128 - 1 - i128::from(self.notice)) * i128::from(PERIOD)
            + i128::from(self.finish_us)
    }

    pub fn missed_at(&self, entry: Option<usize>, ordinal: usize) -> bool {
        self.problem().is_some() && self.first_change.or(entry) == Some(ordinal)
    }

    pub fn problem(&self) -> Option<&'static str> {
        match self.controller {
            Some(Reply::Timeout) => Some("No recut reply"),
            Some(Reply::Invalid) => Some("Invalid recut reply"),
            Some(Reply::Unavailable) => Some("Controller unavailable"),
            _ if self.late() => Some("Recut deadline missed"),
            _ => None,
        }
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
            || self.previous == self.requested && self.previous_second == self.requested_second
            || self.notice > if self.controller.is_some() { 250 } else { 25 }
            || self.controller.is_some() && (self.notice == 0 || self.first_change.is_none())
            || (self.outcome == Outcome::Kept)
                == matches!(self.controller, None | Some(Reply::Take))
            || self.dispatch_grain.is_some() != self.controller.is_some()
            || self.start_us > self.finish_us
            || self.held & !r.held_camera_mask.unwrap_or_default() != 0
        {
            return false;
        }
        let x = self.requested.0;
        let first = if self.previous == self.requested {
            let (Some(old), Some(new)) = (self.previous_second, self.requested_second) else {
                return false;
            };
            old.0.min(new.0)
        } else if self.previous.0 == x {
            self.previous.1.min(self.requested.1)
        } else {
            start
        };
        if self.first_change.is_some_and(|i| i != first) {
            return false;
        }
        if self.dispatch_grain.is_some()
            && r.first_grain
                .and_then(|base| base.checked_add((first + r.release_delay(4)) as u64))
                != self.dispatch_grain
        {
            return false;
        }
        if !self.valid_second(r, start) {
            return false;
        }
        let complete = self.requested_angles().all(|id| self.held & (1 << id) != 0);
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
                Outcome::Kept => true,
            }
    }

    fn requested_angles(&self) -> impl Iterator<Item = usize> {
        [self.requested.0, self.requested.2].into_iter().chain(
            self.requested_second
                .map(|(_, id)| id)
                .filter(|&id| id != self.requested.0),
        )
    }

    fn valid_second(&self, r: &Report, start: usize) -> bool {
        let Some(actual) = r.grade.second_cut else {
            return self.previous_second.is_none() && self.requested_second.is_none();
        };
        let (Some(old), Some(new)) = (self.previous_second, self.requested_second) else {
            return false;
        };
        let valid = |(_, at, b): Cut, (last, c): (usize, usize)| {
            c < 8 && b != c && at < last && last < start + r.grade.replay_ticks()
        };
        self.first_change.is_some()
            && valid(self.previous, old)
            && valid(self.requested, new)
            && actual
                == if self.outcome == Outcome::Accepted {
                    new
                } else {
                    old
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
        let label = |cut, second: Option<(usize, usize)>| {
            let mut pair = Self::pair(cut);
            if let Some((_, id)) = second {
                pair.push('→');
                pair.push(char::from(b'A' + id as u8));
            }
            pair
        };
        let take = label(self.requested, self.requested_second);
        let original = label(self.previous, self.previous_second);
        if self.outcome == Outcome::Kept {
            return self.problem().map_or_else(
                || format!("Operator kept {original}"),
                |reason| format!("Kept {original} · {reason}"),
            );
        }
        if take == original && !self.late() {
            if self.previous != self.requested && self.previous_second != self.requested_second {
                return match self.outcome {
                    Outcome::Accepted => format!("{take} · Both cuts moved"),
                    Outcome::Late => format!("{take} · Both cuts kept · Too late"),
                    Outcome::Unheld => format!("{take} · Both cuts kept · Missing HQ"),
                    Outcome::Kept => unreachable!(),
                };
            }
            let (from, to) = if self.previous == self.requested
                && let (Some(a), Some(b)) = (self.previous_second, self.requested_second)
            {
                (a.0, b.0)
            } else {
                (self.previous.1, self.requested.1)
            };
            let old = position(from);
            let new = position(to);
            return match self.outcome {
                Outcome::Accepted => format!("{take} · Cut moved {old}→{new}"),
                Outcome::Late => format!("{take} · Kept {old} · Too late"),
                Outcome::Unheld => format!("{take} · Kept {old} · Missing HQ"),
                Outcome::Kept => unreachable!(),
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
            Outcome::Kept => unreachable!(),
            Outcome::Unheld => {
                let absent: String = self
                    .requested_angles()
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
        let describe = |cut: Cut, second: Option<(usize, usize)>| {
            let mut s = format!("{} at {}", Receipt::pair(cut), r.replay_position(cut.1));
            if let Some((at, id)) = second {
                s.push_str(&format!(
                    " → {} at {}",
                    char::from(b'A' + id as u8),
                    r.replay_position(at)
                ));
            }
            s
        };
        let change = if c.previous == c.requested {
            r.grade.second_cut.map_or(change, |v| v.0)
        } else {
            change
        };
        let affected = c.first_change.unwrap_or(start);
        let decision_ms = c.decision_us(start, r.grade.input_slots) as f64 / 1000.;
        let mut tip = format!(
            "Original {} · Requested {}\nDispatch deadline: picture {} · {} ms notice\nDecision {:+.3} ms from scheduled entry",
            describe(c.previous, c.previous_second),
            describe(c.requested, c.requested_second),
            r.replay_position(affected),
            c.notice * 20,
            decision_ms
        );
        if let Some((id, i)) = r.omit_hq {
            tip.push_str(&format!("\nOmitted {} {i}", char::from(b'A' + id as u8)));
        }
        if let Some(reply) = c.controller {
            tip.push_str(match reply {
                Reply::Take => "\nLocal controller requested the new edit",
                Reply::Keep => "\nLocal controller chose the original edit",
                Reply::Timeout => "\nNo controller reply before dispatch",
                Reply::Invalid => "\nMalformed reply or wrong dispatch Grain",
                Reply::Unavailable => "\nLocal controller communication failed",
            });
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
