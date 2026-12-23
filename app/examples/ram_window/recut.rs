//! One replacement before the first affected dispatch. The clocks of
//! any unchanged pictures keep running while the proposal is pending.
use super::Rotation;
use anyhow::{Context, ensure};
use replay_pipeline::{AngleCut, RecutRefusal};
use std::sync::atomic::{AtomicU8, Ordering};

const PENDING: u8 = 0;
const ORIGINAL: u8 = 1;
const REVISED: u8 = 2;

#[cfg(test)]
fn example() -> Proposal {
    let insert = replay_pipeline::Insert::new(127..152, 574).unwrap();
    Proposal {
        previous: AngleCut::new(insert, [7, 0], 14).unwrap(),
        replacement: AngleCut::new(insert, [1, 5], 7).unwrap(),
        notice: 1,
        first_change: 574,
        recorded_end: 152,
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
        let p = Proposal::parse(request, old, insert).unwrap();
        let g = Gate::new(p);
        assert_eq!(g.first_change(), first);
        for i in 574..first {
            assert_eq!(g.rotation().camera(i as usize + super::DELAY), 1);
        }
        for id in p.replacement.angles() {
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
            let expected = Rotation::Edited(if accepted { p.replacement } else { p.previous });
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
    assert_eq!(g.freeze(), Rotation::Edited(p.previous));
    let g = Gate::new(p);
    g.confirm(1);
    g.confirm(5);
    assert_eq!(g.freeze(), Rotation::Edited(p.previous));
    assert_eq!(g.choose(19_999).1, Err(RecutRefusal::DispatchStarted));
    assert_eq!(g.freeze(), Rotation::Edited(p.previous));
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Proposal {
    pub previous: AngleCut<usize>,
    pub replacement: AngleCut<usize>,
    pub notice: u64,
    pub first_change: u64,
    pub recorded_end: u64,
}

impl Proposal {
    pub fn parse(
        value: &str,
        previous: AngleCut<usize>,
        insert: replay_pipeline::Insert,
    ) -> anyhow::Result<Self> {
        let (cut, notice) = value
            .rsplit_once(':')
            .context("expected --recut FROM:AFTER:TO:NOTICE")?;
        let replacement = super::super::angles::parse(cut, insert)?;
        let notice = notice.parse()?;
        ensure!(
            notice <= 25 && replacement != previous,
            "recut requires a different edit and 0–25 ticks of notice"
        );
        Ok(Self {
            previous,
            replacement,
            notice,
            first_change: previous
                .first_change(replacement)
                .map_err(|_| anyhow::anyhow!("invalid recut"))?,
            recorded_end: insert.recorded().end,
        })
    }
}

#[derive(serde::Serialize)]
pub(super) struct Receipt {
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
        self.notice == 0 || (self.outcome != "late" && self.finish_us < self.notice * 20_000)
    }
}

pub(super) struct Gate {
    proposal: Proposal,
    held: AtomicU8,
    state: AtomicU8,
}

impl Gate {
    pub fn recorded_end(&self) -> u64 {
        self.proposal.recorded_end
    }
    pub fn first_change(&self) -> u64 {
        self.proposal.first_change
    }

    pub fn decide(&self, read_base: u64) -> anyhow::Result<Receipt> {
        let p = self.proposal;
        let tick = read_base + p.first_change - p.notice;
        super::wake(tick, 0)?;
        let start_us = super::publication_offset_us(tick)?;
        let (held, result) = self.choose(start_us);
        let finish_us = super::publication_offset_us(tick)?;
        ensure!(finish_us >= start_us, "TAI moved backwards during recut");
        let outcome = match result {
            Ok(()) => "accepted",
            Err(RecutRefusal::Incomplete(_)) => "unheld",
            Err(RecutRefusal::DispatchStarted) => "late",
            Err(_) => anyhow::bail!("invalid recut proposal"),
        };
        Ok(Receipt {
            first_change: p.first_change,
            previous: Rotation::Edited(p.previous).edit().unwrap(),
            requested: Rotation::Edited(p.replacement).edit().unwrap(),
            notice: p.notice,
            held,
            start_us,
            finish_us,
            outcome,
        })
    }
    pub fn new(proposal: Proposal) -> Self {
        Self {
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

    pub fn rotation(&self) -> Rotation {
        Rotation::Edited(if self.state.load(Ordering::Acquire) == REVISED {
            self.proposal.replacement
        } else {
            self.proposal.previous
        })
    }

    // The first capture shard at dispatch closes any outstanding
    // proposal. Neither a late controller nor a slower shard can split
    // the two read requests across different versions of the edit.
    pub fn freeze(&self) -> Rotation {
        let _ = self
            .state
            .compare_exchange(PENDING, ORIGINAL, Ordering::AcqRel, Ordering::Acquire);
        self.rotation()
    }

    fn choose(&self, offset_us: u64) -> (u8, Result<(), RecutRefusal<usize>>) {
        let held = self.held.load(Ordering::Acquire);
        let p = self.proposal;
        let decision = p
            .previous
            .recut(p.replacement, offset_us, p.notice * 20_000, |id, _| {
                held & (1 << id) != 0
            });
        let state = if decision.is_ok() { REVISED } else { ORIGINAL };
        let result = if self
            .state
            .compare_exchange(PENDING, state, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            decision.map(|_| ())
        } else {
            Err(RecutRefusal::DispatchStarted)
        };
        (held, result)
    }
}
