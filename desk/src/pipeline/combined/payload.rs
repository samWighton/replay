//! Offline FIFO estimate for complete local JPEG sets. This is not a
//! receiver measurement and never contributes to the local pass verdict.
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Link {
    #[serde(flatten)]
    solo: Model,
    outbound_24mbps: Option<Shared>,
}

#[derive(Deserialize)]
struct Shared {
    burst: Model,
    paced: Model,
}

impl Link {
    pub(super) fn valid(&self, frames: usize, complete: usize, ready: &[u64]) -> bool {
        self.solo.valid(frames, complete, ready)
            && self.outbound_24mbps.as_ref().is_none_or(|shared| {
                let models = [&self.solo, &shared.burst, &shared.paced];
                models[1..].iter().all(|model| {
                    model.valid(frames, complete, ready) && model.includes_load(&self.solo, true)
                }) && Self::same_batches(models)
            })
    }

    // Changing speed or traffic can change which source is worst,
    // but not the bytes in that source's final group.
    fn same_batches(models: [&Model; 3]) -> bool {
        let peaks = models
            .iter()
            .flat_map(|m| &m.rates)
            .filter_map(|r| r.peak.as_ref());
        peaks.clone().all(|a| {
            peaks
                .clone()
                .all(|b| a.source != b.source || a.batch_bits == b.batch_bits)
        })
    }

    pub(super) fn has_comparison(&self) -> bool {
        self.outbound_24mbps.is_some()
    }

    pub(super) fn extends_cameras(&self, cameras: &Self) -> bool {
        // Return-only turns change the percentile denominator, but
        // cannot erase a camera deadline miss or reduce the maximum.
        self.has_comparison() == cameras.has_comparison()
            && (0..3).all(|i| {
                self.selected(i)
                    .0
                    .includes_load(cameras.selected(i).0, false)
            })
    }

    pub(super) fn selected(&self, case: usize) -> (&Model, &'static str) {
        match (&self.outbound_24mbps, case) {
            (Some(s), 1) => (&s.burst, "Burst +24"),
            (Some(s), 2) => (&s.paced, "Paced +24"),
            _ => (&self.solo, "JPEG only"),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Model {
    rates: [Rate; 5],
    minimum_20ms_mbps: Option<u64>,
    minimum_40ms_mbps: Option<u64>,
}

#[derive(Deserialize)]
struct Rate {
    peak: Option<Peak>,
    mbps: u64,
    late_20ms: usize,
    late_40ms: usize,
    p95_us: u64,
    max_us: u64,
}

#[derive(Deserialize)]
struct Peak {
    source: usize,
    batch_bits: u64,
    queued_bits: u64,
}

impl Peak {
    fn valid(&self, rate: &Rate, ready: &[u64]) -> bool {
        let Some(&release) = ready.get(self.source) else {
            return false;
        };
        if self.batch_bits == 0 || !self.batch_bits.is_multiple_of(8) {
            return false;
        }
        let finish = u128::from(release) * u128::from(rate.mbps)
            + u128::from(self.batch_bits)
            + u128::from(self.queued_bits);
        finish.div_ceil(u128::from(rate.mbps)) == u128::from(rate.max_us)
            && (finish >= 20_000 * u128::from(rate.mbps)) == (rate.late_20ms > 0)
            && (finish >= 40_000 * u128::from(rate.mbps)) == (rate.late_40ms > 0)
    }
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
    pub(super) fn late(&self, index: usize) -> bool {
        self.rates[index % self.rates.len()].late_20ms > 0
    }

    pub(super) fn warning(&self, index: usize, local_late: bool) -> Option<String> {
        let count = self.rates[index % self.rates.len()].late_20ms;
        if count == 0 {
            return None;
        }
        let reason = if local_late {
            "JPEG already late".to_owned()
        } else if let Some(rate) = self.minimum_20ms_mbps {
            format!("Min {rate} Mb/s")
        } else {
            "No pass ≤1000 Mb/s".to_owned()
        };
        Some(format!("Model: {count} late at 20 ms · {reason}"))
    }

    // Adding traffic to the same FIFO cannot make any JPEG finish
    // earlier. Neither of the two sharing patterns dominates the other.
    fn includes_load(&self, solo: &Self, same_length: bool) -> bool {
        self.minimum_20ms_mbps.unwrap_or(1001) >= solo.minimum_20ms_mbps.unwrap_or(1001)
            && self.minimum_40ms_mbps.unwrap_or(1001) >= solo.minimum_40ms_mbps.unwrap_or(1001)
            && self.rates.iter().zip(&solo.rates).all(|(a, b)| {
                a.late_20ms >= b.late_20ms
                    && a.late_40ms >= b.late_40ms
                    && (!same_length || a.p95_us >= b.p95_us)
                    && a.max_us >= b.max_us
            })
    }

    pub(super) fn valid(&self, frames: usize, complete: usize, ready: &[u64]) -> bool {
        // A nonempty final JPEG still needs wire time after its release.
        // A late local reply cannot be repaired by a higher link rate.
        let mut local = [0usize; 2];
        let mut latest = 0;
        for &us in ready {
            local[0] += usize::from(us >= 20_000);
            local[1] += usize::from(us >= 40_000);
            latest = latest.max(us);
        }
        let near = self.minimum_20ms_mbps.unwrap_or(1001);
        let far = self.minimum_40ms_mbps.unwrap_or(1001);
        complete == frames
            && ready.len() == frames
            && (local[0] == 0 || self.minimum_20ms_mbps.is_none())
            && (local[1] == 0 || self.minimum_40ms_mbps.is_none())
            && (1..=near).contains(&far)
            && self.minimum_20ms_mbps.is_none_or(|v| v <= 1000)
            && self.minimum_40ms_mbps.is_none_or(|v| v <= 1000)
            && self
                .rates
                .iter()
                .zip([50, 75, 100, 150, 250])
                .all(|(r, mbps)| {
                    r.mbps == mbps
                        && r.late_20ms >= local[0]
                        && r.late_40ms >= local[1]
                        && r.max_us > latest
                        && r.peak.as_ref().is_none_or(|p| p.valid(r, ready))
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

    fn duration(us: u64) -> String {
        if us >= 1_000_000 {
            format!("{:.3} s", us as f64 / 1_000_000.)
        } else {
            format!("{:.3} ms", us as f64 / 1000.)
        }
    }

    pub(super) fn peak(&self, index: usize) -> Option<(usize, String, bool)> {
        let r = &self.rates[index % self.rates.len()];
        let p = r.peak.as_ref()?;
        Some((
            p.source,
            format!("K  Peak {} ›", Self::duration(r.max_us)),
            r.late_20ms > 0,
        ))
    }

    pub(super) fn summary(&self, index: usize, source: usize, ready: u64) -> String {
        let r = &self.rates[index % self.rates.len()];
        if let Some(p) = &r.peak
            && p.source == source
        {
            let ms = |bits: u64| bits as f64 / r.mbps as f64 / 1000.;
            let queue = if ms(p.queued_bits) >= 1000. {
                format!("{:.3} s", ms(p.queued_bits) / 1000.)
            } else {
                format!("{:.3} ms", ms(p.queued_bits))
            };
            return format!(
                "L  Model {} Mb/s › · last {:.3} + queue {queue} + send {:.3} ms",
                r.mbps,
                ready as f64 / 1000.,
                ms(p.batch_bits)
            );
        }
        format!(
            "L  Model {} Mb/s › · p95 {} · Late 20/40 ms: {} / {}",
            r.mbps,
            Self::duration(r.p95_us),
            r.late_20ms,
            r.late_40ms
        )
    }
    pub(super) fn tip(&self) -> String {
        let rate = |v: Option<u64>| {
            v.map_or_else(|| "no pass through 1000".to_string(), |v| v.to_string())
        };
        format!(
            "Payload model · Minimum Mbit/s for all sets: {} at 20 ms, {} at 40 ms",
            rate(self.minimum_20ms_mbps),
            rate(self.minimum_40ms_mbps)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_shared_traffic_never_improves_on_the_underlying_trace() {
        let base = serde_json::json!({
            "minimum_20ms_mbps":50,"minimum_40ms_mbps":40,
            "rates":([50,75,100,150,250].map(|mbps|serde_json::json!({
                "mbps":mbps,"late_20ms":0,"late_40ms":0,"max_us":18000,"p95_us":12000
            })))
        });
        let old: Link = serde_json::from_value(base.clone()).unwrap();
        let samples = [6000; 150];
        assert!(old.valid(150, 150, &samples));
        let mut delayed = samples;
        delayed[11] = 18_000;
        assert!(!old.valid(150, 150, &delayed));
        assert!(!old.has_comparison());
        let mut longer: Link = serde_json::from_value(base.clone()).unwrap();
        longer.solo.rates[4].p95_us -= 100;
        assert!(longer.extends_cameras(&old));
        longer.solo.rates[4].max_us -= 1;
        assert!(!longer.extends_cameras(&old));
        let mut input = base.clone();
        input["outbound_24mbps"] = serde_json::json!({"burst":base,"paced":base});
        input["outbound_24mbps"]["burst"]["rates"][0]["max_us"] = 19000.into();
        let mut link: Link = serde_json::from_value(input).unwrap();
        assert!(link.valid(150, 150, &samples));
        assert_eq!(link.selected(1).0.rates[0].max_us, 19000);
        assert_eq!(link.selected(2).0.rates[0].max_us, 18000);
        let peak = |batch_bits| Peak {
            source: 5,
            batch_bits,
            queued_bits: 600_000 - batch_bits,
        };
        link.solo.rates[0].peak = Some(peak(500_000));
        link.outbound_24mbps.as_mut().unwrap().paced.rates[0].peak = Some(peak(500_008));
        assert!(!link.valid(150, 150, &samples));
        link.outbound_24mbps.as_mut().unwrap().paced.rates[0].peak = Some(peak(500_000));
        assert!(link.valid(150, 150, &samples));
        // Still ordered and below the deadline, but impossible for
        // the same local replies with extra traffic ahead of them.
        link.outbound_24mbps.as_mut().unwrap().paced.rates[4].max_us = 17999;
        assert!(!link.valid(150, 150, &samples));
    }

    #[test]
    fn rounded_last_bit_is_not_an_exact_deadline_test() {
        let mut model = Model {
            minimum_20ms_mbps: Some(100),
            minimum_40ms_mbps: Some(50),
            rates: [50, 75, 100, 150, 250].map(|mbps| Rate {
                peak: None,
                mbps,
                late_20ms: usize::from(mbps < 100),
                late_40ms: 0,
                p95_us: 18000,
                max_us: 20000,
            }),
        };
        let ready = [10_000; 150];
        assert!(model.valid(150, 150, &ready));
        assert!(model.warning(2, false).is_none());
        assert!(model.warning(1, false).unwrap().contains("Min 100 Mb/s"));
        assert!(model.warning(1, true).unwrap().contains("already late"));
        assert!(!model.valid(150, 149, &ready));
        model.rates[2].peak = Some(Peak {
            source: 149,
            batch_bits: 900000,
            queued_bits: 99999,
        });
        assert!(model.valid(150, 150, &ready));
        model.rates[2].peak.as_mut().unwrap().queued_bits += 1;
        assert!(!model.valid(150, 150, &ready));
        let p = model.rates[2].peak.as_mut().unwrap();
        p.queued_bits -= 1;
        p.source = 150;
        assert!(!model.valid(150, 150, &ready));
        model.rates[2].peak = None;
        model.rates[2].max_us = 20001;
        assert!(!model.valid(150, 150, &ready));
        model.rates[2].max_us = 20000;
        model.minimum_20ms_mbps = None;
        assert!(!model.valid(150, 150, &ready));
    }
}
