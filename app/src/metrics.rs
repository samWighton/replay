//! Session-local measurements. No heap allocation or I/O.
#![forbid(unsafe_code)]
pub use replay_app::continuity::{GapRuns, Runs};
use replay_app::schedule::Output;
use replay_engine::residency::{Delivery, MAX_FRAMES, MAX_READS, MAX_WRITES};
use serde::Serialize;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    Input,
    WriteBuffer,
    Disk,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct GapRun {
    start: u64,
    end: u64,
    cause: Gap,
}

#[derive(Default, Clone, Copy, Debug)]
struct RecentGaps([Option<GapRun>; 8]);

impl RecentGaps {
    fn push(&mut self, source: u64, cause: Gap) -> bool {
        if let Some(last) = &mut self.0[0] {
            assert!(last.end <= source);
            if last.end == source && last.cause == cause {
                last.end += 1;
                return false;
            }
        }
        let displaced = self.0.last().unwrap().is_some();
        self.0.rotate_right(1);
        self.0[0] = Some(GapRun {
            start: source,
            end: source + 1,
            cause,
        });
        displaced
    }
}

impl Serialize for RecentGaps {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().flatten())
    }
}

/// Two bits per capture attempt, including successful queueing. A delayed
/// bus can need far more than eight runs if causes alternate every tick.
#[derive(Clone, Copy, Debug)]
struct CaptureHistory([u8; MAX_FRAMES.div_ceil(4)]);

impl Default for CaptureHistory {
    fn default() -> Self {
        Self([0; MAX_FRAMES.div_ceil(4)])
    }
}

impl CaptureHistory {
    fn position(source: u64) -> (usize, usize) {
        let slot = usize::try_from(source % MAX_FRAMES as u64).expect("bounded slot");
        (slot / 4, 2 * (slot % 4))
    }

    fn set(&mut self, source: u64, cause: Option<Gap>) {
        let (byte, shift) = Self::position(source);
        let code = match cause {
            None => 0,
            Some(Gap::Input) => 1,
            Some(Gap::WriteBuffer) => 2,
            Some(Gap::Disk) => 3,
        };
        self.0[byte] = (self.0[byte] & !(3 << shift)) | (code << shift);
    }

    fn get(&self, source: u64) -> Option<Gap> {
        let (byte, shift) = Self::position(source);
        match (self.0[byte] >> shift) & 3 {
            1 => Some(Gap::Input),
            2 => Some(Gap::WriteBuffer),
            3 => Some(Gap::Disk),
            _ => None,
        }
    }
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
    recent_gaps: RecentGaps,
    #[serde(skip)]
    history: CaptureHistory,
    omitted_gap_runs: u64,
    #[serde(flatten, with = "GapRuns")]
    runs: Runs,
}

impl std::fmt::Display for InputHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "recorded={}/{} unconfirmed={} gaps={} (input={} write_buffer={} disk={})",
            self.recorded,
            self.attempted,
            self.queued - self.recorded,
            self.gaps(),
            self.input_gaps,
            self.write_buffer_gaps,
            self.disk_gaps
        )
    }
}

impl InputHealth {
    /// Only the newest run belongs in the frequent desk snapshot. A zero
    /// streak distinguishes a historical gap from an ongoing one.
    pub fn capture_summary(&self) -> CaptureSummary {
        CaptureSummary {
            recorded: self.recorded,
            newest_recorded: self.newest_recorded,
            gaps: self.gaps(),
            runs: self.runs,
            last_run: self.recent_gaps.0[0],
        }
    }

    pub fn gap_at(&self, source: u64) -> Option<Gap> {
        if source >= self.attempted {
            return None;
        }
        if self.attempted - source <= MAX_FRAMES as u64 {
            return self.history.get(source);
        }
        // Long or sparse runs can outlive the per-tick ring.
        self.recent_gaps
            .0
            .iter()
            .flatten()
            .find(|run| (run.start..run.end).contains(&source))
            .map(|run| run.cause)
    }

    pub fn gaps(&self) -> u64 {
        self.input_gaps + self.write_buffer_gaps + self.disk_gaps
    }

    /// First known hole still ahead on the delayed camera feed. The delay
    /// fits in CaptureHistory, even when the short cause list overflows.
    pub fn upcoming_gap(&self, next: u64, delay: usize) -> Option<[u64; 2]> {
        let first = next.saturating_sub(delay as u64);
        if delay == 0 || self.last_gap? < first {
            return None;
        }
        let mut pending = first..self.attempted;
        let start = pending.find(|&t| self.history.get(t).is_some())?;
        let end = pending
            .find(|&t| self.history.get(t).is_none())
            .unwrap_or(self.attempted);
        Some([start, end])
    }
    pub fn check(&self, expected: u64, writing: usize) {
        assert_eq!(self.attempted, expected);
        assert_eq!(self.queued + self.gaps(), expected);
        assert_eq!(self.recorded + writing as u64, self.queued);
    }

    pub fn gap(&mut self, source: u64, cause: Gap) -> &'static str {
        assert_eq!(source, self.attempted);
        self.history.set(source, Some(cause));
        self.attempted += 1;
        self.last_gap = Some(source);
        self.omitted_gap_runs += u64::from(self.recent_gaps.push(source, cause));
        self.runs.observe(source, true);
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
        self.history.set(source, None);
        self.attempted += 1;
        self.queued += 1;
        self.runs.observe(source, false);
        assert_eq!(self.attempted, self.queued + self.gaps());
    }

    pub fn record(&mut self, source: u64) {
        assert!(source < self.attempted && self.recorded < self.queued);
        self.recorded += 1;
        self.newest_recorded = Some(self.newest_recorded.map_or(source, |n| n.max(source)));
    }
}

#[derive(Serialize)]
pub struct CaptureSummary {
    recorded: u64,
    newest_recorded: Option<u64>,
    gaps: u64,
    #[serde(flatten, with = "GapRuns")]
    runs: Runs,
    last_run: Option<GapRun>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissReason {
    NotRecorded,
    WritePending,
    NotDispatched,
    ReadPoolFull,
    ReadPending,
    Retiring,
    Withheld,
    ReadFailed,
}

impl MissReason {
    pub fn diagnose(
        storage: &replay_engine::residency::Residency,
        source: u64,
        withheld: bool,
    ) -> Self {
        match storage.delivery(source) {
            Delivery::Missing => Self::NotRecorded,
            Delivery::Writing => Self::WritePending,
            Delivery::Recorded if storage.read_blocked(source) => Self::ReadPoolFull,
            Delivery::Recorded => Self::NotDispatched,
            Delivery::Reading => Self::ReadPending,
            Delivery::Retiring => Self::Retiring,
            Delivery::Failed if withheld => Self::Withheld,
            Delivery::Failed => Self::ReadFailed,
            Delivery::Ready => unreachable!("ready frame reported as missed"),
        }
    }
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct MissCounts {
    not_recorded: u64,
    write_pending: u64,
    not_dispatched: u64,
    read_pool_full: u64,
    read_pending: u64,
    retiring: u64,
    withheld: u64,
    read_failed: u64,
}

impl MissCounts {
    pub fn record(&mut self, reason: MissReason) {
        let counter = match reason {
            MissReason::NotRecorded => &mut self.not_recorded,
            MissReason::WritePending => &mut self.write_pending,
            MissReason::NotDispatched => &mut self.not_dispatched,
            MissReason::ReadPoolFull => &mut self.read_pool_full,
            MissReason::ReadPending => &mut self.read_pending,
            MissReason::Retiring => &mut self.retiring,
            MissReason::Withheld => &mut self.withheld,
            MissReason::ReadFailed => &mut self.read_failed,
        };
        *counter += 1;
    }
}

#[derive(Clone, Copy, Serialize)]
struct Miss {
    tick: u64,
    camera: usize,
    source: u64,
    reason: MissReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture_gap: Option<Gap>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PublishedPicture {
    Black,
    Present { camera: usize, source: u64 },
    Miss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Base,
    Insert,
    Return,
}

#[derive(Clone, Copy, Serialize)]
struct Publication {
    tick: u64,
    late: bool,
    #[serde(flatten)]
    picture: PublishedPicture,
}

#[derive(Serialize)]
pub struct BusReport {
    latest: Option<Publication>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_return: Option<Publication>,
    misses: u64,
    reasons: MissCounts,
    #[serde(flatten)]
    runs: Runs,
    last_miss: Option<Miss>,
    late: u64,
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct CameraOutput {
    pub present: u64,
    pub miss: u64,
    pub input_gap: u64,
    pub write_buffer_gap: u64,
    pub disk_gap: u64,
    pub unknown_gap: u64,
}

impl CameraOutput {
    pub fn observe(&mut self, reason: MissReason, gap: Option<Gap>) {
        self.miss += 1;
        if reason != MissReason::NotRecorded {
            assert!(gap.is_none());
            return;
        }
        match gap {
            Some(Gap::Input) => self.input_gap += 1,
            Some(Gap::WriteBuffer) => self.write_buffer_gap += 1,
            Some(Gap::Disk) => self.disk_gap += 1,
            None => self.unknown_gap += 1,
        }
    }
}

#[derive(Serialize)]
struct OutputSummary {
    // Preserve the original public array without maintaining duplicate counters.
    pictures: [u64; 2],
    #[serde(flatten)]
    health: OutputHealth,
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct OutputHealth {
    #[serde(skip)]
    latest: Option<Publication>,
    #[serde(skip)]
    inserted: bool,
    #[serde(skip)]
    last_return: Option<Publication>,
    cameras: [CameraOutput; 2],
    black: u64,
    pub misses: u64,
    pub late: u64,
    reasons: MissCounts,
    last_miss: Option<Miss>,
    #[serde(flatten)]
    runs: Runs,
}

impl OutputHealth {
    pub fn published(&self, at: u64, camera: usize, source: u64) -> bool {
        matches!(self.latest, Some(Publication {
            tick, picture: PublishedPicture::Present { camera: c, source: n }, ..
        }) if (tick, c, n) == (at, camera, source))
    }

    pub fn report(&self) -> BusReport {
        BusReport {
            latest: self.latest,
            last_return: self.last_return,
            misses: self.misses,
            reasons: self.reasons,
            runs: self.runs,
            last_miss: self.last_miss,
            late: self.late,
        }
    }

    fn summary(self) -> OutputSummary {
        OutputSummary {
            pictures: self.cameras.map(|camera| camera.present),
            health: self,
        }
    }

    /// Record the exact first publication after a contiguous insert block.
    /// Keep it across later feed samples until another block starts.
    pub fn origin(&mut self, inserted: bool) -> Origin {
        let origin = if inserted {
            self.last_return = None;
            Origin::Insert
        } else if self.inserted {
            self.last_return = self.latest;
            Origin::Return
        } else {
            Origin::Base
        };
        self.inserted = inserted;
        origin
    }

    pub fn publish(
        &mut self,
        tick: u64,
        camera: usize,
        output: Output,
        late: bool,
        diagnose: impl FnOnce(u64) -> (MissReason, Option<Gap>),
    ) -> Option<MissReason> {
        assert_eq!(
            self.cameras[0].present + self.cameras[1].present + self.black + self.misses,
            tick
        );
        assert_eq!(self.cameras[0].miss + self.cameras[1].miss, self.misses);
        self.late += u64::from(late);
        self.runs
            .observe(tick, matches!(output, Output::Miss { .. }));
        self.latest = Some(Publication {
            tick,
            late,
            picture: match output {
                Output::Black => PublishedPicture::Black,
                Output::Frame { source, .. } => PublishedPicture::Present { camera, source },
                Output::Miss { .. } => PublishedPicture::Miss,
            },
        });
        match output {
            Output::Black => self.black += 1,
            Output::Frame { .. } => self.cameras[camera].present += 1,
            Output::Miss { source } => {
                self.misses += 1;
                let (reason, capture_gap) = diagnose(source);
                assert!(capture_gap.is_none() || reason == MissReason::NotRecorded);
                self.reasons.record(reason);
                self.cameras[camera].observe(reason, capture_gap);
                self.last_miss = Some(Miss {
                    tick,
                    camera,
                    source,
                    reason,
                    capture_gap,
                });
                return Some(reason);
            }
        }
        None
    }
}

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

impl Serialize for Timing {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.summary().serialize(serializer)
    }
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
    previous_poll: Option<Instant>,
    slow: [Slow; 2],
    pub outputs: [OutputHealth; 2],
    pub control: ControlStats,
    started: [[Option<(Instant, bool)>; MAX_WRITES + MAX_READS]; 2],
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
struct Slow {
    count: u64,
    peak_us: u64,
    prior_poll_us: u64,
}

#[derive(Default, Serialize)]
struct Direction {
    pending: usize,
    oldest_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    slow: Option<Slow>,
}

#[derive(Serialize)]
pub struct IoTiming {
    reads: Direction,
    writes: Direction,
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
    programme: OutputSummary,
    preview: OutputSummary,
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
    pub fn io_timing(&self) -> Option<IoTiming> {
        if self.inflight == 0 && self.slow.iter().all(|s| s.count == 0) {
            return None;
        }
        let now = Instant::now();
        let mut directions = self.slow.map(|slow| Direction {
            slow: (slow.count > 0).then_some(slow),
            ..Default::default()
        });
        for &(start, write) in self.started.as_flattened().iter().flatten() {
            let d = &mut directions[usize::from(write)];
            let age = now
                .saturating_duration_since(start)
                .as_micros()
                .try_into()
                .unwrap_or(u64::MAX);
            d.pending += 1;
            d.oldest_us = d.oldest_us.max(Some(age));
        }
        let [reads, writes] = directions;
        Some(IoTiming { reads, writes })
    }
    pub fn start(&mut self, slot: usize, write: bool) {
        let item = &mut self.started.as_flattened_mut()[slot];
        assert!(item.is_none(), "duplicate I/O ownership");
        *item = Some((Instant::now(), write));
        self.inflight += 1;
        self.peak = self.peak.max(self.inflight);
    }
    pub fn polled(&mut self, at: Instant) {
        self.previous_poll = Some(at);
    }

    pub fn complete(&mut self, slot: usize, ok: bool, discarded: bool) -> (u64, Option<u64>) {
        let (start, write) = self.started.as_flattened_mut()[slot]
            .take()
            .expect("untracked completion");
        self.inflight -= 1;
        self.errors += u64::from(!ok);
        self.discarded += u64::from(discarded);
        let meter = if write {
            &mut self.writes
        } else {
            &mut self.reads
        };
        let elapsed = meter.elapsed(start);
        // Only enlarge rows for long operations. Zero means the last
        // successful poll began before we took ownership of this slot.
        let prior = (elapsed >= 20_000).then(|| {
            self.previous_poll.map_or(0, |poll| {
                u64::try_from(poll.saturating_duration_since(start).as_micros()).unwrap_or(u64::MAX)
            })
        });
        if let Some(prior_poll_us) = prior {
            let slow = &mut self.slow[usize::from(write)];
            slow.count += 1;
            if elapsed > slow.peak_us {
                slow.peak_us = elapsed;
                slow.prior_poll_us = prior_poll_us;
            }
        }
        (elapsed, prior)
    }
    pub fn check(&self, active: usize) {
        assert_eq!(
            self.inflight, active,
            "driver and scheduler disagree about outstanding I/O"
        );
    }
    pub fn tracking(&self, slot: usize) -> bool {
        self.started.as_flattened()[slot].is_some()
    }
    pub fn summary(&self) -> Summary {
        Summary {
            programme: self.outputs[0].summary(),
            preview: self.outputs[1].summary(),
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
                .as_flattened()
                .iter()
                .flatten()
                .map(|(t, _)| t)
                .min()
                .map(|t| t.elapsed().as_micros().try_into().unwrap_or(u64::MAX)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_inserts_share_one_return_even_when_the_first_feed_picture_is_missing() {
        let mut output = OutputHealth::default();
        for (tick, inserted) in [false, true, true, false, false, true, false]
            .into_iter()
            .enumerate()
        {
            let t = tick as u64;
            let picture = if tick == 3 {
                Output::Miss { source: t }
            } else {
                Output::Frame {
                    source: t,
                    buffer: 0,
                }
            };
            output.publish(t, 1, picture, tick == 6, |_| (MissReason::ReadFailed, None));
            let origin = output.origin(inserted);
            assert_eq!(
                origin,
                match tick {
                    0 | 4 => Origin::Base,
                    3 | 6 => Origin::Return,
                    _ => Origin::Insert,
                }
            );
            let report = serde_json::to_value(output.report()).unwrap();
            match tick {
                3 | 4 => assert_eq!(
                    report["last_return"],
                    serde_json::json!({"tick":3,"late":false,"kind":"miss"})
                ),
                6 => assert_eq!(
                    report["last_return"],
                    serde_json::json!({"tick":6,"late":true,"kind":"present","camera":1,"source":6})
                ),
                _ => assert!(report.get("last_return").is_none()),
            }
        }
    }
    #[test]
    fn repeated_missing_grain_counts_presentations_and_keeps_failure_cause() {
        let mut h = OutputHealth::default();
        for tick in 0..2 {
            let reason = h.publish(tick, 0, Output::Miss { source: 12 }, tick == 1, |_| {
                (MissReason::ReadFailed, None)
            });
            assert_eq!(reason, Some(MissReason::ReadFailed));
        }
        h.publish(2, 0, Output::Black, false, |_| unreachable!());
        let black = serde_json::to_value(h.report()).unwrap();
        assert_eq!(
            black["latest"],
            serde_json::json!({"tick":2,"late":false,"kind":"black"})
        );
        assert_eq!(black["consecutive_misses"], 0);
        assert_eq!(black["last_miss"]["tick"], 1);
        h.publish(3, 1, Output::Miss { source: 14 }, false, |_| {
            (MissReason::Withheld, None)
        });
        assert_eq!((h.misses, h.black, h.late), (3, 1, 1));
        assert_eq!((h.runs.longest, h.runs.current), (2, 1));
        assert_eq!(h.runs.last_range, Some([3, 4]));
        assert_eq!(h.runs.longest_range, Some([0, 2]));
        assert_eq!(h.runs.count, 2);
        assert_eq!((h.reasons.read_failed, h.reasons.withheld), (2, 1));
        assert_eq!((h.cameras[0].miss, h.cameras[1].miss), (2, 1));
        assert_eq!(h.cameras[0].unknown_gap, 0);
        h.publish(4, 0, Output::Miss { source: 1 }, false, |_| {
            (MissReason::NotRecorded, Some(Gap::Disk))
        });
        let report = serde_json::to_value(h.report()).unwrap();
        assert_eq!(report["last_miss_range"], serde_json::json!([3, 5]));
        assert_eq!(report["longest_miss_range"], serde_json::json!([0, 2]));
        assert_eq!(report["miss_runs"], 2);
    }
    #[test]
    fn miss_retains_exact_gap_cause_after_input_history_rolls_over() {
        let mut input = InputHealth::default();
        input.queue(0);
        input.gap(1, Gap::Input);
        input.gap(2, Gap::Input);
        input.gap(3, Gap::Disk);
        assert_eq!(input.gap_at(0), None);
        assert_eq!(input.gap_at(1), Some(Gap::Input));
        assert_eq!(input.gap_at(3), Some(Gap::Disk));
        assert_eq!(input.gap_at(4), None);
        let mut output = OutputHealth::default();
        output.publish(0, 1, Output::Miss { source: 2 }, false, |n| {
            (MissReason::NotRecorded, input.gap_at(n))
        });
        for n in 4..MAX_FRAMES as u64 + 3 {
            input.gap(n, if n % 2 == 0 { Gap::Input } else { Gap::Disk });
        }
        assert_eq!(input.gap_at(2), None);
        let miss = serde_json::to_value(output.last_miss).unwrap();
        assert_eq!(miss["capture_gap"], "input");
        assert_eq!(miss["reason"], "not_recorded");
        output.publish(1, 1, Output::Miss { source: 2 }, false, |n| {
            (MissReason::NotRecorded, input.gap_at(n))
        });
        output.publish(
            2,
            0,
            Output::Frame {
                buffer: 4,
                source: 0,
            },
            false,
            |_| unreachable!(),
        );
        let report = serde_json::to_value(output.summary()).unwrap();
        let recovered = serde_json::to_value(output.report()).unwrap();
        assert_eq!(
            recovered["latest"],
            serde_json::json!({"tick":2,"kind":"present","camera":0,"source":0,"late":false})
        );
        assert_eq!(recovered["last_miss"], report["last_miss"]);
        assert_eq!(report["pictures"], serde_json::json!([1, 0]));
        assert_eq!(report["cameras"][0]["present"], 1);
        assert_eq!(report["cameras"][1]["input_gap"], 1);
        assert_eq!(report["cameras"][1]["unknown_gap"], 1);
        assert_eq!(report["misses"], 2);
        assert!(
            serde_json::to_value(output.last_miss)
                .unwrap()
                .get("capture_gap")
                .is_none()
        );
    }

    #[test]
    fn delayed_feed_keeps_alternating_causes_without_aliasing_wrapped_slots() {
        let mut h = InputHealth::default();
        let capacity = MAX_FRAMES as u64;
        for n in 0..capacity {
            h.gap(
                n,
                [Gap::Input, Gap::Disk, Gap::WriteBuffer][usize::try_from(n % 3).unwrap()],
            );
        }
        assert_eq!(h.gap_at(0), Some(Gap::Input));
        assert_eq!(h.gap_at(capacity), None);
        h.queue(capacity);
        h.gap(capacity + 1, Gap::Input);
        assert_eq!(h.gap_at(0), None);
        assert_eq!(h.gap_at(1), None);
        assert_eq!(h.gap_at(2), Some(Gap::WriteBuffer));
        assert_eq!(h.gap_at(capacity), None);
        assert_eq!(h.gap_at(capacity + 1), Some(Gap::Input));
        let summary = serde_json::to_value(h).unwrap();
        assert_eq!(summary["recent_gaps"].as_array().unwrap().len(), 8);
        assert!(summary.get("history").is_none());
        let mut sparse = InputHealth::default();
        sparse.gap(0, Gap::Disk);
        for n in 1..=capacity {
            sparse.queue(n);
        }
        assert_eq!(sparse.gap_at(0), Some(Gap::Disk));
    }

    #[test]
    fn feed_warning_uses_oldest_pending_gap_even_after_history_wrap() {
        let mut h = InputHealth::default();
        for tick in 0..2000 {
            match tick {
                609 | 610 => {
                    h.gap(tick, Gap::WriteBuffer);
                }
                611 => {
                    h.gap(tick, Gap::Input);
                }
                800..=900 if tick % 2 == 0 => {
                    h.gap(tick, Gap::Disk);
                }
                _ => h.queue(tick),
            }
        }
        assert_eq!(h.upcoming_gap(2000, 1500), Some([609, 612]));
        assert_eq!(h.upcoming_gap(2000, 1390), Some([610, 612]));
        assert_eq!(h.upcoming_gap(2000, 1388), Some([800, 801]));
        assert_eq!(h.upcoming_gap(2000, 1000), None);
        assert_eq!(h.upcoming_gap(2000, 0), None);
    }

    #[test]
    fn gap_history_splits_on_recovery_or_cause_and_counts_displaced_runs() {
        let mut h = InputHealth::default();
        for tick in 0..8 {
            h.gap(tick, if tick % 2 == 0 { Gap::Disk } else { Gap::Input });
        }
        h.gap(8, Gap::Input);
        assert_eq!(h.omitted_gap_runs, 0);
        h.queue(9);
        h.gap(10, Gap::Input);
        h.gap(11, Gap::WriteBuffer);
        h.gap(12, Gap::WriteBuffer);
        h.record(9);
        h.check(13, 0);
        let status = serde_json::to_value(h).unwrap();
        let runs = status["recent_gaps"].as_array().unwrap();
        assert_eq!(runs.len(), 8);
        assert_eq!(
            runs[0],
            serde_json::json!({"start":11,"end":13,"cause":"write_buffer"})
        );
        assert_eq!(
            runs[1],
            serde_json::json!({"start":10,"end":11,"cause":"input"})
        );
        assert_eq!(
            runs[2],
            serde_json::json!({"start":7,"end":9,"cause":"input"})
        );
        assert_eq!(
            runs[7],
            serde_json::json!({"start":2,"end":3,"cause":"disk"})
        );
        assert_eq!(status["omitted_gap_runs"], 2);
        assert_eq!((h.gaps(), h.runs.longest, h.runs.current), (12, 9, 3));
        assert_eq!(status["gap_runs"], 2);
        assert_eq!(status["last_gap_range"], serde_json::json!([10, 13]));
        assert_eq!(status["longest_gap_range"], serde_json::json!([0, 9]));
    }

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
        assert_eq!(h.runs.current, 2);
        h.queue(4);
        assert_eq!(h.runs.current, 0);
        h.gap(5, Gap::Disk);
        assert_eq!((h.attempted, h.queued, h.recorded, h.gaps()), (6, 3, 2, 3));
        assert_eq!(
            h.to_string(),
            "recorded=2/6 unconfirmed=1 gaps=3 (input=1 write_buffer=1 disk=1)"
        );
        assert_eq!((h.runs.longest, h.last_gap), (2, Some(5)));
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
    fn slow_completions_share_the_previous_poll_but_not_their_start() {
        use std::time::Duration;
        let mut m = Metrics::default();
        let now = Instant::now();
        for (slot, ms) in [80, 30].into_iter().enumerate() {
            m.start(slot, true);
            m.started[0][slot].as_mut().unwrap().0 =
                now.checked_sub(Duration::from_millis(ms)).unwrap();
        }
        m.polled(now.checked_sub(Duration::from_millis(35)).unwrap());
        let view = m.io_timing().unwrap();
        assert_eq!(view.writes.pending, 2);
        assert!(view.writes.oldest_us.unwrap() >= 80_000);
        assert!(view.reads.oldest_us.is_none());
        assert_eq!(m.complete(1, true, false).1, Some(0));
        assert_eq!(m.complete(0, true, false).1, Some(45_000));
        let view = m.io_timing().unwrap();
        assert_eq!(view.writes.pending, 0);
        assert!(view.writes.oldest_us.is_none());
        let slow = view.writes.slow.unwrap();
        assert_eq!((slow.count, slow.prior_poll_us), (2, 45_000));
        assert!(slow.peak_us >= 80_000);
    }

    #[test]
    fn out_of_order_slots_in_both_partitions() {
        use replay_engine::residency::{SLOTS, WRITES};
        let mut m = Metrics::default();
        for slot in [0, SLOTS, WRITES + SLOTS] {
            m.start(slot, slot < SLOTS + WRITES)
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
