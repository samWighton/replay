//! Exercise production residency, substituting tick-stepped completions
//! for the Linux I/O ring. No file descriptors and no picture allocations.
use super::{A, ArrivalTrace, B, FRAMES, Outcome, Refusal};
use crate::{Grain, Plan};
use replay_residency::{READS, Requirement, Residency, WRITES};

struct Camera {
    recorded: Vec<Option<u64>>,
    next: usize,
    store: Residency,
    plan: Vec<Requirement>,
    pending: [Option<u64>; READS],
}

impl Camera {
    fn new(base: u16, trace: Option<&ArrivalTrace>, index: usize) -> Self {
        // The recorder accepts increasing timestamps. Later pictures wait
        // behind a delayed Grain on this Flow only. Gaps are already known.
        let mut last = 0;
        let recorded = (0..FRAMES)
            .map(|i| {
                let extra = trace.map_or(Some(0), |rows| rows[i][index])?;
                last = last.max(i as u64 + u64::from(base) + u64::from(extra));
                Some(last)
            })
            .collect();
        Self {
            recorded,
            next: 0,
            store: Residency::new(FRAMES + WRITES),
            plan: Vec::with_capacity(FRAMES),
            pending: [None; READS],
        }
    }

    fn advance(&mut self, tick: u64) {
        self.store.advance_to(tick);
        for (i, due) in self.pending.iter_mut().enumerate() {
            if *due == Some(tick) {
                self.store.complete(i + WRITES, true);
                *due = None;
            }
        }
    }

    fn dispatch(&mut self, tick: u64, latency: u8) -> bool {
        while let Some(request) = self.store.prefetch() {
            let due = tick + u64::from(latency);
            assert!(self.pending[request.buffer - WRITES].replace(due).is_none());
        }
        self.store.next_recorded_read().is_some()
    }
}

pub(super) struct Inputs {
    cameras: [Camera; 2],
    pub pressure_ticks: usize,
}

fn camera(grain: Grain) -> usize {
    assert!(grain.flow == A.production || grain.flow == B.production);
    usize::from(grain.flow == B.production)
}

impl Inputs {
    pub fn new(base: u16, trace: Option<&ArrivalTrace>) -> Self {
        Self {
            cameras: std::array::from_fn(|i| Camera::new(base, trace, i)),
            pressure_ticks: 0,
        }
    }

    pub fn recorded(&self, grain: Grain) -> Option<u64> {
        self.cameras[camera(grain)].recorded[usize::try_from(grain.timestamp).unwrap()]
    }

    pub fn advance(&mut self, tick: u64) {
        for c in &mut self.cameras {
            c.advance(tick);
            while let Some(&arrival) = c.recorded.get(c.next) {
                if arrival.is_some_and(|due| due > tick) {
                    break;
                }
                if arrival.is_some() {
                    let write = c.store.capture(c.next as u64).expect("bounded fixture");
                    c.store.complete(write.buffer, true);
                }
                c.next += 1;
            }
        }
    }

    pub fn ready(&self, grain: Grain) -> bool {
        self.cameras[camera(grain)]
            .store
            .ready(grain.timestamp)
            .is_some()
    }

    pub fn revise(&mut self, frames: &[Outcome], tick: u64) -> Result<(), Refusal> {
        self.replace(
            frames
                .iter()
                .filter(|f| !f.reused && f.started.is_none())
                .map(|f| f.plan),
            tick,
        )
    }

    fn replace(&mut self, plans: impl Iterator<Item = Plan>, tick: u64) -> Result<(), Refusal> {
        for c in &mut self.cameras {
            c.plan.clear();
        }
        for p in plans {
            if p.delivery >= tick {
                // Fixed service time: a late start cannot catch up.
                let mut demand = p.demand();
                demand.window.expiry = p.delivery + 1;
                self.cameras[camera(p.production)].plan.push(demand);
            }
        }
        let [a, b] = &mut self.cameras;
        Residency::replace_pair(&mut a.store, &a.plan, &mut b.store, &b.plan)
            .map_err(|_| Refusal::Budget)
    }

    pub fn dispatch(&mut self, tick: u64, latency: u8) {
        let [a, b] = &mut self.cameras;
        let blocked = a.dispatch(tick, latency) | b.dispatch(tick, latency);
        self.pressure_ticks += usize::from(blocked);
    }

    pub fn drain(&mut self, last: u64, latency: u8) {
        for c in &mut self.cameras {
            for tick in last + 1..=last + u64::from(latency) {
                c.advance(tick);
            }
            assert!(c.pending.iter().all(Option::is_none));
            c.store.assert_consistent();
        }
    }
}

/// Drive the same bounded two-camera rehearsal store with externally paced
/// worker starts. Input bytes remain owned by the calling fixture.
pub struct TraceInputs {
    inputs: Inputs,
    tick: Option<u64>,
}

impl TraceInputs {
    pub fn new(trace: &ArrivalTrace) -> Self {
        Self {
            inputs: Inputs::new(0, Some(trace)),
            tick: None,
        }
    }

    /// Complete last tick's reads, then capture arrivals on both Flows.
    pub fn advance(&mut self, tick: u64) -> Result<(), Refusal> {
        if tick >= u64::MAX - 1 || self.tick.is_some_and(|prev| prev + 1 != tick) {
            return Err(Refusal::Budget);
        }
        self.inputs.advance(tick);
        self.tick = Some(tick);
        Ok(())
    }

    pub fn ready(&self, grain: Grain) -> bool {
        (grain.flow == A.production || grain.flow == B.production)
            && grain.timestamp < FRAMES as u64
            && self.inputs.ready(grain)
    }

    pub fn recorded(&self, grain: Grain) -> Option<u64> {
        if ![A.production, B.production].contains(&grain.flow) || grain.timestamp >= FRAMES as u64 {
            return None;
        }
        self.inputs.recorded(grain)
    }

    /// At the end of each turn, drop consumed demands and submit one-tick
    /// reads for the current ordered plan, including any revised camera.
    pub fn submit(&mut self, plans: &[Plan], started: &[bool]) -> Result<(), Refusal> {
        let tick = self.tick.ok_or(Refusal::Budget)?;
        if plans.len() != FRAMES || started.len() != FRAMES {
            return Err(Refusal::Budget);
        }
        for (i, p) in plans.iter().enumerate() {
            if p.delivery == u64::MAX {
                return Err(Refusal::Budget);
            }
            if p.production.timestamp != i as u64
                || ![A.production, B.production].contains(&p.production.flow)
            {
                return Err(Refusal::Identity);
            }
        }
        self.inputs.replace(
            plans
                .iter()
                .zip(started)
                .filter_map(|(&p, &sent)| (!sent).then_some(p)),
            tick,
        )?;
        self.inputs.dispatch(tick, 1);
        Ok(())
    }

    pub fn pressure_ticks(&self) -> usize {
        self.inputs.pressure_ticks
    }
}
