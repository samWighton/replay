//! Read the two retained segments after playout has stopped.
mod arrivals;
mod cue;
use crate::metrics::{CameraOutput, Gap, MissCounts, MissReason, Origin, Runs};
use crate::telemetry::{ROW_BYTES, SEGMENT_BYTES, SEGMENTS};
use anyhow::{Context, Result, ensure};
pub use arrivals::arrivals;
pub use cue::cue;
#[cfg(all(test, feature = "bridge"))]
pub(crate) use cue::verify_drill;
use rustix::fs::{Mode, OFlags, openat};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

#[derive(serde::Deserialize)]
struct Header {
    epoch: u64,
    seq: u64,
}

struct Segment {
    bytes: Vec<u8>,
    first: Option<u64>,
    last: Option<u64>,
    partial_tail: bool,
}

fn read_segment(dir: &File, name: &str, epoch: &mut Option<u64>) -> Result<Segment> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = File::from(openat(dir, name, flags, Mode::empty())?);
    ensure!(file.metadata()?.is_file(), "expected a regular file");
    let mut bytes = Vec::new();
    file.take(SEGMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= SEGMENT_BYTES, "oversized telemetry segment");
    let mut first = None;
    let mut last = None;
    let mut complete = 0;
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        ensure!(line.len() <= ROW_BYTES, "oversized telemetry row");
        if !line.ends_with(b"\n") {
            eprintln!("{name}: skipping incomplete final row");
            break;
        }
        let row: Header = serde_json::from_slice(line)?;
        ensure!(
            *epoch.get_or_insert(row.epoch) == row.epoch,
            "session epoch mismatch"
        );
        ensure!(last.is_none_or(|n| n < row.seq), "unordered telemetry");
        first.get_or_insert(row.seq);
        last = Some(row.seq);
        complete += line.len();
    }
    let partial_tail = complete != bytes.len();
    bytes.truncate(complete);
    Ok(Segment {
        bytes,
        first,
        last,
        partial_tail,
    })
}

fn snapshot(path: &Path, expected: Option<u64>) -> Result<[Segment; 2]> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = File::from(rustix::fs::open(path, flags, Mode::empty())?);
    dir.try_lock_shared()
        .context("stop Replay before reading events")?;
    let mut epoch = None;
    let mut read = |name| read_segment(&dir, name, &mut epoch).context(name);
    let mut segments = [read(SEGMENTS[0])?, read(SEGMENTS[1])?];
    if let Some(expected) = expected {
        let actual = epoch.context("no complete telemetry row to verify session epoch")?;
        ensure!(actual == expected, "session epoch mismatch");
    }
    segments.sort_unstable_by_key(|s| s.first);
    if let (Some(last), Some(first)) = (segments[0].last, segments[1].first) {
        ensure!(last < first, "overlapping telemetry segments");
    }
    Ok(segments)
}

pub fn export(path: &Path) -> Result<()> {
    let segments = snapshot(path, crate::control::expected_epoch()?)?;
    // Do not hold the session lock while writing to a slow pipe.
    let mut out = io::stdout().lock();
    for segment in segments {
        out.write_all(&segment.bytes)?;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct Record<'a> {
    cue: Option<crate::control::CueTrace>,
    tick: Option<u64>,
    finish: Option<u64>,
    epoch: u64,
    seq: u64,
    dropped: u64,
    kind: &'a str,
    origin: Option<Origin>,
    offset_us: Option<u64>,
    io_us: Option<u64>,
    prior_poll_us: Option<u64>,
    camera: Option<usize>,
    source: Option<u64>,
    evicted_source: Option<u64>,
    bus: Option<&'a str>,
    reason: Option<MissReason>,
    capture_gap: Option<Gap>,
    due: u64,
    detail: Option<i64>,
}

#[derive(serde::Serialize)]
struct StorageError {
    seq: u64,
    source: u64,
    code: i64,
}

impl StorageError {
    fn from_row(row: &Record<'_>) -> Result<Self> {
        let code = row.detail.context("missing storage error code")?;
        ensure!(
            code == -1 || (1..=i64::from(i32::MAX)).contains(&code),
            "invalid storage error code"
        );
        Ok(Self {
            seq: row.seq,
            source: row.source.context("missing storage error source")?,
            code,
        })
    }
}

#[derive(serde::Serialize)]
struct Slowest {
    seq: u64,
    source: u64,
    kind: &'static str,
    io_us: u64,
    prior_poll_us: Option<u64>,
}

#[derive(Default, serde::Serialize)]
struct CompletionTimes {
    #[serde(flatten)]
    timing: crate::metrics::Timing,
    at_least_20ms: u64,
    slowest: Option<Slowest>,
}

impl CompletionTimes {
    fn observe(&mut self, row: &Record<'_>, kind: &'static str) -> Result<()> {
        // A retained completion is useful even if its submission rotated out.
        let Some(io_us) = row.io_us else {
            ensure!(
                row.prior_poll_us.is_none(),
                "poll evidence without I/O time"
            );
            return Ok(());
        };
        ensure!(
            row.prior_poll_us.is_none_or(|p| p <= io_us),
            "poll age exceeds I/O time"
        );
        self.timing.observe(io_us);
        self.at_least_20ms += u64::from(io_us >= 20_000);
        if self.slowest.as_ref().is_none_or(|s| io_us > s.io_us) {
            self.slowest = Some(Slowest {
                seq: row.seq,
                source: row.source.context("missing completion source")?,
                kind,
                io_us,
                prior_poll_us: row.prior_poll_us,
            });
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize)]
struct Reads {
    latency: CompletionTimes,
    queued: u64,
    withheld: u64,
    ready: u64,
    discarded: u64,
    errors: u64,
    first_error: Option<StorageError>,
}

impl Reads {
    fn observe(reads: &mut [Self; 2], row: &Record<'_>) -> Result<()> {
        if !matches!(
            row.kind,
            "read" | "ready" | "discarded" | "read_error" | "withheld"
        ) {
            return Ok(());
        }
        let camera = row.camera.context("missing read camera")?;
        let stats = reads.get_mut(camera).context("invalid read camera")?;
        row.source.context("missing read source")?;
        // A Grain can be fetched repeatedly for disjoint delivery windows.
        // Count transfers rather than deduplicating by source or deadline.
        match row.kind {
            "read" => stats.queued += 1,
            "withheld" => stats.withheld += 1,
            "ready" => {
                stats.ready += 1;
                stats.latency.observe(row, "ready")?;
            }
            "discarded" => {
                stats.discarded += 1;
                stats.latency.observe(row, "discarded")?;
            }
            "read_error" => {
                stats.latency.observe(row, "read_error")?;
                stats.errors += 1;
                stats
                    .first_error
                    .get_or_insert(StorageError::from_row(row)?);
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize)]
struct Capture {
    write_latency: CompletionTimes,
    first_source: Option<u64>,
    last_source: Option<u64>,
    unreported_sources: u64,
    queued: u64,
    evictions: u64,
    last_evicted_source: Option<u64>,
    recorded: u64,
    drained_writes: u64,
    write_errors: u64,
    first_write_error: Option<StorageError>,
    input_gaps: u64,
    write_buffer_gaps: u64,
    disk_gaps: u64,
    #[serde(flatten, with = "crate::metrics::GapRuns")]
    runs: Runs,
}

impl Capture {
    fn observe(inputs: &mut [Self; 2], row: &Record<'_>) -> Result<()> {
        let camera = || {
            row.camera.context("missing capture camera").and_then(|i| {
                ensure!(i < 2, "invalid capture camera");
                Ok(i)
            })
        };
        // Completions may be out of order or belong to attempts that
        // rotated out of the log. Only attempts advance the source cursor.
        let kind = match row.kind {
            "recorded" | "drained_write" => {
                let input = &mut inputs[camera()?];
                let kind = if row.kind == "drained_write" {
                    input.drained_writes += 1;
                    "drained_write"
                } else {
                    "recorded"
                };
                input.write_latency.observe(row, kind)?;
                input.recorded += 1;
                return Ok(());
            }
            "write_error" => {
                let input = &mut inputs[camera()?];
                input.write_latency.observe(row, "write_error")?;
                input
                    .first_write_error
                    .get_or_insert(StorageError::from_row(row)?);
                input.write_errors += 1;
                return Ok(());
            }
            "write" => {
                if let Some(old) = row.evicted_source {
                    ensure!(
                        old < row.source.context("missing capture source")?,
                        "invalid evicted source"
                    );
                    let input = &mut inputs[camera()?];
                    input.evictions += 1;
                    input.last_evicted_source = Some(old);
                }
                None
            }
            "input_gap" => Some(crate::metrics::Gap::Input),
            "capture_gap" => Some(crate::metrics::Gap::WriteBuffer),
            "disk_gap" => Some(crate::metrics::Gap::Disk),
            _ => return Ok(()),
        };
        inputs[camera()?].attempt(row.source.context("missing capture source")?, kind)
    }

    fn attempt(&mut self, source: u64, gap: Option<crate::metrics::Gap>) -> Result<()> {
        use crate::metrics::Gap;
        if let Some(last) = self.last_source {
            ensure!(source > last, "duplicate or unordered capture attempt");
            let absent = source - last - 1;
            self.unreported_sources += absent;
        }
        ensure!(source < u64::MAX, "capture source overflow");
        self.runs.observe(source, gap.is_some());
        self.first_source.get_or_insert(source);
        self.last_source = Some(source);
        match gap {
            None => self.queued += 1,
            Some(Gap::Input) => self.input_gaps += 1,
            Some(Gap::WriteBuffer) => self.write_buffer_gaps += 1,
            Some(Gap::Disk) => self.disk_gaps += 1,
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize)]
struct Boundaries {
    unclassified_ticks: u64,
    insert_ticks: u64,
    returns: u64,
    late_returns: u64,
    black_returns: u64,
    missed_returns: u64,
    last_return: Option<Boundary>,
    first_problem: Option<Boundary>,
}

#[derive(Clone, Copy, serde::Serialize)]
struct Boundary {
    tick: u64,
    camera: Option<usize>,
    source: Option<u64>,
    kind: &'static str,
    offset_us: u64,
    reason: Option<MissReason>,
    capture_gap: Option<Gap>,
}

impl Boundary {
    fn publication(row: &Record<'_>) -> Result<Self> {
        let kind = match row.kind {
            "black" => "black",
            "miss" => "miss",
            "present" => "present",
            _ => anyhow::bail!("invalid output publication"),
        };
        Ok(Self {
            tick: row.due,
            camera: row.camera,
            source: if kind == "black" {
                None
            } else {
                Some(row.source.context("missing publication source")?)
            },
            kind,
            offset_us: row.offset_us.context("missing publication offset")?,
            reason: row.reason,
            capture_gap: row.capture_gap,
        })
    }
}

impl Boundaries {
    fn observe(&mut self, row: &Record<'_>) -> Result<()> {
        match row.origin {
            None => self.unclassified_ticks += 1,
            Some(Origin::Insert) => self.insert_ticks += 1,
            Some(Origin::Base) => (),
            Some(Origin::Return) => {
                let boundary = Boundary::publication(row)?;
                let Boundary {
                    kind, offset_us, ..
                } = boundary;
                self.returns += 1;
                self.late_returns += u64::from(offset_us >= 20_000);
                self.black_returns += u64::from(kind == "black");
                self.missed_returns += u64::from(kind == "miss");
                self.last_return = Some(boundary);
                if offset_us >= 20_000 || kind == "miss" {
                    self.first_problem.get_or_insert(boundary);
                }
            }
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize)]
struct Output {
    boundaries: Boundaries,
    cameras: [CameraOutput; 2],
    first_tick: Option<u64>,
    last_tick: Option<u64>,
    unreported_ticks: u64,
    present: u64,
    black: u64,
    miss: u64,
    first_miss: Option<u64>,
    reasons: MissCounts,
    #[serde(flatten)]
    runs: Runs,
}

impl Output {
    fn observe(&mut self, row: &Record<'_>) -> Result<()> {
        let camera = || -> Result<usize> {
            let index = row.camera.context("missing output camera")?;
            ensure!(index < 2, "invalid output camera");
            Ok(index)
        };
        ensure!(
            row.kind == "miss" || row.capture_gap.is_none(),
            "unexpected capture gap"
        );
        if let Some(last) = self.last_tick {
            ensure!(row.due > last, "duplicate or unordered output tick");
            self.unreported_ticks += row.due - last - 1;
        }
        ensure!(row.due < u64::MAX, "output tick overflow");
        self.runs.observe(row.due, row.kind == "miss");
        self.first_tick.get_or_insert(row.due);
        self.last_tick = Some(row.due);
        self.boundaries.observe(row)?;
        match row.kind {
            "present" => {
                self.cameras[camera()?].present += 1;
                self.present += 1;
            }
            "black" => self.black += 1,
            "miss" => {
                let reason = row.reason.context("missing output miss reason")?;
                ensure!(
                    reason == MissReason::NotRecorded || row.capture_gap.is_none(),
                    "capture gap on a recorded picture"
                );
                self.cameras[camera()?].observe(reason, row.capture_gap);
                self.reasons.record(reason);
                self.miss += 1;
                self.first_miss.get_or_insert(row.due);
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize)]
struct Summary {
    epoch: Option<u64>,
    rows: usize,
    first_seq: Option<u64>,
    last_seq: Option<u64>,
    sequence_gaps: u64,
    first_reported_drops: Option<u64>,
    last_reported_drops: Option<u64>,
    reported_drop_increase: Option<u64>,
    partial_tails: usize,
    inputs: [Capture; 2],
    reads: [Reads; 2],
    programme: Output,
    preview: Output,
}

fn summarize(segments: &[Segment; 2]) -> Result<Summary> {
    inspect(segments, |_| Ok(()))
}

fn inspect(
    segments: &[Segment; 2],
    mut visit: impl FnMut(&Record<'_>) -> Result<()>,
) -> Result<Summary> {
    let mut report = Summary::default();
    for segment in segments {
        report.partial_tails += usize::from(segment.partial_tail);
        for line in segment.bytes.split_inclusive(|&b| b == b'\n') {
            let row: Record<'_> = serde_json::from_slice(line)?;
            report.epoch = Some(row.epoch);
            report.rows += 1;
            report.first_seq.get_or_insert(row.seq);
            if let Some(last) = report.last_seq.replace(row.seq) {
                // The snapshot already checked ordering within and between segments.
                report.sequence_gaps += row.seq - last - 1;
            }
            let first = *report.first_reported_drops.get_or_insert(row.dropped);
            ensure!(
                report
                    .last_reported_drops
                    .is_none_or(|last| last <= row.dropped),
                "telemetry drop counter decreased at sequence {}",
                row.seq
            );
            report.last_reported_drops = Some(row.dropped);
            report.reported_drop_increase = Some(row.dropped - first);
            Capture::observe(&mut report.inputs, &row)?;
            Reads::observe(&mut report.reads, &row)?;
            if matches!(row.kind, "present" | "black" | "miss") {
                match row.bus {
                    Some("programme") => report.programme.observe(&row)?,
                    Some("preview") => report.preview.observe(&row)?,
                    _ => anyhow::bail!("invalid output bus at sequence {}", row.seq),
                }
            }
            visit(&row)?;
        }
    }
    Ok(report)
}

pub fn summary(path: &Path) -> Result<()> {
    let segments = snapshot(path, crate::control::expected_epoch()?)?;
    println!("{}", serde_json::to_string(&summarize(&segments)?)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_summary_counts_repeated_fetches_and_retired_completions() -> Result<()> {
        use crate::telemetry::{Event, Log};
        let dir = tempfile::tempdir()?;
        let mut log = Log::new(&File::open(dir.path())?, 123)?;
        for (camera, source, kind, detail) in [
            (1, 9, "ready", 0), // submission already rotated out
            (0, 8, "read", 0),
            (0, 8, "discarded", 0),
            (0, 8, "read", 0),
            (1, 7, "read_error", 5),
            (0, 8, "ready", 0),
            (1, 6, "read_error", -1),
            (0, 9, "withheld", 0),
        ] {
            log.record(Event {
                prior_poll_us: (kind == "discarded").then_some(31_004),
                io_us: match kind {
                    "discarded" => Some(37_182),
                    "ready" if camera == 0 => Some(20_000),
                    _ => None,
                },
                camera: Some(camera),
                source,
                kind,
                detail,
                ..Event::default()
            });
        }
        log.finish()?;
        let report = summarize(&snapshot(dir.path(), Some(123))?)?;
        let [a, b] = report.reads;
        let times = serde_json::to_value(&a.latency)?;
        assert_eq!(times["samples"], 2);
        assert_eq!(times["at_least_20ms"], 2);
        assert_eq!(times["slowest"]["kind"], "discarded");
        assert_eq!(times["slowest"]["seq"], 2);
        assert_eq!(times["slowest"]["prior_poll_us"], 31_004);
        assert_eq!(times["max_us"], 37_182);
        assert!(serde_json::to_value(&b.latency)?["max_us"].is_null());
        assert_eq!((a.queued, a.ready, a.discarded, a.errors), (2, 1, 1, 0));
        assert!(a.first_error.is_none());
        assert_eq!((a.withheld, b.withheld), (1, 0));
        assert_eq!((b.queued, b.ready, b.discarded, b.errors), (0, 1, 0, 2));
        let first = b.first_error.unwrap();
        assert_eq!((first.seq, first.source, first.code), (4, 7, 5));
        assert_eq!(report.programme.miss + report.preview.miss, 0);
        assert!(report.inputs.iter().all(|i| i.first_source.is_none()));
        Ok(())
    }

    #[test]
    fn capture_summary_keeps_reordered_completions_out_of_gap_runs() -> Result<()> {
        use crate::telemetry::{Event, Log};
        let dir = tempfile::tempdir()?;
        let mut log = Log::new(&File::open(dir.path())?, 123)?;
        for (camera, source, kind) in [
            (0, 18, "recorded"),
            (0, 20, "write"),
            (1, 20, "input_gap"),
            (0, 21, "write"),
            (0, 22, "capture_gap"),
            (0, 21, "recorded"),
            (0, 20, "recorded"),
            (0, 23, "disk_gap"),
            (1, 21, "write"),
            (0, 25, "input_gap"),
            (1, 21, "write_error"),
            (1, 19, "write_error"),
        ] {
            log.record(Event {
                camera: Some(camera),
                source,
                kind,
                evicted_source: match (kind, source) {
                    ("write", 20) => Some(1),
                    ("write", 21) => Some(0),
                    _ => None,
                },
                detail: match (kind, source) {
                    ("write_error", 21) => 28,
                    ("write_error", _) => -1,
                    _ => 0,
                },
                ..Event::default()
            });
        }
        log.finish()?;
        let [a, b] = summarize(&snapshot(dir.path(), Some(123))?)?.inputs;
        assert_eq!((a.first_source, a.last_source), (Some(20), Some(25)));
        assert_eq!((a.queued, a.recorded, a.write_errors), (2, 3, 0));
        assert_eq!((a.evictions, a.last_evicted_source), (2, Some(0)));
        assert_eq!((b.evictions, b.last_evicted_source), (1, Some(0)));
        assert_eq!((a.input_gaps, a.write_buffer_gaps, a.disk_gaps), (1, 1, 1));
        assert_eq!((a.runs.longest, a.unreported_sources), (2, 1));
        assert_eq!(a.runs.count, 2);
        assert_eq!(a.runs.longest_range, Some([22, 24]));
        assert_eq!(a.runs.last_range, Some([25, 26]));
        assert!(a.first_write_error.is_none());
        assert_eq!((b.input_gaps, b.runs.longest, b.write_errors), (1, 1, 2));
        let first = b.first_write_error.unwrap();
        assert_eq!((first.seq, first.source, first.code), (10, 21, 28));
        assert_eq!((b.first_source, b.last_source), (Some(20), Some(21)));
        Ok(())
    }

    #[test]
    fn reject_malformed_storage_errors_even_after_the_first_failure() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("events.jsonl.1"), [])?;
        for kind in ["read_error", "write_error"] {
            let row = |seq, code: i64| {
                serde_json::json!({
                    "seq":seq,"epoch":42,"camera":0,"source":7,"due":0,
                    "kind":kind,"detail":code,"dropped":0
                })
            };
            for code in [0, -2, i64::MAX] {
                std::fs::write(
                    dir.path().join("events.jsonl"),
                    format!("{}\n{}\n", row(1, 5), row(2, code)),
                )?;
                assert!(summarize(&snapshot(dir.path(), None)?).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn returns_are_explicit_even_after_rotation_or_a_missing_output_row() -> Result<()> {
        use crate::telemetry::{Event, Log};
        let dir = tempfile::tempdir()?;
        let mut log = Log::new(&File::open(dir.path())?, 123)?;
        for (due, kind, origin, offset) in [
            (11, "black", Some(Origin::Return), 0),
            (12, "present", Some(Origin::Insert), 80),
            (14, "miss", Some(Origin::Return), 19_999),
            (15, "present", Some(Origin::Base), 50),
            (16, "present", None, 20_000),
            (19, "present", Some(Origin::Return), 20_000),
        ] {
            log.record(Event {
                bus: Some("preview"),
                due,
                kind,
                origin,
                offset_us: Some(offset),
                camera: (kind != "black").then_some(1),
                source: due - 10,
                reason: (kind == "miss").then_some(MissReason::NotRecorded),
                capture_gap: (kind == "miss").then_some(Gap::Input),
                ..Event::default()
            });
        }
        log.finish()?;
        let report = summarize(&snapshot(dir.path(), Some(123))?)?;
        let b = report.preview.boundaries;
        assert_eq!((b.unclassified_ticks, b.insert_ticks, b.returns), (1, 1, 3));
        assert_eq!(
            (b.late_returns, b.black_returns, b.missed_returns),
            (1, 1, 1)
        );
        let first = b.first_problem.unwrap();
        assert_eq!((first.tick, first.capture_gap), (14, Some(Gap::Input)));
        let last = b.last_return.unwrap();
        assert_eq!(
            (last.tick, last.camera, last.source),
            (19, Some(1), Some(9))
        );
        assert_eq!(report.programme.boundaries.returns, 0);
        Ok(())
    }

    #[test]
    fn retained_output_attributes_repeated_misses_without_guessing_missing_causes() -> Result<()> {
        use crate::telemetry::{Event, Log};
        let dir = tempfile::tempdir()?;
        let mut log = Log::new(&File::open(dir.path())?, 123)?;
        for (due, (camera, gap)) in [
            (0, Some(Gap::Input)),
            (0, Some(Gap::Input)),
            (1, Some(Gap::Disk)),
            (1, None),
            (1, Some(Gap::WriteBuffer)),
        ]
        .into_iter()
        .enumerate()
        {
            log.record(Event {
                bus: Some("programme"),
                camera: Some(camera),
                source: 10 + due as u64 / 2,
                due: due as u64,
                kind: "miss",
                reason: Some(MissReason::NotRecorded),
                capture_gap: gap,
                ..Event::default()
            });
        }
        log.finish()?;
        let report = summarize(&snapshot(dir.path(), None)?)?;
        let [a, b] = report.programme.cameras;
        assert_eq!((a.miss, a.input_gap, a.unknown_gap), (2, 2, 0));
        assert_eq!(
            (b.miss, b.disk_gap, b.write_buffer_gap, b.unknown_gap),
            (3, 1, 1, 1)
        );
        assert_eq!(report.preview.miss, 0);
        assert!(report.inputs.iter().all(|i| i.first_source.is_none()));
        Ok(())
    }

    #[test]
    fn summary_distinguishes_missing_reports_from_black_and_missed_pictures() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let row = |seq, bus: &str, kind: &str, due| {
            format!(
                "{}\n",
                serde_json::json!({
                    "seq":seq, "epoch":42, "bus":bus, "kind":kind, "due":due, "dropped":3,
                    "camera":(kind != "black").then_some(1),
                    "reason":(kind == "miss").then_some("read_pending")
                })
            )
        };
        std::fs::write(
            dir.path().join("events.jsonl.1"),
            row(90, "programme", "black", 10)
                + &row(91, "preview", "present", 10)
                + &row(92, "programme", "accepted", 70),
        )?;
        let current = dir.path().join("events.jsonl");
        std::fs::write(
            &current,
            row(94, "preview", "miss", 11) + &row(95, "programme", "present", 12) + "{\"seq\":",
        )?;
        let report = summarize(&snapshot(dir.path(), None)?)?;
        assert_eq!(
            (report.rows, report.sequence_gaps, report.partial_tails),
            (5, 1, 1)
        );
        assert_eq!(report.last_reported_drops, Some(3));
        let p = report.programme;
        assert_eq!(
            (p.black, p.present, p.miss, p.unreported_ticks),
            (1, 1, 0, 1)
        );
        assert_eq!(report.preview.first_miss, Some(11));
        assert_eq!(p.cameras[1].present, 1);
        assert_eq!(report.preview.cameras[1].miss, 1);
        assert_eq!(report.preview.cameras[1].unknown_gap, 0);
        assert_eq!(report.preview.unreported_ticks, 0);
        std::fs::write(current, row(94, "programme", "miss", 10))?;
        assert!(summarize(&snapshot(dir.path(), None)?).is_err());
        Ok(())
    }

    #[test]
    fn retained_miss_runs_cross_rotation_but_stop_at_unreported_ticks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let row = |seq, due, reason: &str| {
            format!(
                "{}\n",
                serde_json::json!({
                    "seq":seq, "epoch":9, "bus":"programme", "kind":"miss",
                    "due":due, "dropped":1, "reason":reason, "camera":0
                })
            )
        };
        std::fs::write(dir.path().join("events.jsonl"), row(1, 40, "read_pending"))?;
        let spare = dir.path().join("events.jsonl.1");
        std::fs::write(
            &spare,
            row(2, 41, "read_failed") + &row(3, 43, "not_recorded") + &row(4, 44, "read_pool_full"),
        )?;
        let p = summarize(&snapshot(dir.path(), None)?)?.programme;
        assert_eq!((p.miss, p.runs.longest, p.unreported_ticks), (4, 2, 1));
        assert_eq!(p.runs.last_range, Some([43, 45]));
        assert_eq!(p.runs.longest_range, Some([40, 42]));
        assert_eq!(p.runs.count, 2);
        let counts = serde_json::to_value(p.reasons)?;
        for reason in [
            "read_pending",
            "read_failed",
            "not_recorded",
            "read_pool_full",
        ] {
            assert_eq!(counts[reason], 1);
        }
        std::fs::write(spare, row(2, 41, "unknown"))?;
        assert!(summarize(&snapshot(dir.path(), None)?).is_err());
        Ok(())
    }

    #[test]
    fn orders_wrapped_segments_and_discards_only_unterminated_tail() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let old = b"{\"seq\":12,\"epoch\":42}\n{\"seq\":14,\"epoch\":42}\n";
        let new = b"{\"seq\":15,\"epoch\":42,\"kind\":\"cut\"}\n";
        let current = path.join("events.jsonl");
        let spare = path.join("events.jsonl.1");
        std::fs::write(&spare, old)?;
        std::fs::write(&current, [&new[..], b"{\"seq\":"].concat())?;
        let rows = snapshot(path, Some(42))?;
        assert_eq!(rows[0].bytes, old);
        assert_eq!(rows[1].bytes, new);
        assert!(snapshot(path, Some(41)).is_err());
        std::fs::write(&current, b"{\"seq\":15,\"epoch\":43}\n")?;
        assert!(snapshot(path, None).is_err());
        std::fs::write(&current, b"{\"seq\":14,\"epoch\":42}\n")?;
        assert!(snapshot(path, None).is_err());
        std::fs::write(&current, b"broken\n")?;
        assert!(snapshot(path, None).is_err());
        Ok(())
    }

    #[test]
    fn guarded_snapshot_needs_a_complete_row_and_drops_follow_sequence_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let [current, spare] = SEGMENTS.map(|name| path.join(name));
        std::fs::write(&current, b"{\"epoch\":42")?;
        std::fs::write(&spare, [])?;
        assert!(snapshot(path, Some(42)).is_err());
        let empty = summarize(&snapshot(path, None)?)?;
        assert_eq!(empty.partial_tails, 1);
        assert_eq!(empty.reported_drop_increase, None);
        let row = |seq, dropped| {
            format!(
                "{}\n",
                serde_json::json!({
                    "epoch":42, "seq":seq, "dropped":dropped, "kind":"cut", "due":10
                })
            )
        };
        std::fs::write(&spare, row(90, 7) + &row(91, 9))?;
        std::fs::write(&current, row(95, 12))?;
        let report = summarize(&snapshot(path, Some(42))?)?;
        assert_eq!(report.first_reported_drops, Some(7));
        assert_eq!(report.last_reported_drops, Some(12));
        assert_eq!(report.reported_drop_increase, Some(5));
        assert_eq!(report.sequence_gaps, 3);
        std::fs::write(current, row(95, 8))?;
        assert!(summarize(&snapshot(path, Some(42))?).is_err());
        Ok(())
    }

    #[test]
    fn refuses_running_sessions_and_segment_symlinks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let lock = File::open(path)?;
        lock.try_lock()?;
        let current = path.join("events.jsonl");
        let spare = path.join("events.jsonl.1");
        File::create_new(&current)?;
        File::create_new(&spare)?;
        assert!(snapshot(path, None).is_err());
        lock.unlock()?;
        snapshot(path, None)?;
        std::fs::remove_file(&spare)?;
        std::os::unix::fs::symlink(current, spare)?;
        assert!(snapshot(path, None).is_err());
        Ok(())
    }
}
