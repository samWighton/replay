//! Deterministic, tick-stepped capacity model. No pictures or live endpoints.
use crate::renders::{Lease, Pool};
use crate::{Budget, Decision, Pair, Plan, Refusal};
mod inputs;
mod recipe;
use inputs::Inputs;

pub const FRAMES: usize = 200;
pub const CUT: usize = 100;
/// Additional HQ transport ticks per source timestamp, in A/B order.
/// None is a declared loss, not an instruction to wait indefinitely.
pub type ArrivalTrace = [[Option<u16>; 2]; FRAMES];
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
    GradedCut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scenario {
    pub delay_seconds: u8,
    /// Maximum completed pictures held ahead of the output handoff.
    pub ahead: u8,
    /// Aggregate render starts per second under backlog, not worker count.
    pub capacity_fps: u8,
    pub change: Change,
    /// First picture on the revised decision, zero based.
    pub at: usize,
    /// First unaffected picture after the edit; FRAMES keeps it to the end.
    pub end: usize,
    /// Notice before the affected presentation tick.
    pub notice: u8,
    /// Two worker interruptions starting 25 ticks apart.
    pub stall: u8,
    /// Fixed source-to-local-recording delay, independent of the proxy.
    pub arrival: u16,
    /// Fixed dispatch-to-completion latency in session ticks.
    pub read_ticks: u8,
    /// Elapsed ticks from accepting a picture to returning its result.
    pub render_ticks: u8,
    /// Independent immutable processor inputs retained in start order.
    pub reuse: u8,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            delay_seconds: 10,
            ahead: 20,
            capacity_fps: 100,
            change: Change::Angle,
            at: CUT,
            end: FRAMES,
            notice: 10,
            stall: 12,
            arrival: 50,
            read_ticks: 1,
            render_ticks: 1,
            reuse: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub plan: Plan,
    /// Modelled recording tick after per-Flow ordering, even beyond playout.
    pub recorded: Option<u64>,
    pub resident: Option<u64>,
    pub started: Option<u64>,
    pub finished: Option<u64>,
    /// Start and input of the discarded original, never the revised job.
    pub superseded: Option<(u64, crate::Grain)>,
    /// A processor-owned input matched the revised HQ Grain at edit time.
    pub reused: bool,
    /// Ticks with HQ resident but no remaining render start capacity.
    pub capacity_wait: u64,
    /// Ticks with capacity but no free private output buffer.
    pub pool_wait: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    Lost,
    LateArrival,
    Read,
    Render,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picture {
    Original,
    Revised(Change),
}

impl Outcome {
    /// First stage that failed its deadline, not a diagnosis of hardware.
    pub fn miss(&self) -> Option<Miss> {
        if self.finished.is_some() {
            return None;
        }
        Some(match self.recorded {
            None => Miss::Lost,
            Some(t) if t > self.plan.latest_dispatch => Miss::LateArrival,
            _ if self.resident.is_none() => Miss::Read,
            _ => Miss::Render,
        })
    }

    /// Resolve only a completed revised output of the two-Source fixture.
    pub fn revised_output(&self) -> Option<Change> {
        match self.picture()? {
            Picture::Original => None,
            Picture::Revised(change) => Some(change),
        }
    }

    /// Verify the paired Flows, timestamp, revision and deadline before
    /// resolving a fixture, including an unchanged return to A.
    pub fn picture(&self) -> Option<Picture> {
        let d = self.plan.decision;
        if self.finished? > self.plan.render_by {
            return None;
        }
        let (pair, picture) = match (d.revision, d.source, d.transform) {
            (0, source, 0) if source == A.source => (A, Picture::Original),
            (1, source, 0) if source == B.source => (B, Picture::Revised(Change::Angle)),
            (1, source, 1) if source == A.source => (A, Picture::Revised(Change::Grade)),
            (1, source, 1) if source == B.source => (B, Picture::Revised(Change::GradedCut)),
            _ => return None,
        };
        (self.plan.proxy.flow == pair.proxy
            && self.plan.proxy.timestamp == d.timestamp
            && self.plan.production.flow == pair.production
            && self.plan.production.timestamp == d.timestamp)
            .then_some(picture)
    }
}

#[derive(Debug)]
pub struct Report {
    pub frames: Box<[Outcome]>,
    pub invalidated: usize,
    pub misses: usize,
    pub peak_ready: usize,
    pub pressure_ticks: usize,
}

impl Scenario {
    pub fn minimum_notice(self) -> u8 {
        self.read_ticks
            .saturating_add(self.render_ticks)
            .saturating_add(1)
    }

    pub fn validate(self) -> Result<(), Refusal> {
        if !(10..=30).contains(&self.delay_seconds)
            || self.ahead > 50
            || !(1..=100).contains(&self.capacity_fps)
            || self.stall > 25
            || !(1..=16).contains(&self.read_ticks)
            || !(1..=16).contains(&self.render_ticks)
            || self.reuse > 16
            || self.at >= self.end
            || self.end > FRAMES
            || self.notice > 60
            || self.arrival > 1500
        {
            return Err(Refusal::Budget);
        }
        Ok(())
    }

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
            read: self.read_ticks.into(),
            process: self.render_ticks.into(),
            publish: 1,
            eager: self.ahead.into(),
        }
    }

    fn frame(
        self,
        index: usize,
        changed: bool,
        now: u64,
        inputs: &Inputs,
    ) -> Result<Outcome, Refusal> {
        let (pair, transform) = match (changed, self.change) {
            (false, _) => (A, 0),
            (true, Change::Angle) => (B, 0),
            (true, Change::Grade) => (A, 1),
            (true, Change::GradedCut) => (B, 1),
        };
        let timestamp = index as u64;
        let decision = Decision {
            source: pair.source,
            timestamp,
            presentation: timestamp + u64::from(self.delay_seconds) * 50,
            transform,
            revision: u64::from(changed),
        };
        let plan = self.budget().plan(now, pair, decision)?;
        Ok(Outcome {
            recorded: inputs.recorded(plan.production),
            plan,
            resident: None,
            started: None,
            finished: None,
            superseded: None,
            reused: false,
            capacity_wait: 0,
            pool_wait: 0,
        })
    }

    fn apply_edit(
        self,
        tick: u64,
        frames: &mut [Outcome],
        inputs: &Inputs,
        pool: &mut Pool<usize>,
    ) -> Result<usize, Refusal> {
        let start = frames[self.at].plan.decision.presentation;
        let invalidated = pool.invalidate(start..start + (self.end - self.at) as u64);
        let retained = recent_inputs(frames, self.reuse);
        for (i, frame) in frames.iter_mut().enumerate().take(self.end).skip(self.at) {
            let revised = self.frame(i, true, tick, inputs)?;
            *frame = Outcome {
                superseded: frame.started.map(|start| (start, frame.plan.production)),
                reused: retained.contains(&revised.plan.production),
                ..revised
            };
        }
        Ok(invalidated)
    }

    /// Starts take independent ownership so that
    /// read buffers can be released before the next dispatch.
    pub fn run(self) -> Result<Report, Refusal> {
        self.run_with(None)
    }

    pub fn run_with(self, trace: Option<&ArrivalTrace>) -> Result<Report, Refusal> {
        self.validate()?;
        if self.notice < self.minimum_notice() {
            return Err(Refusal::Late);
        }
        let mut inputs = Inputs::new(self.arrival, trace);
        let mut frames = (0..FRAMES)
            .map(|i| self.frame(i, false, 0, &inputs))
            .collect::<Result<Vec<_>, _>>()?
            .into_boxed_slice();
        let first = frames[0].plan.render_by;
        let edit = frames[self.at].plan.decision.presentation - u64::from(self.notice);
        let mut invalidated = 0;
        let mut peak_ready = 0;
        // Payloads are frame indices here. Limit actual live results, not
        // just their reported count. The index survives worker ownership.
        let latency = usize::from(self.render_ticks);
        let mut pool = Pool::new(std::iter::repeat_n(
            0usize,
            usize::from(self.ahead) + latency,
        ));
        let mut pipeline: Vec<[Option<Lease<usize>>; 2]> =
            (0..latency).map(|_| [None, None]).collect();
        let begin = edit.min(frames[0].plan.earliest);
        // Anchor the fractional service phase to session tick zero. An
        // earlier edit can start simulation sooner without moving capacity
        // between ticks or banking unused whole starts.
        let mut credit = u8::try_from(begin * u64::from(self.capacity_fps) % 50).unwrap();
        let last = frames[FRAMES - 1].plan.render_by;
        for tick in begin..=last {
            inputs.advance(tick);
            pool.advance_to(tick);
            if tick == edit {
                invalidated = self.apply_edit(tick, &mut frames, &inputs, &mut pool)?;
            }
            if tick == edit || tick == begin {
                inputs.revise(&frames, tick)?;
            }
            let workers = &mut pipeline[usize::try_from(tick).unwrap() % latency];
            for job in workers.iter_mut().filter_map(Option::take) {
                assert!(pool.complete(job, true).is_ok());
            }
            if tick >= first {
                let index = usize::try_from(tick - first).unwrap();
                let frame = &mut frames[index];
                if let Some(&result) = pool.handoff(frame.plan) {
                    assert_eq!(result, index);
                    frame.finished = frame
                        .started
                        .map(|start| start + u64::from(self.render_ticks));
                }
            }
            peak_ready = peak_ready.max(pool.ready());
            let lanes = self.starts(tick.saturating_sub(first), &mut credit);
            dispatch(
                tick,
                &mut frames,
                &mut inputs,
                &mut pool,
                &mut workers[..usize::from(lanes)],
            )?;
            inputs.dispatch(tick, self.read_ticks);
        }
        inputs.drain(last, self.read_ticks);
        let misses = frames.iter().filter(|f| f.finished.is_none()).count();
        Ok(Report {
            frames,
            invalidated,
            misses,
            peak_ready,
            pressure_ticks: inputs.pressure_ticks,
        })
    }
}

/// One edit per rehearsal. Reconstruct the processor FIFO at that boundary
/// from actual starts, including work outside the insert. Dispatch breaks
/// ties by frame index. Hits are pinned for the revised worker; no result
/// pixels or storage buffers are reused here.
fn recent_inputs(frames: &[Outcome], count: u8) -> Vec<crate::Grain> {
    if count == 0 {
        return Vec::new();
    }
    let mut starts: Vec<_> = frames
        .iter()
        .enumerate()
        .filter_map(|(i, f)| Some((f.started?, i)))
        .collect();
    starts.sort_unstable();
    starts
        .into_iter()
        .rev()
        .take(usize::from(count))
        .map(|(_, i)| frames[i].plan.production)
        .collect()
}

fn dispatch(
    tick: u64,
    frames: &mut [Outcome],
    inputs: &mut Inputs,
    pool: &mut Pool<usize>,
    workers: &mut [Option<Lease<usize>>],
) -> Result<(), Refusal> {
    let mut started = 0;
    for (index, frame) in frames.iter_mut().enumerate() {
        let plan = frame.plan;
        if plan.delivery < tick
            || frame.started.is_some()
            || !(frame.reused || inputs.ready(plan.production))
        {
            continue;
        }
        frame.resident.get_or_insert(tick);
        if let Some(worker) = workers.get_mut(started) {
            let mut job = match pool.start(plan, plan.production) {
                Ok(job) => job,
                Err(crate::renders::Blocked::Full) => {
                    frame.pool_wait += 1;
                    continue;
                }
                Err(_) => return Err(Refusal::Budget),
            };
            *job.pixels_mut() = index;
            frame.started = Some(tick);
            *worker = Some(job);
            started += 1;
        } else {
            frame.capacity_wait += 1;
        }
    }
    if started > 0 {
        inputs.revise(frames, tick)?;
    }
    Ok(())
}
