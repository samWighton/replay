use std::fs::File;
use std::io::{self, Seek, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use serde::Serialize;

const QUEUE_SIZE: usize = 1024;
pub const SEGMENTS: [&str; 2] = ["events.jsonl", "events.jsonl.1"];
pub const SEGMENT_BYTES: usize = 4 * 1024 * 1024;
pub const ROW_BYTES: usize = 768;

#[derive(Default, Clone, Copy, Debug, Serialize)]
pub struct Event {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cue: Option<crate::control::CueTrace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::metrics::Origin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evicted_source: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<crate::metrics::MissReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_gap: Option<crate::metrics::Gap>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prior_poll_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_due: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bus: Option<&'static str>,
    pub kind: &'static str,
    pub tick: u64,
    pub source: u64,
    pub due: u64,
    pub stored: usize,
    pub inflight: usize,
    pub detail: i64,
}

#[derive(Serialize)]
struct Row {
    epoch: u64,
    seq: u64,
    elapsed_us: u64,
    dropped: u64,
    #[serde(flatten)]
    event: Event,
}

pub struct Log {
    start: Instant,
    sender: Option<SyncSender<(u64, Event)>>,
    dropped: Arc<AtomicU64>,
    worker: Option<JoinHandle<()>>,
}

fn encode<'a>(row: &Row, scratch: &'a mut [u8; ROW_BYTES]) -> Option<&'a [u8]> {
    let mut out = io::Cursor::new(scratch.as_mut_slice());
    serde_json::to_writer(&mut out, row).ok()?;
    out.write_all(b"\n").ok()?;
    let n = usize::try_from(out.position()).expect("bounded telemetry row");
    Some(&scratch[..n])
}

// Only the telemetry worker writes this segment. A failed write can leave
// a prefix of a JSON object; restore the last complete newline if possible.
fn append_row(
    file: &mut File,
    used: usize,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    if let Err(error) = write(file) {
        if let Err(rollback) = file.set_len(used as u64) {
            eprintln!("telemetry tail cleanup failed: {rollback}");
        }
        return Err(error);
    }
    Ok(())
}

impl Log {
    /// Reserve two segments in a fresh run directory. Use `seq` to order
    /// retained rows across `events.jsonl` and `events.jsonl.1` after wraparound.
    pub fn new(directory: &File, epoch: u64) -> anyhow::Result<Self> {
        Self::start(directory, SEGMENT_BYTES, epoch)
    }

    fn start(directory: &File, limit: usize, epoch: u64) -> anyhow::Result<Self> {
        use rustix::fs::{Mode, OFlags, openat};
        // Exclusive creation rejects even dangling symlinks. Rotation only
        // operates on these handles, never on a subsequently replaced path.
        let create = |name: &str| {
            openat(
                directory,
                name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map(File::from)
        };
        let mut current = create(SEGMENTS[0])?;
        let mut spare = create(SEGMENTS[1])?;
        let (sender, receiver) = sync_channel::<(u64, Event)>(QUEUE_SIZE);
        let dropped = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&dropped);
        let worker = thread::Builder::new()
            .name("telemetry".into())
            .spawn(move || {
                let mut used = 0;
                let mut scratch = [0; ROW_BYTES];
                let mut failed = false;
                for (seq, (elapsed_us, event)) in receiver.into_iter().enumerate() {
                    if failed {
                        counter.fetch_add(1, Relaxed);
                        continue;
                    }
                    let row = Row {
                        epoch,
                        seq: seq as u64,
                        elapsed_us,
                        dropped: counter.load(Relaxed),
                        event,
                    };
                    let Some(line) = encode(&row, &mut scratch).filter(|s| s.len() <= limit) else {
                        counter.fetch_add(1, Relaxed);
                        continue;
                    };
                    let mut write = || -> io::Result<()> {
                        if used + line.len() > limit {
                            std::mem::swap(&mut current, &mut spare);
                            current.rewind()?;
                            current.set_len(0)?;
                            used = 0;
                        }
                        append_row(&mut current, used, |file| file.write_all(line))?;
                        used += line.len();
                        Ok(())
                    };
                    if let Err(error) = write() {
                        // Don't append to a potentially partial JSON line.
                        failed = true;
                        counter.fetch_add(1, Relaxed);
                        eprintln!("telemetry write failed: {error}");
                    }
                }
            })?;
        Ok(Self {
            start: Instant::now(),
            sender: Some(sender),
            dropped,
            worker: Some(worker),
        })
    }

    pub fn record(&self, event: Event) {
        let elapsed_us = self
            .start
            .elapsed()
            .as_micros()
            .try_into()
            .unwrap_or(u64::MAX);
        if self
            .sender
            .as_ref()
            .unwrap()
            .try_send((elapsed_us, event))
            .is_err()
        {
            self.dropped.fetch_add(1, Relaxed);
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Relaxed)
    }

    /// Shutdown only. Count worker-side failures before reporting final status.
    pub fn finish(&mut self) -> anyhow::Result<()> {
        drop(self.sender.take());
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            anyhow::bail!("telemetry worker panicked");
        }
        Ok(())
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct Run(PathBuf);

    impl Run {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "telemetry-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn full_width_event_fits_and_an_oversized_row_does_not_corrupt_the_next() {
        let mut scratch = [0; ROW_BYTES];
        let mut row = Row {
            epoch: u64::MAX,
            seq: u64::MAX,
            elapsed_us: u64::MAX,
            dropped: u64::MAX,
            event: Event {
                cue: Some(crate::control::CueTrace {
                    id: u64::MAX,
                    end: u64::MAX,
                }),
                origin: Some(crate::metrics::Origin::Return),
                kind: "replaced_quarter",
                evicted_source: Some(u64::MAX),
                finish: Some(u64::MAX),
                offset_us: Some(u64::MAX),
                reason: Some(crate::metrics::MissReason::NotDispatched),
                capture_gap: Some(crate::metrics::Gap::WriteBuffer),
                camera: Some(usize::MAX),
                bus: Some("programme"),
                tick: u64::MAX,
                source: u64::MAX,
                due: u64::MAX,
                previous_due: Some(u64::MAX),
                detail: i64::MIN,
                io_us: Some(u64::MAX),
                prior_poll_us: Some(u64::MAX),
                stored: usize::MAX,
                inflight: usize::MAX,
            },
        };
        let bytes = encode(&row, &mut scratch).unwrap();
        assert!(bytes.ends_with(b"\n"));
        let full: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(full["io_us"], u64::MAX);
        assert_eq!(full["prior_poll_us"], u64::MAX);
        assert_eq!(full["cue"]["id"], u64::MAX);
        assert_eq!(full["cue"]["end"], u64::MAX);
        row.event.kind = concat!(
            "\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
            "\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"
        );
        assert!(encode(&row, &mut scratch).is_none());
        row.event = Event::default();
        let short = encode(&row, &mut scratch).unwrap();
        let next: serde_json::Value = serde_json::from_slice(short).unwrap();
        assert_eq!(next["kind"], "");
        assert!(next.get("cue").is_none());
    }

    #[test]
    fn full_and_disconnected_queue_count_drops() {
        let (sender, receiver) = sync_channel(1);
        let log = Log {
            start: Instant::now(),
            sender: Some(sender),
            dropped: Arc::default(),
            worker: None,
        };
        log.record(Event::default());
        log.record(Event::default());
        assert_eq!(log.dropped(), 1);
        drop(receiver);
        log.record(Event::default());
        assert_eq!(log.dropped(), 2);
    }

    #[test]
    fn partial_write_failure_preserves_only_complete_rows() -> io::Result<()> {
        let mut file = tempfile::tempfile()?;
        let previous = b"{\"seq\":0}\n";
        file.write_all(previous)?;
        let error = append_row(&mut file, previous.len(), |file| {
            file.write_all(b"{\"seq\":")?;
            Err(io::ErrorKind::StorageFull.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        file.rewind()?;
        assert_eq!(io::read_to_string(file)?.as_bytes(), previous);
        Ok(())
    }

    #[test]
    fn final_drop_count_includes_rejected_tail_without_a_following_row() {
        let run = Run::new();
        let mut log = Log::start(&File::open(&run.0).unwrap(), 1, 42).unwrap();
        for _ in 0..32 {
            log.record(Event::default());
        }
        log.finish().unwrap();
        assert_eq!(log.dropped(), 32);
        assert_eq!(fs::metadata(run.0.join("events.jsonl")).unwrap().len(), 0);
    }

    #[test]
    fn drains_and_rotates_whole_rows() {
        let run = Run::new();
        let path = run.0.join("events.jsonl");
        let epoch = replay_mxl::MAX_CLOCK_INDEX - 50;
        let log = Log::start(&File::open(&run.0).unwrap(), 200, epoch).unwrap();
        log.record(Event {
            kind: "\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0",
            ..Event::default()
        });
        for tick in 0..10 {
            log.record(Event {
                kind: "frame\nready",
                tick,
                ..Event::default()
            });
        }
        drop(log);
        for (path, tick) in [(path, 8), (run.0.join("events.jsonl.1"), 9)] {
            let data = fs::read_to_string(path).unwrap();
            assert!(data.len() <= 200 && data.ends_with('\n'));
            let row: serde_json::Value = serde_json::from_str(&data).unwrap();
            assert_eq!(row["epoch"], epoch);
            assert_eq!(row["tick"], tick);
            assert_eq!(row["kind"], "frame\nready");
            assert_eq!(row["dropped"], 1);
        }
    }

    #[test]
    fn refuses_existing_files() {
        let run = Run::new();
        let path = run.0.join("events.jsonl");
        fs::write(&path, "existing").unwrap();
        assert!(Log::new(&File::open(&run.0).unwrap(), 42).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "existing");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_dangling_rotation_symlink() {
        let run = Run::new();
        let target = run.0.join("target");
        std::os::unix::fs::symlink(&target, run.0.join("events.jsonl.1")).unwrap();
        assert!(Log::new(&File::open(&run.0).unwrap(), 42).is_err());
        assert!(!target.exists());
    }
}
