//! Keep current faults visible while Engineering scrolls through evidence.
use super::{AMBER, Input, MUTED, Snapshot};
use gpui::{div, prelude::*, rgb};

#[derive(serde::Deserialize)]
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
