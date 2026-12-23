//! Desk-side return service time, not capture-to-display age.
use super::{Progress, Remote, Snapshot};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(super) const LIMIT: usize = 100;

#[derive(Clone, Copy, Default)]
pub(crate) enum Cadence {
    #[default]
    Normal,
    Fast,
    Aligned,
}

impl Cadence {
    pub fn parse(flag: &std::ffi::OsStr) -> Option<Self> {
        match flag.to_str()? {
            "--50fps" => Some(Self::Fast),
            "--align50" => Some(Self::Aligned),
            _ => None,
        }
    }

    pub fn interval(self) -> Duration {
        match self {
            Self::Normal => super::PICTURE_INTERVAL,
            Self::Fast | Self::Aligned => Duration::from_millis(20),
        }
    }

    pub fn next(self, timing: Option<&ReturnTiming>, elapsed: Duration) -> Duration {
        self.next_after(timing, elapsed, 0)
    }

    pub(super) fn next_after(
        self,
        timing: Option<&ReturnTiming>,
        elapsed: Duration,
        lookback: u64,
    ) -> Duration {
        let nominal = self.interval();
        let (Self::Aligned, Some(t)) = (self, timing) else {
            return nominal;
        };
        // boundary - service estimates the phase at which the bridge
        // received our request. No shared workstation clock is required.
        // Aim just after the next tick. Never queue catch-up requests.
        // External cameras intentionally sample one older index. Remove
        // only that declared lookback for pacing, never for age or expiry.
        let Some(phase) = t
            .boundary_us
            .checked_sub(t.service_us)
            .and_then(|age| age.checked_sub(lookback.checked_mul(20_000)?))
        else {
            return nominal;
        };
        if phase >= 20_000 || elapsed >= nominal || u128::from(t.service_us) > elapsed.as_micros() {
            return nominal;
        }
        // Phase is circular. At 19 ms we likely arrived just before the
        // boundary. Shortening the next interval here would keep sending
        // early and spend bandwidth re-requesting the same picture.
        Duration::from_micros(if phase > 14_000 {
            24_000
        } else {
            (24_000 - phase).max(17_000)
        })
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct ReturnTiming {
    service_us: u64,
    boundary_us: u64,
}

impl ReturnTiming {
    /// Conservative time already consumed before the request. Never use
    /// remote timing to extend the existing local freshness window.
    pub(super) fn prior_age(&self, elapsed: Duration) -> Duration {
        if u128::from(self.service_us) > elapsed.as_micros() {
            return Progress::LIMIT;
        }
        Duration::from_micros(
            self.boundary_us
                .saturating_add(2)
                .saturating_sub(self.service_us),
        )
        .min(Progress::LIMIT)
    }

    // The residual includes both directions. Charging it all to the
    // response gives a conservative estimate without matching host clocks.
    pub(super) fn age_bound(&self, elapsed_us: u64) -> Option<u64> {
        let residual = elapsed_us.checked_sub(self.service_us)?;
        // Both the local elapsed and remote boundary offset round down.
        self.boundary_us.checked_add(residual)?.checked_add(2)
    }
}

struct Sample {
    interactive: Option<(Instant, Instant)>,
    expired: bool,
    reply_bytes: usize,
    received: Instant,
    epoch: u64,
    tick: u64,
    elapsed_us: u64,
    age_bound_us: Option<u64>,
    decoded: [bool; 2],
    dual: bool,
}

#[derive(Default)]
pub(super) struct Window(VecDeque<Sample>);

#[derive(Serialize)]
struct Summary {
    expired_replies: usize,
    reply_bytes: usize,
    target_reply_bps: u64,
    observed_reply_bps: Option<f64>,
    unsampled_ticks: u64,
    replies_per_second: Option<f64>,
    fresh_sets_per_second: Option<f64>,
    output_age: Option<Age>,
    before_next_reply: Option<Age>,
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

#[derive(Serialize)]
struct Age {
    samples: usize,
    p95_upper_us: u64,
    max_upper_us: u64,
}

impl Age {
    fn from_samples(samples: impl Iterator<Item = u64>) -> Option<Self> {
        let mut ages = [0; LIMIT];
        let mut count = 0;
        for age in samples {
            ages[count] = age;
            count += 1;
        }
        ages[..count].sort_unstable();
        (count > 0).then(|| Self {
            samples: count,
            p95_upper_us: ages[(95 * count).div_ceil(100) - 1],
            max_upper_us: ages[count - 1],
        })
    }
}

impl Window {
    pub(super) fn record_images(
        &mut self,
        clock: (u64, u64),
        timing: Option<&ReturnTiming>,
        images: &[bool],
        reply_bytes: usize,
        (started, ready): (Instant, Option<Instant>),
        expired: bool,
    ) {
        let received = Instant::now();
        let elapsed_us = received
            .duration_since(started)
            .as_micros()
            .try_into()
            .unwrap_or(u64::MAX);
        let decoded = [images[0], images.get(1) == Some(&true)];
        let dual = images.len() == 2;
        self.push(Sample {
            interactive: ready.map(|at| (started, at)),
            expired,
            reply_bytes,
            received,
            epoch: clock.0,
            tick: clock.1,
            elapsed_us,
            decoded,
            dual,
            age_bound_us: timing
                .and_then(|t| t.age_bound(elapsed_us))
                .filter(|_| decoded[0] && (!dual || decoded[1])),
        });
    }

    pub(super) fn camera_summary(&self, interval: Duration) -> serde_json::Value {
        let mut report = serde_json::json!(self.summary(interval));
        let Some(fields) = report.as_object_mut() else {
            return report;
        };
        for (from, to) in [
            ("programme_decoded", "a_decoded"),
            ("preview_decoded", "b_decoded"),
            ("output_age", "input_age"),
        ] {
            if let Some(value) = fields.remove(from) {
                fields.insert(to.into(), value);
            }
        }
        report
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn record(
        &mut self,
        s: &Snapshot,
        started: Instant,
        ready: Option<Instant>,
        expired: bool,
    ) {
        let decoded = [&s.programme_output, &s.preview_output]
            .map(|r| r.as_ref().is_some_and(|bus| bus.proxy.is_some()));
        let n = if s.inputs[1].is_some() { 2 } else { 1 };
        self.record_images(
            (s.inspection.epoch, s.inspection.tick),
            s.return_timing.as_ref(),
            &decoded[..n],
            s.reply_bytes,
            (started, ready),
            expired,
        );
    }

    // Match all three intervals to one gap. A delayed UI can hold a
    // decoded picture even when the recorder and link reply quickly.
    fn slow_gap(&self) -> Option<String> {
        let (a, b) = self
            .0
            .iter()
            .zip(self.0.iter().skip(1))
            .max_by_key(|(a, b)| b.received.duration_since(a.received))?;
        if b.received.duration_since(a.received) < Duration::from_millis(100) {
            return None;
        }
        let (start, ready) = b.interactive?;
        let ms = |from: Instant, to: Instant| {
            to.checked_duration_since(from)
                .map(|v| v.as_secs_f64() * 1000.)
        };
        Some(format!(
            "\nLongest gap → tick {}  ·  Before request {:.1} ms  ·  Request + decode {:.1} ms  ·  UI pickup {:.1} ms",
            b.tick,
            ms(a.received, start)?,
            ms(start, ready)?,
            ms(ready, b.received)?
        ))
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

    fn summary(&self, interval: Duration) -> Option<Summary> {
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
        let adjacent = self.0.iter().zip(self.0.iter().skip(1));
        // The first reply establishes the start of the observation window.
        // Count changes, not the distance between sampled recorder ticks.
        let seconds = self
            .0
            .back()?
            .received
            .duration_since(first.received)
            .as_secs_f64();
        let rate = |count: usize| (seconds > 0.).then(|| count as f64 / seconds);
        let fresh = adjacent
            .clone()
            .filter(|(a, b)| {
                !b.expired && b.tick > a.tick && b.decoded[0] && (!b.dual || b.decoded[1])
            })
            .count();
        let decoded = |index: usize| self.0.iter().filter(|s| s.decoded[index]).count();
        let reply_bytes: usize = self.0.iter().map(|s| s.reply_bytes).sum();
        Some(Summary {
            expired_replies: self.0.iter().filter(|s| s.expired).count(),
            replies_per_second: rate(n - 1),
            fresh_sets_per_second: rate(fresh),
            reply_bytes,
            observed_reply_bps: rate((reply_bytes - first.reply_bytes) * 8),
            unsampled_ticks: adjacent
                .clone()
                .map(|(a, b)| b.tick.saturating_sub(a.tick).saturating_sub(1))
                .fold(0, u64::saturating_add),
            target_reply_bps: (reply_bytes as u128 * 8_000_000_000)
                .div_ceil(n as u128 * interval.as_nanos()) as u64,
            output_age: Age::from_samples(self.0.iter().filter_map(|s| s.age_bound_us)),
            before_next_reply: Age::from_samples(adjacent.clone().filter_map(|(a, b)| {
                let gap = b
                    .received
                    .duration_since(a.received)
                    .as_nanos()
                    .div_ceil(1000);
                a.age_bound_us?.checked_add(gap.try_into().ok()?)
            })),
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
            longest_gap_us: adjacent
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
                .filter(|&&t| u128::from(t) > interval.as_micros())
                .count(),
        })
    }

    pub fn label(&self, cadence: Cadence) -> Option<(String, bool)> {
        let interval = cadence.interval();
        let pacing = if matches!(cadence, Cadence::Aligned) {
            "phase target"
        } else {
            "target"
        };
        let s = self.summary(interval)?;
        let gap = self.slow_gap().unwrap_or_default();
        let fresh = s
            .fresh_sets_per_second
            .map_or_else(String::new, |n| format!("   {n:.1} fresh/s"));
        let preview = s
            .preview_decoded
            .map_or_else(String::new, |n| format!("   Preview {n}/{}", s.samples));
        let age = s.output_age.map_or_else(String::new, |age| {
            format!(
                "\nOutput boundary → desk   ·   p95 ≤ {} ms   ·   Peak ≤ {} ms   ·   {} timed",
                age.p95_upper_us.div_ceil(1000),
                age.max_upper_us.div_ceil(1000),
                age.samples
            )
        });
        let expired = if s.expired_replies == 0 {
            String::new()
        } else {
            format!("  ·  Expired {}", s.expired_replies)
        };
        let warn = s.expired_replies > 0
            || s.programme_decoded < s.samples
            || s.preview_decoded.is_some_and(|n| n < s.samples)
            || u128::from(s.p95_us) > interval.as_micros()
            || s.longest_gap_us
                .is_some_and(|gap| u128::from(gap) >= Progress::LIMIT.as_micros());
        Some((
            format!(
                "Proxy {pacing} {} Hz{fresh}  ·  p95 {} ms  ·  Peak {} ms  ·  Gap {}  ·  Programme {}/{}{preview} decoded  ·  Repeats {}{expired}{age}{gap}",
                1000 / interval.as_millis(),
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
    pub fn measure(&self, count: usize, expected: Option<u64>, cadence: Cadence) -> Result<()> {
        let interval = cadence.interval();
        ensure!(
            (2..=LIMIT).contains(&count),
            "choose 2–{LIMIT} picture samples"
        );
        let connected = Instant::now();
        let first = self.sample()?;
        first.check_epoch(expected)?;
        let setup_us = connected.elapsed().as_micros();
        let mut progress = Progress::new(true, cadence);
        let mut adjustments = 0;
        progress.observe_sample(&first, connected);
        let next = cadence.next(first.return_timing.as_ref(), connected.elapsed());
        std::thread::sleep(next.saturating_sub(connected.elapsed()));
        for i in 0..count {
            let start = Instant::now();
            let s = self.sample()?;
            first.check_run(&s)?;
            ensure!(progress.observe_sample(&s, start), "backwards monitor tick");
            progress.record(&s, start, None);
            if i + 1 < count {
                let next = cadence.next(s.return_timing.as_ref(), start.elapsed());
                adjustments += usize::from(next != interval);
                std::thread::sleep(next.saturating_sub(start.elapsed()));
            }
        }
        println!(
            "{}",
            serde_json::json!({
                "setup_us":setup_us, "picture_requests":progress.delivery.summary(interval), "clock_confirmed":!progress.stale(),
                "interval_ms":interval.as_millis(),"align50":matches!(cadence,Cadence::Aligned),
                "phase_adjustments":adjustments
            })
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_phase_keeps_lookback_in_age_and_rejects_stalled_clock() {
        let t = ReturnTiming {
            service_us: 2000,
            boundary_us: 32000,
        };
        let elapsed = Duration::from_millis(4);
        let interval = |n| {
            Cadence::Aligned
                .next_after(Some(&t), elapsed, n)
                .as_millis()
        };
        assert_eq!([interval(0), interval(1), interval(2)], [20, 17, 20]);
        assert_eq!(t.age_bound(4000), Some(34002));
    }

    #[test]
    fn phase_correction_is_bounded_and_ignores_untrusted_or_old_samples() {
        let elapsed = Duration::from_millis(10);
        let period = |age, service, elapsed| {
            Cadence::Aligned
                .next(
                    Some(&ReturnTiming {
                        boundary_us: age,
                        service_us: service,
                    }),
                    elapsed,
                )
                .as_micros()
        };
        assert_eq!(period(5000, 5000, elapsed), 24_000);
        assert_eq!(period(9000, 5000, elapsed), 20_000);
        assert_eq!(period(10000, 5000, elapsed), 19_000);
        assert_eq!(period(15000, 5000, elapsed), 17_000);
        assert_eq!(period(24000, 5000, elapsed), 24_000);
        assert_eq!(period(25000, 5000, elapsed), 20_000);
        assert_eq!(period(4000, 5000, elapsed), 20_000);
        assert_eq!(period(16000, 11000, elapsed), 20_000);
        assert_eq!(period(8000, 5000, elapsed * 2), 20_000);
        assert_eq!(Cadence::Aligned.next(None, elapsed), elapsed * 2);
    }
    use crate::remote::PICTURE_INTERVAL;

    #[test]
    fn advancing_but_old_outputs_need_two_fresh_samples_to_recover() {
        let mut s = crate::decode(include_bytes!("../../monitor-example.json")).unwrap();
        let mut progress = Progress::new(true, Cadence::Normal);
        let now = Instant::now();
        for (us, stale) in [
            (0, false),
            (600_000, true),
            (700_000, true),
            (0, true),
            (0, false),
        ] {
            if progress.last.is_none() {
                progress.observe_sample(&s, now);
            }
            s.inspection.tick += 1;
            s.return_timing = Some(ReturnTiming {
                boundary_us: us,
                service_us: 0,
            });
            assert!(progress.observe_sample(&s, now));
            assert_eq!(progress.stale(), stale);
        }
        // Even a repeated publication can reveal earlier unknown age.
        s.return_timing.as_mut().unwrap().boundary_us = 600_000;
        assert!(progress.observe_sample(&s, now));
        assert!(progress.stale());
        s.return_timing = None;
        assert!(progress.observe_sample(&s, now));
        assert!(progress.stale());
    }

    #[test]
    fn return_age_charges_all_unknown_transit_to_the_response() {
        let t = ReturnTiming {
            service_us: 8_000,
            boundary_us: 17_000,
        };
        assert_eq!(t.age_bound(12_000), Some(21_002));
        assert_eq!(t.age_bound(7_999), None);
        assert_eq!(t.age_bound(u64::MAX), None);
    }

    #[test]
    fn window_evicts_gaps_and_separates_missing_buses_from_repeated_ticks() {
        let mut window = Window::default();
        let base = Instant::now();
        let sample = |i: u64| Sample {
            interactive: (i == 1).then_some((
                base + Duration::from_millis(40),
                base + Duration::from_millis(52),
            )),
            expired: i == 3,
            reply_bytes: 20_000,
            epoch: 1,
            tick: i.max(1),
            dual: true,
            received: base + Duration::from_millis(if i == 0 { 0 } else { 600 + i * 40 }),
            decoded: [true, i != 2],
            elapsed_us: i * 1000,
            age_bound_us: (i != 2 && i > 0).then_some(i * 1000 + 5_000),
        };
        for i in 0..100 {
            window.push(sample(i));
        }
        let s = window.summary(PICTURE_INTERVAL).unwrap();
        assert_eq!(s.target_reply_bps, 4_000_000);
        assert_eq!(
            window
                .summary(Duration::from_millis(20))
                .unwrap()
                .target_reply_bps,
            8_000_000
        );
        assert_eq!(
            (s.programme_decoded, s.preview_decoded, s.repeats),
            (100, Some(99), 1)
        );
        assert_eq!(s.longest_gap_us, Some(640_000));
        let gap = window.slow_gap().unwrap();
        assert!(
            gap.contains("Before request 40.0 ms")
                && gap.contains("decode 12.0 ms")
                && gap.contains("UI pickup 588.0 ms")
        );
        assert!((s.observed_reply_bps.unwrap() * 4.56 - 99. * 20_000. * 8.).abs() < 1e-6);
        assert_eq!(s.unsampled_ticks, 0);
        assert!((s.replies_per_second.unwrap() * 4.56 - 99.).abs() < 1e-9);
        assert_eq!(s.expired_replies, 1);
        assert!((s.fresh_sets_per_second.unwrap() * 4.56 - 96.).abs() < 1e-9);
        window.push(sample(100));
        assert!(window.slow_gap().is_none());
        let s = window.summary(PICTURE_INTERVAL).unwrap();
        let held = s.before_next_reply.unwrap();
        assert_eq!((held.samples, held.max_upper_us), (98, 144_000));
        assert_eq!(
            window
                .summary(Duration::from_millis(20))
                .unwrap()
                .over_interval,
            80
        );
        assert_eq!((s.p50_us, s.p95_us, s.over_interval), (50_000, 95_000, 60));
        let age = s.output_age.unwrap();
        assert_eq!(
            (age.samples, age.p95_upper_us, age.max_upper_us),
            (99, 101_000, 105_000)
        );
        assert_eq!((s.longest_gap_us, s.repeats), (Some(40_000), 0));
        window.push(Sample {
            tick: 105,
            ..sample(101)
        });
        assert_eq!(window.summary(PICTURE_INTERVAL).unwrap().unsampled_ticks, 4);
        window.push(Sample {
            epoch: 2,
            dual: false,
            age_bound_us: None,
            ..sample(1)
        });
        let s = window.summary(PICTURE_INTERVAL).unwrap();
        assert!(s.output_age.is_none());
        assert_eq!(s.fresh_sets_per_second, None);
        assert_eq!(
            (s.samples, s.preview_decoded, s.longest_gap_us),
            (1, None, None)
        );
    }
}
