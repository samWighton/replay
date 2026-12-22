//! Deterministic, tick-stepped capacity model. No pictures or live endpoints.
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
    /// Maximum render starts in one tick.
    pub lanes: u8,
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
            lanes: 2,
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
            || !(1..=2).contains(&self.lanes)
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
        for tick in edit.min(frames[0].plan.earliest)..=frames[FRAMES - 1].plan.render_by {
            if tick == edit {
                for (i, frame) in frames.iter_mut().enumerate().skip(CUT) {
                    invalidated += usize::from(frame.started.is_some());
                    *frame = self.frame(i, true, tick)?;
                }
            }
            let mut ready = 0;
            let mut lanes = if [first + 35, first + 60]
                .into_iter()
                .any(|start| (start..start + u64::from(self.stall)).contains(&tick))
            {
                0
            } else {
                self.lanes
            };
            // Increasing presentation order is earliest-deadline-first here.
            for frame in &mut frames {
                let plan = frame.plan;
                if plan.render_by <= tick {
                    continue;
                }
                if frame.finished.is_some() {
                    ready += 1;
                    continue;
                }
                let recorded = plan.production.timestamp + u64::from(self.arrival);
                if lanes != 0 && tick > plan.earliest.max(recorded) {
                    frame.started = Some(tick);
                    frame.finished = Some(tick + 1);
                    lanes -= 1;
                }
            }
            peak_ready = peak_ready.max(ready);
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
