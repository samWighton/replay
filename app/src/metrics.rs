//! Session-local measurements. No sample history, heap allocation or I/O.
#![forbid(unsafe_code)]
use replay_engine::residency::{SLOTS, WRITES};
use serde::Serialize;

#[derive(Clone, Copy)]
pub enum Gap {
    Input,
    WriteBuffer,
    Disk,
}

#[derive(Default, Clone, Copy, Debug, Serialize)]
pub struct InputHealth {
    attempted: u64,
    queued: u64,
    recorded: u64,
    newest_recorded: Option<u64>,
    input_gaps: u64,
    write_buffer_gaps: u64,
    disk_gaps: u64,
    last_gap: Option<u64>,
    consecutive_gaps: u64,
    longest_gap: u64,
}

impl InputHealth {
    pub fn gaps(&self) -> u64 {
        self.input_gaps + self.write_buffer_gaps + self.disk_gaps
    }
    pub fn check(&self, expected: u64, writing: usize) {
        assert_eq!(self.attempted, expected);
        assert_eq!(self.queued + self.gaps(), expected);
        assert_eq!(self.recorded + writing as u64, self.queued);
    }

    pub fn gap(&mut self, source: u64, cause: Gap) -> &'static str {
        assert_eq!(source, self.attempted);
        self.attempted += 1;
        self.last_gap = Some(source);
        self.consecutive_gaps += 1;
        self.longest_gap = self.longest_gap.max(self.consecutive_gaps);
        let (counter, kind) = match cause {
            Gap::Input => (&mut self.input_gaps, "input_gap"),
            Gap::WriteBuffer => (&mut self.write_buffer_gaps, "capture_gap"),
            Gap::Disk => (&mut self.disk_gaps, "disk_gap"),
        };
        *counter += 1;
        kind
    }

    pub fn queue(&mut self, source: u64) {
        assert_eq!(source, self.attempted);
        self.attempted += 1;
        self.queued += 1;
        self.consecutive_gaps = 0;
        assert_eq!(self.attempted, self.queued + self.gaps());
    }

    pub fn record(&mut self, source: u64) {
        assert!(source < self.attempted && self.recorded < self.queued);
        self.recorded += 1;
        self.newest_recorded = Some(self.newest_recorded.map_or(source, |n| n.max(source)));
    }
}
use std::time::Instant;

// Bucket upper bounds in microseconds, with finer steps near a 20 ms period.
const LIMITS: [u64; 24] = [
    25,
    50,
    100,
    200,
    300,
    500,
    750,
    1000,
    1500,
    2000,
    3000,
    4000,
    5000,
    7500,
    10_000,
    12_500,
    15_000,
    17_500,
    20_000,
    25_000,
    40_000,
    80_000,
    160_000,
    u64::MAX,
];

#[derive(Default)]
pub struct Timing {
    buckets: [u64; LIMITS.len()],
    samples: u64,
    maximum: u64,
}

#[derive(Debug, Serialize)]
struct Distribution {
    samples: u64,
    p50_le_us: Option<u64>,
    p99_le_us: Option<u64>,
    max_us: Option<u64>,
}

impl Timing {
    pub fn observe(&mut self, us: u64) {
        self.buckets[LIMITS.partition_point(|&bound| bound < us)] += 1;
        self.samples += 1;
        self.maximum = self.maximum.max(us);
    }
    pub fn elapsed(&mut self, start: Instant) -> u64 {
        let us = start
            .elapsed()
            .as_nanos()
            .div_ceil(1000)
            .try_into()
            .unwrap_or(u64::MAX);
        self.observe(us);
        us
    }
    fn percentile(&self, pct: u64) -> Option<u64> {
        if self.samples == 0 {
            return None;
        }
        let rank = (self.samples * pct).div_ceil(100);
        let mut count = 0;
        for (&bound, n) in LIMITS.iter().zip(self.buckets) {
            count += n;
            if count >= rank {
                return Some(bound.min(self.maximum));
            }
        }
        unreachable!("missing latency samples")
    }
    fn summary(&self) -> Distribution {
        Distribution {
            samples: self.samples,
            p50_le_us: self.percentile(50),
            p99_le_us: self.percentile(99),
            max_us: (self.samples > 0).then_some(self.maximum),
        }
    }
}

#[derive(Default)]
pub struct Metrics {
    pub control: ControlStats,
    started: [Option<Instant>; 2 * SLOTS],
    reads: Timing,
    writes: Timing,
    pub publish: Timing,
    pub offset: [Timing; 2],
    pub capture: Timing,
    inflight: usize,
    peak: usize,
    errors: u64,
    discarded: u64,
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct ControlStats {
    pub received: u64,
    pub rejected: u64,
    pub ignored: u64,
    pub unanswered: u64,
    pub full_turns: u64,
    pub max_turn_us: u64,
}

#[derive(Serialize)]
pub struct Summary {
    control: ControlStats,
    reads: Distribution,
    writes: Distribution,
    publish: Distribution,
    programme_offset: Distribution,
    preview_offset: Distribution,
    capture: Distribution,
    inflight: usize,
    peak_inflight: usize,
    errors: u64,
    discarded: u64,
    oldest_inflight_us: Option<u64>,
}

impl Metrics {
    pub fn start(&mut self, slot: usize) {
        assert!(self.started[slot].is_none(), "duplicate I/O ownership");
        self.started[slot] = Some(Instant::now());
        self.inflight += 1;
        self.peak = self.peak.max(self.inflight);
    }
    pub fn complete(&mut self, slot: usize, ok: bool, discarded: bool) -> u64 {
        let start = self.started[slot].take().expect("untracked completion");
        self.inflight -= 1;
        self.errors += u64::from(!ok);
        self.discarded += u64::from(discarded);
        let meter = if slot % SLOTS < WRITES {
            &mut self.writes
        } else {
            &mut self.reads
        };
        meter.elapsed(start)
    }
    pub fn check(&self, active: usize) {
        assert_eq!(
            self.inflight, active,
            "driver and scheduler disagree about outstanding I/O"
        );
    }
    pub fn tracking(&self, slot: usize) -> bool {
        self.started[slot].is_some()
    }
    pub fn summary(&self) -> Summary {
        Summary {
            control: self.control,
            reads: self.reads.summary(),
            writes: self.writes.summary(),
            capture: self.capture.summary(),
            publish: self.publish.summary(),
            programme_offset: self.offset[0].summary(),
            preview_offset: self.offset[1].summary(),
            inflight: self.inflight,
            peak_inflight: self.peak,
            errors: self.errors,
            discarded: self.discarded,
            oldest_inflight_us: self
                .started
                .iter()
                .flatten()
                .min()
                .map(|t| t.elapsed().as_micros().try_into().unwrap_or(u64::MAX)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_gaps_and_reordered_writes_keep_the_latest_source_time() {
        let mut h = InputHealth::default();
        h.queue(0);
        h.queue(1);
        h.record(1);
        h.gap(2, Gap::Input);
        h.gap(3, Gap::WriteBuffer);
        h.record(0);
        assert_eq!(h.newest_recorded, Some(1));
        assert_eq!(h.consecutive_gaps, 2);
        h.queue(4);
        assert_eq!(h.consecutive_gaps, 0);
        h.gap(5, Gap::Disk);
        assert_eq!((h.attempted, h.queued, h.recorded, h.gaps()), (6, 3, 2, 3));
        assert_eq!((h.longest_gap, h.last_gap), (2, Some(5)));
    }
    #[test]
    fn percentiles_cover_boundaries_and_outliers() {
        let mut t = Timing::default();
        assert!(t.summary().p99_le_us.is_none());
        for _ in 0..50 {
            t.observe(500)
        }
        for _ in 0..49 {
            t.observe(501)
        }
        t.observe(200_000);
        let d = t.summary();
        assert_eq!(d.p50_le_us, Some(500));
        assert_eq!(d.p99_le_us, Some(750));
        assert_eq!(d.max_us, Some(200_000));
        assert_eq!(t.percentile(100), d.max_us);
    }
    #[test]
    fn out_of_order_slots_in_both_partitions() {
        let mut m = Metrics::default();
        for slot in [0, SLOTS, WRITES + SLOTS] {
            m.start(slot)
        }
        m.complete(WRITES + SLOTS, true, true);
        m.complete(0, false, false);
        m.check(1);
        let view = m.summary();
        assert_eq!((view.reads.samples, view.writes.samples), (1, 1));
        assert_eq!((view.peak_inflight, view.errors, view.discarded), (3, 1, 1));
        assert!(view.oldest_inflight_us.is_some());
        m.complete(SLOTS, true, false);
        assert!(m.summary().oldest_inflight_us.is_none());
    }
}
