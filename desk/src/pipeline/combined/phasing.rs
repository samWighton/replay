use super::{PERIOD, Report, Timing};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Distribution {
    first_camera: usize,
    publish: Stats,
    capture: Stats,
}

#[derive(Deserialize)]
struct Stats {
    start_us: [u64; 3],
    elapsed_us: [u64; 3],
    finish_us: [u64; 3],
    late: usize,
}

#[test]
fn spread_is_bounded_and_each_camera_group_must_match_the_global_peak() {
    let mut r = super::tests::fixture();
    r.shards = 4;
    r.hq_phase_us = 500;
    r.hq_spread_us = 1200;
    assert!(!r.valid_phasing());
    let stats = || Stats {
        start_us: [1700; 3],
        elapsed_us: [300; 3],
        finish_us: [2000; 3],
        late: 0,
    };
    r.hq_distribution = Some(
        (0..4)
            .map(|i| Distribution {
                first_camera: i * 2,
                publish: stats(),
                capture: stats(),
            })
            .collect(),
    );
    assert!(r.valid_phasing() && r.valid_distribution());
    assert_eq!(r.shard_shift(5), 800);
    r.hq_distribution.as_mut().unwrap()[3].publish.start_us[0] = 1699;
    assert!(!r.valid_distribution());
    r.hq_distribution.as_mut().unwrap()[3].publish.start_us[0] = 1700;
    r.capture_finish_us.samples[26] = 2001;
    assert!(!r.valid_distribution());
    r.hq_spread_us = u64::MAX;
    assert!(!r.valid_phasing());
}

impl Stats {
    fn valid(&self, phase: u64, n: usize) -> bool {
        self.start_us.is_sorted()
            && self.elapsed_us.is_sorted()
            && self.finish_us.is_sorted()
            && self.start_us[0] >= phase
            && (0..3).all(|i| {
                self.finish_us[i] >= self.start_us[i] && self.finish_us[i] >= self.elapsed_us[i]
            })
            && self.late <= n
            && (self.finish_us[2] >= PERIOD) == (self.late != 0)
    }
}

impl Report {
    pub(super) fn valid_capture_order(&self) -> bool {
        if self.desk.finish_us.capture_first || self.proxy_finish_us.capture_first {
            return false;
        }
        let timing = &self.capture_finish_us;
        !timing.capture_first
            || self.ingest_finish_us.as_ref().is_some_and(|attempts| {
                timing
                    .slowest_shards
                    .iter()
                    .flatten()
                    .all(|t| t.through_us[1] <= attempts[t.source])
            })
    }
    pub(super) fn shard_tip(&self, lane: usize) -> Option<String> {
        let phase = match lane {
            2 => self.hq_phase_us,
            3 => self.capture_phase_us.unwrap_or(self.hq_phase_us),
            _ => return None,
        };
        let mut tip = String::from("All turns · Phase / p95 work / peak finish (ms) · Late");
        let ms = |n: u64| n as f64 / 1000.;
        let angle = |n: usize| char::from(b'A' + n as u8);
        for row in self.hq_distribution.as_ref()? {
            let first = row.first_camera;
            let last = first + 8 / self.shards - 1;
            let name = if first == last {
                angle(first).to_string()
            } else {
                format!("{}–{}", angle(first), angle(last))
            };
            let stats = if lane == 2 {
                &row.publish
            } else {
                &row.capture
            };
            tip.push_str(&format!(
                "\n{name}   +{:.3} / {:.3} / +{:.3}   ·   {}",
                ms(phase + self.shard_shift(first)),
                ms(stats.elapsed_us[1]),
                ms(stats.finish_us[2]),
                stats.late
            ));
        }
        Some(tip)
    }

    pub(super) fn valid_phasing(&self) -> bool {
        let latest = self
            .hq_phase_us
            .max(self.capture_phase_us.unwrap_or_default());
        latest.saturating_add(self.hq_spread_us) <= 10_000
            && (self.hq_spread_us == 0 || self.shards > 1 && self.hq_distribution.is_some())
    }

    pub(super) fn shard_shift(&self, camera: usize) -> u64 {
        let shard = camera / (8 / self.shards);
        self.hq_spread_us * shard as u64 / (self.shards - 1).max(1) as u64
    }

    pub(super) fn valid_distribution(&self) -> bool {
        let Some(rows) = &self.hq_distribution else {
            return true;
        };
        let capture = self.capture_phase_us.unwrap_or(self.hq_phase_us);
        if rows.len() != self.shards
            || !rows.iter().enumerate().all(|(i, row)| {
                let first = i * 8 / self.shards;
                let shift = self.shard_shift(first);
                row.first_camera == first
                    && row.publish.valid(self.hq_phase_us + shift, self.frames)
                    && row.capture.valid(capture + shift, self.frames)
            })
        {
            return false;
        }
        let valid = |timing: &Timing, phase: u64, stats: fn(&Distribution) -> &Stats| {
            let late = timing.late.len();
            rows.iter().all(|s| stats(s).late <= late)
                && rows.iter().map(|s| stats(s).late).sum::<usize>() >= late
                && rows.iter().map(|s| stats(s).finish_us[2]).max()
                    == timing.samples.iter().copied().max()
                && timing
                    .slowest_shards
                    .iter()
                    .flatten()
                    .all(|t| t.start_us >= phase + self.shard_shift(t.first_camera))
        };
        valid(&self.publisher_finish_us, self.hq_phase_us, |s| &s.publish)
            && valid(&self.capture_finish_us, capture, |s| &s.capture)
    }
}
