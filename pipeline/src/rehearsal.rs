//! Deterministic, tick-stepped capacity model. No pictures or live endpoints.
use crate::renders::{Lease, Pool};
use crate::{Budget, Decision, Pair, Plan, Refusal};

pub const FRAMES: usize = 200;
pub const CUT: usize = 100;
const A: Pair = Pair {
    source: 1,
    proxy: 2,
    production: 3,
};
const B: Pair = Pair {
    source: 4,
    proxy: 5,
    production: 6,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Angle,
    Grade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scenario {
    pub delay_seconds: u8,
    /// Maximum completed pictures held ahead of the output handoff.
    pub ahead: u8,
    /// Aggregate render starts per second under backlog, not worker count.
    pub capacity_fps: u8,
    pub change: Change,
    /// Notice for a decision effective at picture 100.
    pub notice: u8,
    /// Two worker interruptions starting 25 ticks apart.
    pub stall: u8,
    /// Fixed source-to-local-recording delay, independent of the proxy.
    pub arrival: u16,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            delay_seconds: 10,
            ahead: 20,
            capacity_fps: 100,
            change: Change::Angle,
            notice: 10,
            stall: 12,
            arrival: 50,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub plan: Plan,
    pub started: Option<u64>,
    pub finished: Option<u64>,
}

#[derive(Debug)]
pub struct Report {
    pub frames: Box<[Outcome]>,
    pub invalidated: usize,
    pub misses: usize,
    pub peak_ready: usize,
}

impl Scenario {
    // Carry fractional service between ticks, never unused whole starts.
    // A stalled processor accrues no credit for recovery.
    fn starts(self, elapsed: u64, credit: &mut u8) -> u8 {
        if [35, 60]
            .into_iter()
            .any(|start| (start..start + u64::from(self.stall)).contains(&elapsed))
        {
            return 0;
        }
        *credit += self.capacity_fps;
        let available = *credit / 50;
        *credit %= 50;
        available
    }

    fn budget(self) -> Budget {
        Budget {
            read: 1,
            process: 1,
            publish: 1,
            eager: self.ahead.into(),
        }
    }

    fn frame(self, index: usize, changed: bool, now: u64) -> Result<Outcome, Refusal> {
        let pair = if changed && self.change == Change::Angle {
            B
        } else {
            A
        };
        let timestamp = index as u64;
        let decision = Decision {
            source: pair.source,
            timestamp,
            presentation: timestamp + u64::from(self.delay_seconds) * 50,
            transform: u128::from(changed && self.change == Change::Grade),
            revision: u64::from(changed),
        };
        Ok(Outcome {
            plan: self.budget().plan(now, pair, decision)?,
            started: None,
            finished: None,
        })
    }

    /// One read tick and one render tick. A stall gates render starts only.
    /// Simulate an independent input prefetch one tick before each eligible
    /// start, never retaining a decoded picture in a storage buffer.
    pub fn run(self) -> Result<Report, Refusal> {
        if !(10..=30).contains(&self.delay_seconds)
            || self.ahead > 50
            || !(1..=100).contains(&self.capacity_fps)
            || self.stall > 25
        {
            return Err(Refusal::Budget);
        }
        let mut frames = (0..FRAMES)
            .map(|i| self.frame(i, false, 0))
            .collect::<Result<Vec<_>, _>>()?
            .into_boxed_slice();
        let first = frames[0].plan.render_by;
        let edit = frames[CUT].plan.decision.presentation - u64::from(self.notice);
        let mut invalidated = 0;
        let mut peak_ready = 0;
        // Payloads are frame indices here. Limit actual live results, not
        // just their reported count. The index survives worker ownership.
        let mut pool = Pool::new(std::iter::repeat_n(0usize, usize::from(self.ahead) + 1));
        let mut workers: [Option<Lease<usize>>; 2] = [None, None];
        let mut credit = 0;
        for tick in edit.min(frames[0].plan.earliest)..=frames[FRAMES - 1].plan.render_by {
            pool.advance_to(tick);
            if tick == edit {
                invalidated = pool.invalidate_from(frames[CUT].plan.decision.presentation);
                for (i, frame) in frames.iter_mut().enumerate().skip(CUT) {
                    *frame = self.frame(i, true, tick)?;
                }
            }
            for job in workers.iter_mut().filter_map(Option::take) {
                assert!(pool.complete(job, true).is_ok());
            }
            if tick >= first {
                let index = usize::try_from(tick - first).unwrap();
                let frame = &mut frames[index];
                if let Some(&result) = pool.handoff(frame.plan) {
                    assert_eq!(result, index);
                    frame.finished = frame.started.map(|start| start + 1);
                }
            }
            peak_ready = peak_ready.max(pool.ready());
            let mut lanes = self.starts(tick.saturating_sub(first), &mut credit);
            // Increasing presentation order is earliest-deadline-first here.
            for (index, frame) in frames.iter_mut().enumerate() {
                if lanes == 0 {
                    break;
                }
                let plan = frame.plan;
                if plan.render_by <= tick || frame.started.is_some() {
                    continue;
                }
                let recorded = plan.production.timestamp + u64::from(self.arrival);
                if tick > plan.earliest.max(recorded) {
                    let mut job = pool
                        .start(plan, plan.production)
                        .map_err(|_| Refusal::Budget)?;
                    *job.pixels_mut() = index;
                    frame.started = Some(tick);
                    lanes -= 1;
                    workers[usize::from(lanes)] = Some(job);
                }
            }
        }
        let misses = frames.iter().filter(|f| f.finished.is_none()).count();
        Ok(Report {
            frames,
            invalidated,
            misses,
            peak_ready,
        })
    }
}
