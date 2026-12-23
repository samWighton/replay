//! One replacement before the first affected dispatch. The clocks of
//! any unchanged pictures keep running while the proposal is pending.
use super::Rotation;
use anyhow::{Context, ensure};
#[cfg(test)]
use replay_pipeline::AngleCut;
use replay_pipeline::RecutRefusal;
use std::sync::atomic::{AtomicU8, Ordering};

#[path = "decision.rs"]
mod decision;
use decision::{Controller, Reply};

// Ordered so freeze can close both undecided states with fetch_max
// while preserving either terminal choice.
const PENDING: u8 = 0;
const CHECKING: u8 = 1;
const ORIGINAL: u8 = 2;
const REVISED: u8 = 3;

#[cfg(test)]
fn example() -> Proposal {
    let insert = replay_pipeline::Insert::new(127..152, 574).unwrap();
    Proposal {
        entry: 574,
        outputs: 25,
        previous: Rotation::Edited(AngleCut::new(insert, [7, 0], 14).unwrap()),
        replacement: Rotation::Edited(AngleCut::new(insert, [1, 5], 7).unwrap()),
        notice: 1,
        first_change: 574,
    }
}

#[test]
fn only_a_timely_take_can_apply_a_prepared_local_recut() {
    let p = example();
    for (reply, offset, expected) in [
        (Reply::Take, 19999, "accepted"),
        (Reply::Take, 20000, "late"),
        (Reply::Keep, 100, "kept"),
        (Reply::Invalid, 100, "kept"),
        (Reply::Unavailable, 100, "kept"),
        (Reply::Timeout, 20001, "kept"),
    ] {
        let g = Gate::new(p);
        g.confirm(1);
        g.confirm(5);
        assert_eq!(g.resolve(Some(reply), offset).unwrap().1, expected);
        assert_eq!(g.choose(0).1, Err(RecutRefusal::DispatchStarted));
        assert_eq!(
            g.freeze(),
            if expected == "accepted" {
                p.replacement
            } else {
                p.previous
            }
        );
    }
}

#[test]
fn a_confirmation_during_the_operator_wait_cannot_expand_the_offer() {
    for (reply, expected) in [(Reply::Take, "unheld"), (Reply::Keep, "kept")] {
        let p = example();
        let g = Gate::new(p);
        g.confirm(1);
        let offered = g.confirmed();
        g.confirm(5);
        let (held, outcome) = g.resolve_at(offered, Some(reply), 100, || Ok(101)).unwrap();
        assert_eq!(held, 1 << 1);
        assert_eq!(outcome, expected);
        assert_eq!(g.freeze(), p.previous);
    }
}

#[test]
fn admission_rechecks_the_clock_without_exposing_a_tentative_recut() {
    let p = example();
    for (now, dispatch, accepted) in [
        (19_999, false, true),
        (20_000, false, false),
        (19_999, true, false),
    ] {
        let g = Gate::new(p);
        g.confirm(1);
        g.confirm(5);
        let (_, outcome) = g
            .resolve_at(g.confirmed(), Some(Reply::Take), 100, || {
                assert_eq!(g.rotation(), p.previous);
                if dispatch {
                    assert_eq!(g.freeze(), p.previous);
                }
                Ok(now)
            })
            .unwrap();
        assert_eq!(outcome, if accepted { "accepted" } else { "late" });
        let chosen = if accepted { p.replacement } else { p.previous };
        assert_eq!(g.freeze(), chosen);
        assert_eq!(g.rotation(), chosen);
    }
}

#[test]
fn clock_failure_closes_the_gate_on_the_original_edit() {
    for reading in [Ok(99), Err(anyhow::anyhow!("clock unavailable"))] {
        let p = example();
        let g = Gate::new(p);
        g.confirm(1);
        g.confirm(5);
        assert!(
            g.resolve_at(g.confirmed(), Some(Reply::Take), 100, || reading)
                .is_err()
        );
        assert_eq!(g.state.load(Ordering::Acquire), ORIGINAL);
        assert_eq!(g.choose(101).1, Err(RecutRefusal::DispatchStarted));
        assert_eq!(g.rotation(), p.previous);
    }
}

#[test]
fn moving_a_cut_does_not_freeze_the_unchanged_prefix() {
    let insert = replay_pipeline::Insert::new(127..177, 574).unwrap();
    let old = AngleCut::new(insert, [1, 5], 30).unwrap();
    for (request, first) in [
        ("B:49:A:1", 604),
        ("B:17:F:1", 591),
        ("B:30:A:1", 604),
        ("H:30:F:1", 574),
    ] {
        let p = Proposal::parse(request, Rotation::Edited(old), insert).unwrap();
        let g = Gate::new(p);
        assert_eq!(g.first_change(), first);
        for i in 574..first {
            assert_eq!(g.rotation().camera(i as usize + super::DELAY), 1);
        }
        let (a, _, b) = p.replacement.edit().unwrap();
        for id in [a, b] {
            g.confirm(id);
        }
        assert!(g.choose(19_999).1.is_ok());
        assert_ne!(
            g.freeze().camera(first as usize + super::DELAY),
            Rotation::Edited(old).camera(first as usize + super::DELAY)
        );
    }
}

#[test]
fn last_shot_decision_respects_both_prior_cuts_and_the_proposed_hold() {
    let clip =
        replay_pipeline::Insert::at_speed(100..150, 547, replay_pipeline::ReplaySpeed::Quarter)
            .unwrap();
    let old = super::super::angles::sequence("B:97:F:199:A", clip).unwrap();
    let p = Proposal::parse("B:97:F:151:H:1", old, clip).unwrap();
    assert_eq!(p.first_change, 698);
    for (held, offset, expected) in [
        (255u8, 19999, Ok(())),
        (127, 10, Err(RecutRefusal::Incomplete(7))),
        (255, 20000, Err(RecutRefusal::DispatchStarted)),
    ] {
        let g = Gate::new(p);
        for i in 0..8 {
            if held & (1 << i) != 0 {
                g.confirm(i);
            }
        }
        assert_eq!(g.choose(offset).1, expected);
        let selected = g.freeze();
        assert_eq!(selected.camera(697 + super::DELAY), 5);
        assert_eq!(
            selected.camera(698 + super::DELAY),
            if expected.is_ok() { 7 } else { 5 }
        );
    }
    assert!(Proposal::parse("B:97:F:1", old, clip).is_err());
    assert!(Proposal::parse("B:97:F:199:A:1", old, clip).is_err());
}

#[test]
fn concurrent_shards_and_controller_agree_on_one_cut() {
    let p = example();
    for _ in 0..32 {
        let g = Gate::new(p);
        g.confirm(1);
        g.confirm(5);
        std::thread::scope(|s| {
            let controller = s.spawn(|| g.choose(10));
            let shards = std::array::from_fn::<_, 4, _>(|_| s.spawn(|| g.freeze()));
            let accepted = controller.join().unwrap().1.is_ok();
            let expected = if accepted { p.replacement } else { p.previous };
            for shard in shards {
                assert_eq!(shard.join().unwrap(), expected);
            }
            assert_eq!(g.rotation(), expected);
        });
    }
}

#[test]
fn confirming_a_late_hold_cannot_change_a_dispatch() {
    let p = example();
    let g = Gate::new(p);
    g.confirm(1);
    assert_eq!(g.choose(300).1, Err(RecutRefusal::Incomplete(5)));
    g.confirm(5);
    assert_eq!(g.freeze(), p.previous);
    let g = Gate::new(p);
    g.confirm(1);
    g.confirm(5);
    assert_eq!(g.freeze(), p.previous);
    assert_eq!(g.choose(19_999).1, Err(RecutRefusal::DispatchStarted));
    assert_eq!(g.freeze(), p.previous);
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Proposal {
    entry: u64,
    outputs: u64,
    pub previous: Rotation,
    pub replacement: Rotation,
    pub notice: u64,
    pub first_change: u64,
}

impl Proposal {
    pub fn parse(
        value: &str,
        previous: Rotation,
        insert: replay_pipeline::Insert,
    ) -> anyhow::Result<Self> {
        let (cut, notice) = value
            .rsplit_once(':')
            .context("expected --recut FROM:AFTER:TO:NOTICE")?;
        let (replacement, first_change) = match previous {
            Rotation::Edited(old) => {
                let new = super::super::angles::parse(cut, insert)?;
                (Rotation::Edited(new), old.first_change(new))
            }
            Rotation::Sequence(old) => {
                let replacement = super::super::angles::sequence(cut, insert)?;
                let Rotation::Sequence(new) = replacement else {
                    unreachable!()
                };
                (replacement, old.first_change(&new))
            }
            _ => anyhow::bail!("recut requires a scheduled edit"),
        };
        let notice = notice.parse()?;
        let limit = if std::env::var_os("REPLAY_WINDOW_DECISION_SOCKET").is_some() {
            250
        } else {
            25
        };
        ensure!(
            notice <= limit && replacement != previous,
            "recut requires a different edit and at most {limit} ticks of notice"
        );
        let range = insert.presentation();
        Ok(Self {
            entry: range.start,
            outputs: range.end - range.start,
            previous,
            replacement,
            notice,
            first_change: first_change.map_err(|_| anyhow::anyhow!("invalid recut"))?,
        })
    }
}

#[derive(serde::Serialize)]
pub(super) struct Receipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    controller: Option<Reply>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dispatch_grain: Option<u64>,
    previous_second: Option<(u64, usize)>,
    requested_second: Option<(u64, usize)>,
    first_change: u64,
    previous: (usize, u64, usize),
    requested: (usize, u64, usize),
    notice: u64,
    held: u8,
    start_us: u64,
    finish_us: u64,
    outcome: &'static str,
}

impl Receipt {
    pub fn timely(&self) -> bool {
        matches!(self.controller, None | Some(Reply::Keep | Reply::Take))
            && (self.notice == 0
                || (self.outcome != "late" && self.finish_us < self.notice * 20_000))
    }
}

pub(super) struct Gate {
    pub comparison: Option<std::sync::Arc<super::samples::Comparison>>,
    controller: Option<Controller>,
    proposal: Proposal,
    held: AtomicU8,
    state: AtomicU8,
}

impl Gate {
    pub fn configured(
        proposal: Proposal,
        insert: Option<replay_pipeline::Insert>,
    ) -> anyhow::Result<Self> {
        let mut gate = Self::new(proposal);
        if let Some(path) = std::env::var_os("REPLAY_WINDOW_DECISION_SOCKET") {
            gate.controller = Some(Controller::open(path.as_ref(), proposal)?);
            if std::env::var_os("REPLAY_WINDOW_DECISION_PROXIES").as_deref() == Some("1".as_ref()) {
                gate.comparison = Some(std::sync::Arc::new(super::samples::Comparison::new(
                    proposal,
                    insert.context("missing replay")?,
                )));
            }
        }
        Ok(gate)
    }

    pub fn first_change(&self) -> u64 {
        self.proposal.first_change
    }

    pub fn decide(&self, read_base: u64, output_base: u64) -> anyhow::Result<Receipt> {
        let p = self.proposal;
        let output = output_base + p.first_change;
        let tick = read_base + p.first_change - p.notice;
        super::wake(tick, 0)?;
        // Confirmations only accumulate. Keep the operator's exact offer
        // through validation and reporting, even if a late audit completes.
        let offered = self.confirmed();
        let controller = self.controller.as_ref().map(|peer| {
            peer.ask(
                p,
                tick,
                offered,
                self.comparison.as_deref().map(|pair| (pair, output)),
            )
        });
        let start_us = super::publication_offset_us(tick)?;
        let (held, outcome) = self.resolve_at(offered, controller, start_us, || {
            super::publication_offset_us(tick)
        })?;
        let finish_us = super::publication_offset_us(tick)?;
        ensure!(finish_us >= start_us, "TAI moved backwards during recut");
        if let Some(peer) = &self.controller {
            peer.confirm(tick + p.notice, outcome);
            // This is the controller thread. Never hold up the MXL reader
            // for serialisation, a socket write or a missing observation.
            if let Some(pair) = &self.comparison {
                let dispatch = tick + p.notice;
                if super::wake(output + 2, 0).is_ok()
                    && let Some(packet) = pair.feedback(dispatch, output)
                {
                    peer.feedback(&packet);
                }
                let first = output_base + p.entry;
                if super::wake(first + p.outputs + 1, 0).is_ok()
                    && let Some(insert) = pair.insert.get()
                    && insert.first == first
                    && insert.rows.len() as u64 == p.outputs
                {
                    peer.feedback(&serde_json::json!({"dispatch_grain":dispatch,"first_grain":first,"returns":insert.rows}));
                }
            }
        }
        Ok(Receipt {
            controller,
            dispatch_grain: controller.map(|_| tick + p.notice),
            first_change: p.first_change,
            previous: p.previous.edit().unwrap(),
            requested: p.replacement.edit().unwrap(),
            previous_second: p.previous.second_cut(),
            requested_second: p.replacement.second_cut(),
            notice: p.notice,
            held,
            start_us,
            finish_us,
            outcome,
        })
    }
    #[cfg(test)]
    fn resolve(
        &self,
        controller: Option<Reply>,
        start_us: u64,
    ) -> anyhow::Result<(u8, &'static str)> {
        self.resolve_at(self.confirmed(), controller, start_us, || Ok(start_us))
    }

    fn resolve_at(
        &self,
        offered: u8,
        controller: Option<Reply>,
        start_us: u64,
        clock: impl FnOnce() -> anyhow::Result<u64>,
    ) -> anyhow::Result<(u8, &'static str)> {
        if !matches!(controller, None | Some(Reply::Take)) {
            self.freeze();
            return Ok((offered, "kept"));
        }
        let (held, result) = self.choose_at(offered, start_us, clock)?;
        let outcome = match result {
            Ok(()) => "accepted",
            Err(RecutRefusal::Incomplete(_)) => "unheld",
            Err(RecutRefusal::DispatchStarted) => "late",
            Err(_) => anyhow::bail!("invalid recut proposal"),
        };
        Ok((held, outcome))
    }
    pub fn new(proposal: Proposal) -> Self {
        Self {
            controller: None,
            comparison: None,
            proposal,
            held: AtomicU8::new(0),
            state: AtomicU8::new(PENDING),
        }
    }

    // Each bit is reported once, only after storage confirmed the full
    // hold. Protected ranges survive until all output workers finish.
    pub fn confirm(&self, id: usize) {
        self.held.fetch_or(1 << id, Ordering::Release);
    }

    fn confirmed(&self) -> u8 {
        self.held.load(Ordering::Acquire)
    }

    pub fn rotation(&self) -> Rotation {
        if self.state.load(Ordering::Acquire) == REVISED {
            self.proposal.replacement
        } else {
            self.proposal.previous
        }
    }

    // The first capture shard at dispatch closes any outstanding
    // proposal. Neither a late controller nor a slower shard can split
    // the two read requests across different versions of the edit.
    pub fn freeze(&self) -> Rotation {
        self.state.fetch_max(ORIGINAL, Ordering::AcqRel);
        self.rotation()
    }

    #[cfg(test)]
    fn choose(&self, offset_us: u64) -> (u8, Result<(), RecutRefusal<usize>>) {
        self.choose_at(self.confirmed(), offset_us, || Ok(offset_us))
            .unwrap()
    }

    fn choose_at(
        &self,
        held: u8,
        offset_us: u64,
        clock: impl FnOnce() -> anyhow::Result<u64>,
    ) -> anyhow::Result<(u8, Result<(), RecutRefusal<usize>>)> {
        let p = self.proposal;
        let deadline = p.notice * 20_000;
        let protected = |id: usize, _| held & (1 << id) != 0;
        let decision = match (p.previous, p.replacement) {
            (Rotation::Edited(a), Rotation::Edited(b)) => {
                a.recut(b, offset_us, deadline, protected).map(|_| ())
            }
            (Rotation::Sequence(a), Rotation::Sequence(b)) => {
                a.recut(b, offset_us, |_| deadline, protected).map(|_| ())
            }
            _ => unreachable!("matching recut shapes checked during setup"),
        };
        if self
            .state
            .compare_exchange(PENDING, CHECKING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok((held, Err(RecutRefusal::DispatchStarted)));
        }
        // A controller descheduled during validation may wake after
        // the boundary while every capture shard is also late.
        let checked = match clock() {
            Ok(t) if t >= offset_us => t,
            result => {
                self.freeze();
                result?;
                anyhow::bail!("TAI moved backwards during admission");
            }
        };
        let decision = if checked >= deadline {
            Err(RecutRefusal::DispatchStarted)
        } else {
            decision
        };
        let state = if decision.is_ok() { REVISED } else { ORIGINAL };
        let result = if self
            .state
            .compare_exchange(CHECKING, state, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            decision
        } else {
            Err(RecutRefusal::DispatchStarted)
        };
        Ok((held, result))
    }
}
