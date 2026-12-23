//! Read-only, clocked preflight of already running production Flows.
use anyhow::{Context, Result};
use replay_mxl::{BYTES, Reader, now, publication_offset_us, until};

#[derive(serde::Serialize)]
struct Angle {
    unavailable: Vec<usize>,
    seen_one_tick_later: Vec<usize>,
}

#[derive(serde::Serialize)]
pub(super) struct Probe {
    first_grain: u64,
    frames: usize,
    angles: Vec<Angle>,
    peak_wake_us: u64,
    peak_finish_us: u64,
    overruns: Vec<usize>,
    pub clean: bool,
}

pub(super) fn run(readers: &mut [Reader], lag: u64, count: usize) -> Result<Probe> {
    let mut frame = vec![0xff; BYTES];
    let mut report = Probe {
        first_grain: 0,
        frames: count,
        angles: readers
            .iter()
            .map(|_| Angle {
                unavailable: Vec::with_capacity(count),
                seen_one_tick_later: Vec::with_capacity(count),
            })
            .collect(),
        peak_wake_us: 0,
        peak_finish_us: 0,
        overruns: Vec::with_capacity(count + 1),
        clean: false,
    };
    let first = now().checked_add(2).context("invalid MXL clock")?;
    report.first_grain = first.checked_sub(lag).context("invalid MXL clock")?;
    let mut pending = [false; 2];
    for i in 0..=count {
        if i == count && pending == [false; 2] {
            break;
        }
        let tick = first + i as u64;
        std::thread::sleep(until(tick)?);
        report.peak_wake_us = report.peak_wake_us.max(publication_offset_us(tick)?);
        let index = tick - lag;
        // Take both current samples before any diagnostic follow-up.
        let mut missing = [false; 2];
        if i < count {
            for (n, reader) in readers.iter_mut().enumerate() {
                if !reader.try_read(index, &mut frame)? {
                    report.angles[n].unavailable.push(i);
                    missing[n] = true;
                }
            }
        }
        for (n, reader) in readers.iter_mut().enumerate() {
            if pending[n] && reader.try_read(index - 1, &mut frame)? {
                report.angles[n].seen_one_tick_later.push(i - 1);
            }
        }
        pending = missing;
        let finish = publication_offset_us(tick)?;
        report.peak_finish_us = report.peak_finish_us.max(finish);
        if finish >= 20_000 {
            report.overruns.push(i);
        }
    }
    report.clean =
        report.overruns.is_empty() && report.angles.iter().all(|a| a.unavailable.is_empty());
    Ok(report)
}
