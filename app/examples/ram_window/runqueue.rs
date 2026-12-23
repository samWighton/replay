//! Optional Linux scheduler accounting for the volatile rehearsal only.
//! Open on the actual worker before its timed loop. A missing counter
//! never becomes evidence that the thread ran without contention.
use std::{fs::File, os::unix::fs::FileExt};

pub(super) struct RunQueue(Option<File>);

impl RunQueue {
    pub fn open() -> Self {
        Self(
            if std::env::var_os("REPLAY_WINDOW_RUNQUEUE").as_deref() == Some("1".as_ref()) {
                File::open("/proc/thread-self/schedstat").ok()
            } else {
                None
            },
        )
    }

    pub fn sample(&self) -> Option<u64> {
        let mut buf = [0; 96];
        let n = self.0.as_ref()?.read_at(&mut buf, 0).ok()?;
        parse(&buf[..n])
    }

    pub fn elapsed_us(&self, start: Option<u64>) -> Option<u32> {
        let start = start?;
        let ns = self.sample()?.checked_sub(start)?;
        u32::try_from(ns / 1000).ok()
    }
}

fn parse(buf: &[u8]) -> Option<u64> {
    // CPU ns, runqueue ns, timeslices. A disabled scheduler counter
    // can return an all-zero row even on an active thread.
    let mut fields = std::str::from_utf8(buf.strip_suffix(b"\n")?)
        .ok()?
        .split_ascii_whitespace();
    let cpu = fields.next()?.parse::<u64>().ok()?;
    let delay = fields.next()?.parse().ok()?;
    let slices = fields.next()?.parse::<u64>().ok()?;
    (cpu != 0 && slices != 0 && fields.next().is_none()).then_some(delay)
}

#[test]
fn only_complete_active_scheduler_rows_supply_wait_time() {
    assert_eq!(parse(b"45411 1645598 4\n"), Some(1645598));
    assert_eq!(parse(b"45411 0 4\n"), Some(0));
    assert_eq!(parse(b"0 0 0\n"), None);
    assert_eq!(parse(b"45411 1645"), None);
}
