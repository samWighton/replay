//! Optional per-thread page fault counters for HQ transfer diagnostics.
//! Keep the descriptor on the worker. Thread names can contain spaces,
//! closing parentheses and non-UTF8 bytes.
use super::RunQueue;
use std::{fs::File, os::unix::fs::FileExt};

struct Faults(Option<File>);
type Sample = Option<[u64; 2]>;

pub(super) struct Accounting {
    queue: RunQueue,
    faults: Faults,
}

pub(super) struct Start {
    cpu: u64,
    wait: Option<u64>,
    faults: Sample,
}

impl Accounting {
    pub fn open() -> Self {
        Self {
            queue: RunQueue::open(),
            faults: Faults::open(),
        }
    }
    pub fn begin(&self) -> Start {
        Start {
            faults: self.faults.sample(),
            wait: self.queue.sample(),
            cpu: super::thread_us(),
        }
    }
    pub fn finish(&self, start: Start) -> (u64, Option<u32>, Option<[u32; 2]>) {
        let used = super::thread_us().saturating_sub(start.cpu);
        let wait = self.queue.elapsed_us(start.wait);
        let faults = self.faults.delta(start.faults);
        (used, wait, faults)
    }
}

impl Faults {
    fn open() -> Self {
        Self(
            if std::env::var_os("REPLAY_WINDOW_FAULTS").as_deref() == Some("1".as_ref()) {
                File::open("/proc/thread-self/stat").ok()
            } else {
                None
            },
        )
    }
    fn sample(&self) -> Sample {
        let file = self.0.as_ref()?;
        let mut buf = [0; 1024];
        let n = file.read_at(&mut buf, 0).ok()?;
        parse(&buf[..n])
    }
    fn delta(&self, start: Sample) -> Option<[u32; 2]> {
        difference(start?, self.sample()?)
    }
}

fn difference([a, b]: [u64; 2], [x, y]: [u64; 2]) -> Option<[u32; 2]> {
    Some([
        x.checked_sub(a)?.try_into().ok()?,
        y.checked_sub(b)?.try_into().ok()?,
    ])
}

fn parse(buf: &[u8]) -> Sample {
    let end = buf.iter().rposition(|&c| c == b')')?;
    let mut fields = std::str::from_utf8(buf[end + 1..].strip_suffix(b"\n")?)
        .ok()?
        .split_ascii_whitespace();
    // State is field 3. minflt and majflt are fields 10 and 12;
    // cminflt and cmajflt count children and are excluded.
    let minor = fields.nth(7)?.parse().ok()?;
    let major = fields.nth(1)?.parse().ok()?;
    fields.next()?;
    Some([minor, major])
}

#[test]
fn thread_counters_exclude_child_faults_and_reject_missing_or_reset_samples() {
    assert_eq!(
        parse(b"77 (A) \xff test) R 1 2 3 4 5 6 84 123 7 12 0\n"),
        Some([84, 7])
    );
    assert_eq!(parse(b"77 (capture) R 1 2 3 4 5 6 84 123 7"), None);
    assert_eq!(parse(b""), None);
    assert_eq!(difference([84, 7], [85, 10]), Some([1, 3]));
    assert_eq!(difference([84, 7], [83, 9]), None);
    assert_eq!(difference([0, 0], [1 << 32, 0]), None);
}
