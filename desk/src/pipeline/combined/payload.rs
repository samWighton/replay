//! Offline FIFO estimate for complete local JPEG sets. This is not a
//! receiver measurement and never contributes to the local pass verdict.
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Model {
    rates: [Rate; 5],
    minimum_20ms_mbps: Option<u64>,
    minimum_40ms_mbps: Option<u64>,
}

#[derive(Deserialize)]
struct Rate {
    mbps: u64,
    late_20ms: usize,
    late_40ms: usize,
    p95_us: u64,
    max_us: u64,
}
impl Rate {
    // Durations round up. An exact 20000 in the report might represent
    // a finish just inside the strict boundary before rounding.
    fn consistent(&self, frames: usize, late: usize, limit: u64) -> bool {
        let agrees = |value, missed| {
            if missed {
                value >= limit
            } else {
                value <= limit
            }
        };
        agrees(self.max_us, late > 0) && agrees(self.p95_us, late > frames / 20)
    }
}

impl Model {
    pub(super) fn valid(&self, frames: usize, complete: usize) -> bool {
        let near = self.minimum_20ms_mbps.unwrap_or(1001);
        let far = self.minimum_40ms_mbps.unwrap_or(1001);
        complete == frames
            && (1..=near).contains(&far)
            && self.minimum_20ms_mbps.is_none_or(|v| v <= 1000)
            && self.minimum_40ms_mbps.is_none_or(|v| v <= 1000)
            && self
                .rates
                .iter()
                .zip([50, 75, 100, 150, 250])
                .all(|(r, mbps)| {
                    r.mbps == mbps
                        && r.late_40ms <= r.late_20ms
                        && r.late_20ms <= frames
                        && r.p95_us > 0
                        && r.p95_us <= r.max_us
                        && (r.late_20ms == 0) == (mbps >= near)
                        && (r.late_40ms == 0) == (mbps >= far)
                        && r.consistent(frames, r.late_20ms, 20_000)
                        && r.consistent(frames, r.late_40ms, 40_000)
                })
            && self.rates.windows(2).all(|p| {
                p[0].late_20ms >= p[1].late_20ms
                    && p[0].late_40ms >= p[1].late_40ms
                    && p[0].max_us >= p[1].max_us
                    && p[0].p95_us >= p[1].p95_us
            })
    }

    pub(super) fn summary(&self, index: usize) -> String {
        let r = &self.rates[index % self.rates.len()];
        format!(
            "L  Model {} Mbit/s ›   ·   Last bit p95 {:.2} ms   ·   Sets late: {} at 20 ms, {} at 40 ms",
            r.mbps,
            r.p95_us as f64 / 1000.,
            r.late_20ms,
            r.late_40ms
        )
    }
    pub(super) fn tip(&self) -> String {
        let rate = |v: Option<u64>| v.map_or_else(|| ">1000".to_string(), |v| v.to_string());
        format!(
            "JPEG payload only · Minimum Mbit/s for all sets: {} at 20 ms, {} at 40 ms",
            rate(self.minimum_20ms_mbps),
            rate(self.minimum_40ms_mbps)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_last_bit_is_not_an_exact_deadline_test() {
        let mut model = Model {
            minimum_20ms_mbps: Some(100),
            minimum_40ms_mbps: Some(50),
            rates: [50, 75, 100, 150, 250].map(|mbps| Rate {
                mbps,
                late_20ms: usize::from(mbps < 100),
                late_40ms: 0,
                p95_us: 18000,
                max_us: 20000,
            }),
        };
        assert!(model.valid(150, 150));
        assert!(!model.valid(150, 149));
        model.rates[2].max_us = 20001;
        assert!(!model.valid(150, 150));
        model.rates[2].max_us = 20000;
        model.minimum_20ms_mbps = None;
        assert!(!model.valid(150, 150));
    }
}
