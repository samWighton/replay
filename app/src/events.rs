//! Read the two retained segments after playout has stopped.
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
    bytes.truncate(complete);
    Ok(Segment { bytes, first, last })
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

#[cfg(test)]
mod tests {
    use super::*;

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
