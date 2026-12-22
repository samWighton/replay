//! Exercise production residency, substituting tick-stepped completions
//! for the Linux I/O ring. No file descriptors and no picture allocations.
use super::{A, B, FRAMES, Outcome, Refusal, Scenario};
use crate::Grain;
use replay_residency::{READS, Requirement, Residency, WRITES, Window};

struct Camera {
    store: Residency,
    plan: Vec<Requirement>,
    pending: [Option<u64>; READS],
}

impl Camera {
    fn new() -> Self {
        Self {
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
    next: u64,
    pub pressure_ticks: usize,
}

fn camera(grain: Grain) -> usize {
    assert!(grain.flow == A.production || grain.flow == B.production);
    usize::from(grain.flow == B.production)
}

impl Inputs {
    pub fn new() -> Self {
        Self {
            cameras: [Camera::new(), Camera::new()],
            next: 0,
            pressure_ticks: 0,
        }
    }

    pub fn advance(&mut self, tick: u64, scenario: Scenario) {
        for c in &mut self.cameras {
            c.advance(tick);
        }
        // Include all recorded history before the first simulated dispatch.
        while self.next < FRAMES as u64 && self.next + u64::from(scenario.arrival) <= tick {
            for c in &mut self.cameras {
                let write = c.store.capture(self.next).expect("bounded fixture");
                c.store.complete(write.buffer, true);
            }
            self.next += 1;
        }
    }

    pub fn ready(&self, grain: Grain) -> bool {
        self.cameras[camera(grain)]
            .store
            .ready(grain.timestamp)
            .is_some()
    }

    pub fn revise(&mut self, frames: &[Outcome], tick: u64) -> Result<(), Refusal> {
        for c in &mut self.cameras {
            c.plan.clear();
        }
        for frame in frames {
            let p = frame.plan;
            if frame.started.is_none() && p.expiry > tick {
                self.cameras[camera(p.production)].plan.push(Requirement {
                    source: p.production.timestamp,
                    window: Window {
                        earliest: p.earliest,
                        deadline: Some(p.delivery),
                        expiry: p.expiry,
                    },
                });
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
