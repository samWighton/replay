//! Keep current faults visible while Engineering scrolls through evidence.
use super::{AMBER, Input, MUTED, Snapshot};
use gpui::{div, prelude::*, rgb};

#[derive(serde::Deserialize)]
pub(super) struct IoTiming {
    reads: Direction,
    writes: Direction,
}

#[derive(serde::Deserialize)]
struct Direction {
    pending: u64,
    oldest_us: Option<u64>,
    slow: Option<Slow>,
}

#[derive(serde::Deserialize)]
struct Slow {
    count: u64,
    peak_us: u64,
    prior_poll_us: u64,
}

impl IoTiming {
    fn directions(&self) -> [(&'static str, &Direction); 2] {
        [("Reads", &self.reads), ("Writes", &self.writes)]
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        for (_, d) in self.directions() {
            anyhow::ensure!(
                d.pending <= 24
                    && (d.pending > 0) == d.oldest_us.is_some()
                    && d.slow.as_ref().is_none_or(|s| s.count > 0
                        && s.peak_us >= 20_000
                        && s.prior_poll_us <= s.peak_us),
                "inconsistent I/O timing"
            );
        }
        Ok(())
    }

    pub fn history(&self) -> impl Iterator<Item = gpui::Div> + '_ {
        self.directions().into_iter().filter_map(|(label, d)| {
            let s = d.slow.as_ref()?;
            Some(div().text_sm().text_color(rgb(MUTED)).child(format!(
                "{label} ≥20 ms: {}   ·   Session peak {:.1} ms   ·   Prior poll at +{:.1} ms",
                s.count,
                s.peak_us as f64 / 1000.,
                s.prior_poll_us as f64 / 1000.
            )))
        })
    }
}

#[derive(serde::Deserialize, PartialEq)]
pub(super) struct IngestTiming {
    pub publication_offset: u64,
    pub capture_lag: u64,
}

impl IngestTiming {
    pub fn validate(&self, delay: u64) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.capture_lag <= 1800
                && self.publication_offset < self.capture_lag
                && (delay == 0 || (self.capture_lag + 2..=1800).contains(&delay)),
            "invalid external ingest timing"
        );
        Ok(())
    }

    pub fn budget(&self, delay: u64) -> String {
        use crate::operator::seconds;
        let after = if delay == 0 {
            String::new()
        } else {
            format!(
                "   ·   {} from sample to feed",
                seconds(delay - self.capture_lag)
            )
        };
        format!(
            "HQ schedule   /   Publish +{}   ·   Sample {} ms later{after}",
            seconds(self.publication_offset),
            (self.capture_lag - self.publication_offset) * 20
        )
    }
}

impl Input {
    fn capture_alert(&self) -> Option<String> {
        if let Some(h) = &self.capture
            && h.consecutive_gaps > 0
        {
            let cause = h
                .last_run
                .as_ref()
                .map_or_else(|| "capture".into(), |run| run.cause.replace('_', " "));
            return Some(format!("{cause} gap · {} consecutive", h.consecutive_gaps));
        }
        self.pressure.capture_block().map(str::to_owned)
    }
}

impl Snapshot {
    fn current_faults(&self) -> Vec<String> {
        let mut alerts = Vec::new();
        for (name, report) in [
            ("Programme", &self.programme_output),
            ("Preview", &self.preview_output),
        ] {
            if let Some(report) = report {
                if let Some(fault) = report.latest_fault() {
                    alerts.push(format!("{name} {fault}"));
                }
                if report.proxy_missing {
                    alerts.push(format!("{name} proxy unavailable"));
                }
            }
        }
        for input in self.inputs.iter().flatten() {
            let name = self.camera(&input.source);
            if let Some(fault) = input.capture_alert() {
                alerts.push(format!("{name} {fault}"));
            }
            if let Some(backlog) = &input.pressure.backlog
                && backlog.overdue > 0
            {
                alerts.push(format!("{name} overdue deliveries: {}", backlog.overdue));
            }
        }
        if let Some(io) = &self.io_timing {
            for (label, d) in io.directions() {
                if let Some(us) = d.oldest_us
                    && us >= 20_000
                {
                    alerts.push(format!(
                        "{label}: {} pending · oldest {:.1} ms",
                        d.pending,
                        us as f64 / 1000.
                    ));
                }
            }
        }
        alerts
    }

    pub(super) fn engineering_alert(&self) -> Option<gpui::Div> {
        let faults = self.current_faults();
        let gaps = self.feed_warning(false);
        if faults.is_empty() && gaps.is_none() {
            return None;
        }
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .text_sm()
                .text_color(rgb(AMBER))
                .when(!faults.is_empty(), |el| {
                    el.child(faults.join("     /     "))
                })
                .children(gaps),
        )
    }

    pub(super) fn session_totals(&self) -> gpui::Div {
        div().text_sm().text_color(rgb(MUTED)).child(format!(
            "Session totals   /   Misses {}   ·   Capture gaps {}   ·   Late outputs {}   ·   Telemetry drops {}",
            self.misses, self.capture_gaps, self.late_outputs, self.dropped
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_outstanding_slow_transfers_raise_an_alert() {
        let mut sample: serde_json::Value =
            serde_json::from_slice(include_bytes!("../monitor-example.json")).unwrap();
        sample["io_timing"] = serde_json::json!({
            "reads":{"pending":1,"oldest_us":19999,"slow":{"count":3,"peak_us":54000,"prior_poll_us":8000}},
            "writes":{"pending":2,"oldest_us":20000}
        });
        let decode = |s: &serde_json::Value| crate::decode(&serde_json::to_vec(s).unwrap());
        let view = decode(&sample).unwrap();
        let faults = view.current_faults();
        assert!(!faults.iter().any(|s| s.starts_with("Reads:")));
        assert!(
            faults
                .iter()
                .any(|s| s == "Writes: 2 pending · oldest 20.0 ms")
        );
        assert_eq!(view.io_timing.unwrap().history().count(), 1);
        sample["io_timing"]["writes"]["pending"] = 0.into();
        assert!(decode(&sample).is_err());
        sample["io_timing"]["writes"]["oldest_us"] = serde_json::Value::Null;
        assert!(decode(&sample).is_ok());
        sample["io_timing"]["reads"]["slow"]["prior_poll_us"] = 54001.into();
        assert!(decode(&sample).is_err());
    }

    #[test]
    fn a_missing_proxy_is_not_a_bus_miss_and_old_gaps_are_not_current() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.programme_output.as_mut().unwrap().proxy_missing = true;
        let faults = s.current_faults();
        assert!(faults.iter().any(|f| f == "Programme proxy unavailable"));
        assert!(!faults.iter().any(|f| f.contains("Programme miss")));
        assert!(
            faults
                .iter()
                .any(|f| f == "Preview miss at 9 · read pending")
        );
        let a = s.inputs[0].as_mut().unwrap();
        assert!(a.capture_alert().is_none());
        a.pressure.free_write_buffers = Some(0);
        assert_eq!(
            a.capture_alert().as_deref(),
            Some("waiting for write buffer")
        );
    }
}
