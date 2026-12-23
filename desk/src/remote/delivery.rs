//! Desk-side return service time, not capture-to-display age.
use super::{PICTURE_INTERVAL, Progress, Remote, Snapshot};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{collections::VecDeque, time::Instant};

const LIMIT: usize = 100;

struct Sample {
    received: Instant,
    epoch: u64,
    tick: u64,
    elapsed_us: u64,
    decoded: [bool; 2],
    dual: bool,
}

#[derive(Default)]
pub(super) struct Window(VecDeque<Sample>);

#[derive(Serialize)]
struct Summary {
    epoch: u64,
    first_tick: u64,
    last_tick: u64,
    samples: usize,
    repeats: usize,
    programme_decoded: usize,
    preview_decoded: Option<usize>,
    p50_us: u64,
    p95_us: u64,
    max_us: u64,
    longest_gap_us: Option<u64>,
    over_interval: usize,
}

impl Window {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn record(&mut self, s: &Snapshot, started: Instant) {
        let received = Instant::now();
        self.push(Sample {
            received,
            epoch: s.inspection.epoch,
            tick: s.inspection.tick,
            elapsed_us: received
                .duration_since(started)
                .as_micros()
                .try_into()
                .unwrap_or(u64::MAX),
            decoded: [&s.programme_output, &s.preview_output]
                .map(|r| r.as_ref().is_some_and(|bus| bus.proxy.is_some())),
            dual: s.inputs[1].is_some(),
        });
    }

    fn push(&mut self, sample: Sample) {
        if self
            .0
            .back()
            .is_some_and(|last| last.epoch != sample.epoch || last.dual != sample.dual)
        {
            self.clear();
        }
        if self.0.len() == LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(sample);
    }

    fn summary(&self) -> Option<Summary> {
        let first = self.0.front()?;
        let mut times = [0; LIMIT];
        let n = self.0.len();
        let mut last = None;
        let mut repeats = 0;
        for (t, s) in times.iter_mut().zip(&self.0) {
            *t = s.elapsed_us;
            repeats += usize::from(last.replace(s.tick) == Some(s.tick));
        }
        times[..n].sort_unstable();
        let decoded = |index: usize| self.0.iter().filter(|s| s.decoded[index]).count();
        Some(Summary {
            epoch: first.epoch,
            first_tick: first.tick,
            last_tick: last?,
            samples: n,
            repeats,
            programme_decoded: decoded(0),
            preview_decoded: first.dual.then(|| decoded(1)),
            p50_us: times[(n - 1) / 2],
            p95_us: times[(95 * n).div_ceil(100) - 1],
            max_us: times[n - 1],
            longest_gap_us: self
                .0
                .iter()
                .zip(self.0.iter().skip(1))
                .map(|(a, b)| {
                    b.received
                        .duration_since(a.received)
                        .as_micros()
                        .try_into()
                        .unwrap_or(u64::MAX)
                })
                .max(),
            over_interval: times[..n]
                .iter()
                .filter(|&&t| u128::from(t) > PICTURE_INTERVAL.as_micros())
                .count(),
        })
    }

    pub fn label(&self) -> Option<(String, bool)> {
        let s = self.summary()?;
        let preview = s
            .preview_decoded
            .map_or_else(String::new, |n| format!("   Preview {n}/{}", s.samples));
        let warn = s.programme_decoded < s.samples
            || s.preview_decoded.is_some_and(|n| n < s.samples)
            || u128::from(s.p95_us) > PICTURE_INTERVAL.as_micros()
            || s.longest_gap_us
                .is_some_and(|gap| u128::from(gap) >= Progress::LIMIT.as_micros());
        Some((
            format!(
                "Proxies  ·  p95 {} ms  ·  Peak {} ms  ·  Gap {}  ·  Programme {}/{}{preview} decoded  ·  Repeats {}",
                s.p95_us.div_ceil(1000),
                s.max_us.div_ceil(1000),
                s.longest_gap_us
                    .map_or_else(|| "—".into(), |us| format!("{} ms", us.div_ceil(1000))),
                s.programme_decoded,
                s.samples,
                s.repeats
            ),
            warn,
        ))
    }
}

impl Remote {
    pub fn measure(&self, count: usize, expected: Option<u64>) -> Result<()> {
        ensure!(
            (2..=LIMIT).contains(&count),
            "choose 2–{LIMIT} picture samples"
        );
        let connected = Instant::now();
        let first = self.sample()?;
        first.check_epoch(expected)?;
        let setup_us = connected.elapsed().as_micros();
        let mut progress = Progress::new(true);
        progress.observe(first.inspection.epoch, first.inspection.tick, connected);
        std::thread::sleep(PICTURE_INTERVAL.saturating_sub(connected.elapsed()));
        for i in 0..count {
            let start = Instant::now();
            let s = self.sample()?;
            first.check_run(&s)?;
            ensure!(
                progress.observe(s.inspection.epoch, s.inspection.tick, start),
                "backwards monitor tick"
            );
            progress.record(&s, start);
            if i + 1 < count {
                std::thread::sleep(PICTURE_INTERVAL.saturating_sub(start.elapsed()));
            }
        }
        println!(
            "{}",
            serde_json::json!({
                "setup_us":setup_us, "picture_requests":progress.delivery.summary(), "clock_confirmed":!progress.stale(),
                "interval_ms":PICTURE_INTERVAL.as_millis()
            })
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn window_evicts_gaps_and_separates_missing_buses_from_repeated_ticks() {
        let mut window = Window::default();
        let base = Instant::now();
        let sample = |i: u64| Sample {
            epoch: 1,
            tick: i.max(1),
            dual: true,
            received: base + Duration::from_millis(if i == 0 { 0 } else { 600 + i * 40 }),
            decoded: [true, i != 1],
            elapsed_us: i * 1000,
        };
        for i in 0..100 {
            window.push(sample(i));
        }
        let s = window.summary().unwrap();
        assert_eq!(
            (s.programme_decoded, s.preview_decoded, s.repeats),
            (100, Some(99), 1)
        );
        assert_eq!(s.longest_gap_us, Some(640_000));
        window.push(sample(100));
        let s = window.summary().unwrap();
        assert_eq!((s.p50_us, s.p95_us, s.over_interval), (50_000, 95_000, 60));
        assert_eq!((s.longest_gap_us, s.repeats), (Some(40_000), 0));
        window.push(Sample {
            epoch: 2,
            dual: false,
            ..sample(1)
        });
        let s = window.summary().unwrap();
        assert_eq!(
            (s.samples, s.preview_decoded, s.longest_gap_us),
            (1, None, None)
        );
    }
}
