//! Published output is historical; never infer it from scheduled delivery.
use super::{AMBER, MUTED};
use anyhow::{Result, ensure};
use gpui::{div, prelude::*, rgb};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Report {
    #[serde(skip)]
    pub still: Option<crate::compare::Still>,
    latest: Option<Publication>,
    last_miss: Option<Miss>,
    misses: u64,
    consecutive_misses: u64,
    late: u64,
}

#[derive(Deserialize)]
struct Publication {
    tick: u64,
    late: bool,
    #[serde(flatten)]
    picture: Picture,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Picture {
    Black,
    Miss,
    Present { camera: usize, source: u64 },
}

#[derive(Deserialize)]
struct Miss {
    tick: u64,
    camera: usize,
    source: u64,
    reason: String,
    capture_gap: Option<String>,
}

impl Report {
    pub fn validate(&self, next: u64, cameras: usize) -> Result<()> {
        ensure!(
            self.latest.as_ref().map(|p| p.tick) == next.checked_sub(1),
            "stale publication"
        );
        ensure!(
            self.consecutive_misses <= self.misses && self.misses <= next && self.late <= next,
            "invalid bus totals"
        );
        ensure!(
            self.last_miss.is_some() == (self.misses > 0),
            "inconsistent miss history"
        );
        if let Some(m) = &self.last_miss {
            ensure!(
                m.camera < cameras && m.source <= m.tick && m.tick < next,
                "invalid missed picture"
            );
            ensure!(
                (m.tick + 1 == next) == (self.consecutive_misses > 0),
                "stale miss streak"
            );
        }
        if let Some(p) = &self.latest {
            ensure!(
                matches!(p.picture, Picture::Miss) == (self.consecutive_misses > 0),
                "inconsistent black substitution"
            );
            if let Picture::Present { camera, source } = p.picture {
                ensure!(
                    camera < cameras && source <= p.tick,
                    "invalid published picture"
                );
            }
        }
        Ok(())
    }

    fn label(&self) -> String {
        let Some(p) = &self.latest else {
            return "No output published yet".into();
        };
        let picture = match p.picture {
            Picture::Black => "scheduled black".into(),
            Picture::Present { camera, source } => {
                format!("{} source tick {source}", ["A", "B"][camera])
            }
            Picture::Miss => format!(
                "black substitution  ·  {} consecutive",
                self.consecutive_misses
            ),
        };
        let timing = if p.late { "  ·  late" } else { "" };
        format!("Published {}  ·  {picture}{timing}", p.tick)
    }

    pub fn view(&self) -> gpui::Div {
        let warn = self.consecutive_misses > 0 || self.latest.as_ref().is_some_and(|p| p.late);
        let mut row = div()
            .text_sm()
            .flex()
            .flex_col()
            .text_color(rgb(if warn { AMBER } else { MUTED }))
            .child(self.label());
        if let Some(still) = &self.still {
            row = row.child(still.monitor());
        }
        if let Some(m) = &self.last_miss {
            let cause = m
                .capture_gap
                .as_ref()
                .map_or_else(|| m.reason.clone(), |g| format!("{g} gap"))
                .replace('_', " ");
            row = row.child(format!(
                "Last miss {}  ·  {} source {}  ·  {cause}",
                m.tick,
                ["A", "B"][m.camera],
                m.source
            ));
        }
        row
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn published_miss_is_distinct_from_next_freeze_and_stale_reports_fail_closed() {
        let mut data: serde_json::Value =
            serde_json::from_str(include_str!("../monitor-example.json")).unwrap();
        let s = crate::decode(data.to_string().as_bytes()).unwrap();
        assert!(
            s.programme_output
                .unwrap()
                .label()
                .contains("A source tick 3")
        );
        assert!(
            s.preview_output
                .unwrap()
                .label()
                .contains("black substitution")
        );
        data["preview_output"]["latest"]["kind"] = "black".into();
        assert!(crate::decode(data.to_string().as_bytes()).is_err());
        data["preview_output"]["latest"]["kind"] = "miss".into();
        data["programme_output"]["latest"]["tick"] = 8.into();
        assert!(crate::decode(data.to_string().as_bytes()).is_err());
    }
}
