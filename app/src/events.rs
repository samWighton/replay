//! Read the two retained segments after playout has stopped.
use crate::metrics::{MissCounts, MissReason};
use crate::telemetry::{ROW_BYTES, SEGMENT_BYTES};
use anyhow::{Context, Result, ensure};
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

fn snapshot(path: &Path, mut epoch: Option<u64>) -> Result<[Segment; 2]> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = File::from(rustix::fs::open(path, flags, Mode::empty())?);
    dir.try_lock_shared()
        .context("stop Replay before reading events")?;
    let mut read = |name| read_segment(&dir, name, &mut epoch).context(name);
    let mut segments = [read("events.jsonl")?, read("events.jsonl.1")?];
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
    epoch: u64,
    seq: u64,
    dropped: u64,
    kind: &'a str,
    bus: Option<&'a str>,
    reason: Option<MissReason>,
    due: u64,
}

#[derive(Default, serde::Serialize)]
struct Output {
    first_tick: Option<u64>,
    last_tick: Option<u64>,
    unreported_ticks: u64,
    present: u64,
    black: u64,
    miss: u64,
    first_miss: Option<u64>,
    reasons: MissCounts,
    longest_miss: u64,
    #[serde(skip)]
    consecutive_misses: u64,
}

impl Output {
    fn observe(&mut self, row: &Record<'_>) -> Result<()> {
        if let Some(last) = self.last_tick {
            ensure!(row.due > last, "duplicate or unordered output tick");
            self.unreported_ticks += row.due - last - 1;
            if row.due - last > 1 {
                self.consecutive_misses = 0;
            }
        }
        self.first_tick.get_or_insert(row.due);
        self.last_tick = Some(row.due);
        match row.kind {
            "present" => self.present += 1,
            "black" => self.black += 1,
            "miss" => {
                self.reasons
                    .record(row.reason.context("missing output miss reason")?);
                self.miss += 1;
                self.first_miss.get_or_insert(row.due);
                self.consecutive_misses += 1;
                self.longest_miss = self.longest_miss.max(self.consecutive_misses);
                return Ok(());
            }
            _ => unreachable!(),
        }
        self.consecutive_misses = 0;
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
    last_reported_drops: Option<u64>,
    partial_tails: usize,
    programme: Output,
    preview: Output,
}

fn summarize(segments: &[Segment; 2]) -> Result<Summary> {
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
            report.last_reported_drops = Some(row.dropped);
            if matches!(row.kind, "present" | "black" | "miss") {
                match row.bus {
                    Some("programme") => report.programme.observe(&row)?,
                    Some("preview") => report.preview.observe(&row)?,
                    _ => anyhow::bail!("invalid output bus at sequence {}", row.seq),
                }
            }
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
    fn summary_distinguishes_missing_reports_from_black_and_missed_pictures() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let row = |seq, bus: &str, kind: &str, due| {
            format!(
                "{}\n",
                serde_json::json!({
                    "seq":seq, "epoch":42, "bus":bus, "kind":kind, "due":due, "dropped":3,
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
                    "due":due, "dropped":1, "reason":reason
                })
            )
        };
        std::fs::write(dir.path().join("events.jsonl"), row(1, 40, "read_pending"))?;
        let spare = dir.path().join("events.jsonl.1");
        std::fs::write(
            &spare,
            row(2, 41, "read_failed") + &row(3, 43, "not_recorded"),
        )?;
        let p = summarize(&snapshot(dir.path(), None)?)?.programme;
        assert_eq!((p.miss, p.longest_miss, p.unreported_ticks), (3, 2, 1));
        let counts = serde_json::to_value(p.reasons)?;
        for reason in ["read_pending", "read_failed", "not_recorded"] {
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
