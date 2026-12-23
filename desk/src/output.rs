//! Published output is historical; never infer it from scheduled delivery.
use super::{AMBER, MUTED};
use anyhow::{Result, ensure};
use gpui::{div, prelude::*, rgb};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Report {
    #[serde(skip)]
    pub still: Option<crate::compare::Still>,
    #[serde(skip)]
    pub proxy: Option<std::sync::Arc<gpui::RenderImage>>,
    #[serde(skip)]
    pub proxy_missing: bool,
    #[serde(skip)]
    pub proxy_error: Option<String>,
    latest: Option<Publication>,
    last_return: Option<Publication>,
    last_miss: Option<Miss>,
    misses: u64,
    reasons: Option<std::collections::BTreeMap<String, u64>>,
    consecutive_misses: u64,
    miss_runs: Option<u64>,
    longest_miss: Option<u64>,
    last_miss_range: Option<[u64; 2]>,
    longest_miss_range: Option<[u64; 2]>,
    late: u64,
}

#[derive(Deserialize, PartialEq)]
struct Publication {
    tick: u64,
    late: bool,
    #[serde(flatten)]
    picture: Picture,
}

#[derive(Deserialize, PartialEq)]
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

impl Miss {
    fn cause(&self) -> String {
        self.capture_gap.as_ref().map_or_else(
            || self.reason.replace('_', " "),
            |gap| format!("{} gap", gap.replace('_', " ")),
        )
    }
}

impl Report {
    /// A substitution can start and finish between two desk samples.
    /// Keep it distinct from the picture currently being displayed.
    pub(super) fn recent_substitution(&self) -> Option<String> {
        let last = self.last_miss.as_ref()?.tick;
        let age = self.latest.as_ref()?.tick.checked_sub(last)?;
        if !(1..=150).contains(&age) {
            return None;
        }
        Some(match self.last_miss_range {
            Some([first, _]) if first < last => {
                format!("Published black substitution · {first}–{last}")
            }
            _ => format!("Published black substitution · {last}"),
        })
    }

    pub(super) fn latest_fault(&self) -> Option<String> {
        let p = self.latest.as_ref()?;
        match (&p.picture, p.late) {
            (Picture::Miss, late) => {
                let cause = self
                    .last_miss
                    .as_ref()
                    .filter(|m| m.tick == p.tick)
                    .map(Miss::cause);
                let status = if late { "late miss" } else { "miss" };
                Some(format!(
                    "{status} at {}{}",
                    p.tick,
                    cause.map_or_else(String::new, |c| format!(" · {c}"))
                ))
            }
            (_, true) => Some(format!("late at {}", p.tick)),
            _ => None,
        }
    }

    fn reason_line(&self) -> Option<String> {
        let counts = self.reasons.as_ref()?;
        let mut reasons: Vec<_> = counts.iter().filter(|(_, n)| **n > 0).collect();
        reasons.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        (!reasons.is_empty()).then(|| {
            reasons
                .into_iter()
                .map(|(key, n)| format!("{} {n}", key.replace('_', " ")))
                .collect::<Vec<_>>()
                .join("  ·  ")
        })
    }

    pub fn published_input(&self) -> Option<(usize, u64)> {
        match self.latest.as_ref()?.picture {
            Picture::Present { camera, source } => Some((camera, source)),
            Picture::Black | Picture::Miss => None,
        }
    }

    pub(super) fn on_time_picture(&self) -> bool {
        self.latest
            .as_ref()
            .is_some_and(|p| !p.late && matches!(p.picture, Picture::Present { .. }))
    }

    fn validate_runs(&self, next: u64) -> Result<()> {
        let Some(count) = self.miss_runs else {
            ensure!(
                self.longest_miss.is_none()
                    && self.last_miss_range.is_none()
                    && self.longest_miss_range.is_none(),
                "partial miss evidence"
            );
            return Ok(());
        };
        if count == 0 {
            ensure!(
                self.misses == 0
                    && self.longest_miss == Some(0)
                    && self.last_miss_range.is_none()
                    && self.longest_miss_range.is_none(),
                "unexpected miss evidence"
            );
            return Ok(());
        }
        let (Some([a, b]), Some([x, y])) = (self.last_miss_range, self.longest_miss_range) else {
            anyhow::bail!("missing substitution interval")
        };
        ensure!(
            a < b
                && x < y
                && y <= b
                && ((x, y) == (a, b) || (count > 1 && y < a))
                && b <= next
                && self.last_miss.as_ref().is_some_and(|m| m.tick == b - 1),
            "invalid substitution interval"
        );
        ensure!(
            self.longest_miss == Some(y - x)
                && b - a <= y - x
                && count <= self.misses
                && self.misses <= count.saturating_mul(y - x)
                && y - x <= self.misses - (count - 1)
                && self.consecutive_misses == if b == next { b - a } else { 0 },
            "inconsistent substitution length"
        );
        Ok(())
    }

    pub fn return_label(&self, next: u64) -> Option<(String, u32)> {
        let p = self.last_return.as_ref()?;
        if next.checked_sub(p.tick)? > 100 {
            return None;
        }
        let (outcome, warn) = match p.picture {
            Picture::Present { camera, source } => (
                format!("Delayed {} · source {source} published", ["A", "B"][camera]),
                false,
            ),
            Picture::Miss => ("Black substitution".to_owned(), true),
            Picture::Black => ("Scheduled black".to_owned(), true),
        };
        let late = if p.late { " · late" } else { "" };
        Some((
            format!("Return at {} · {outcome}{late}", p.tick),
            if warn || p.late { AMBER } else { super::MINT },
        ))
    }

    pub fn validate(&self, next: u64, cameras: usize, delay: u64) -> Result<()> {
        self.validate_runs(next)?;
        if let Some(p) = &self.last_return {
            ensure!(
                p.tick > 0
                    && p.tick < next
                    && (!p.late || self.late > 0)
                    && (p.tick + 1 != next || self.latest.as_ref() == Some(p)),
                "invalid return publication"
            );
            match p.picture {
                Picture::Present { camera, source } => ensure!(
                    delay > 0 && camera < cameras && p.tick.checked_sub(delay) == Some(source),
                    "return does not match delayed feed"
                ),
                Picture::Miss => ensure!(
                    self.last_miss.as_ref().is_some_and(|m| m.tick >= p.tick),
                    "missing return failure"
                ),
                Picture::Black => ensure!(
                    delay == 0 || p.tick < delay,
                    "unexpected scheduled black on return"
                ),
            }
        }
        if let Some(counts) = &self.reasons {
            ensure!(
                counts.values().copied().try_fold(0u64, u64::checked_add) == Some(self.misses)
                    && self
                        .last_miss
                        .as_ref()
                        .is_none_or(|m| counts.get(&m.reason).is_some_and(|&n| n > 0)),
                "inconsistent miss causes"
            );
        }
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

    pub(super) fn label(&self) -> String {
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

    pub fn director_label(&self) -> (String, bool) {
        let Some(p) = &self.latest else {
            return ("Awaiting publication".into(), true);
        };
        let label = match p.picture {
            Picture::Present { camera, .. } => format!("Camera {}", ["A", "B"][camera]),
            Picture::Black => "Scheduled black".into(),
            Picture::Miss => "Black substitution".into(),
        };
        (
            if p.late {
                format!("{label}   ·   Late")
            } else {
                label
            },
            p.late || matches!(p.picture, Picture::Miss),
        )
    }

    pub fn screen(&self, height: f32) -> gpui::Div {
        let mut screen = div()
            .w_full()
            .h(gpui::px(height))
            .flex()
            .justify_center()
            .items_center()
            .bg(rgb(0x070b11));
        if let Some(image) = self
            .proxy
            .as_ref()
            .or_else(|| self.still.as_ref().map(|s| s.pixels()))
        {
            screen = screen.child(
                gpui::img(image.clone())
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain),
            );
        } else {
            screen = screen.child(
                div()
                    .text_sm()
                    .text_color(rgb(if self.proxy_missing { AMBER } else { MUTED }))
                    .child(if self.proxy_error.is_some() {
                        "Invalid proxy image"
                    } else if self.proxy_missing {
                        "Proxy unavailable for this publication"
                    } else {
                        "No picture in this report"
                    }),
            );
        }
        screen
    }

    pub(super) fn publication(&self) -> gpui::Div {
        let warn = self.consecutive_misses > 0 || self.latest.as_ref().is_some_and(|p| p.late);
        div()
            .text_sm()
            .flex()
            .flex_col()
            .text_color(rgb(if warn { AMBER } else { MUTED }))
            .child(self.label())
    }

    pub fn view(&self) -> gpui::Div {
        let mut row = self.publication();
        if let Some(still) = &self.still {
            row = row.child(still.monitor());
        } else if self.proxy.is_some() || self.proxy_missing {
            row = row.child(self.screen(180.));
        }
        if let Some(m) = &self.last_miss {
            let cause = m.cause();
            row = row.child(format!(
                "Last miss {}  ·  {} source {}  ·  {cause}",
                m.tick,
                ["A", "B"][m.camera],
                m.source
            ));
            if let Some(line) = self.reason_line() {
                row = row.child(format!("Miss totals   ·   {line}"));
            }
            if let (Some(count), Some([a, b]), Some([x, y])) = (
                self.miss_runs,
                self.last_miss_range,
                self.longest_miss_range,
            ) {
                row = row.child(format!(
                    "Substitution runs: {count}   ·   latest [{a}, {b})"
                ));
                if (a, b) != (x, y) {
                    row = row.child(format!("Longest [{x}, {y})   ·   {} ticks", y - x));
                }
            }
        }
        row
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovered_bus_keeps_last_and_longest_intervals_without_joining_them() {
        let mut data: serde_json::Value =
            serde_json::from_str(include_str!("../monitor-example.json")).unwrap();
        let p = &mut data["programme_output"];
        p["misses"] = 4.into();
        p["reasons"] = serde_json::json!({"read_pending":1,"read_pool_full":3,"read_failed":0});
        p["miss_runs"] = 2.into();
        p["longest_miss"] = 3.into();
        p["last_miss"] =
            serde_json::json!({"tick":8,"camera":0,"source":2,"reason":"read_pending"});
        p["last_miss_range"] = serde_json::json!([8, 9]);
        p["longest_miss_range"] = serde_json::json!([2, 5]);
        let validate = |p: &serde_json::Value| {
            serde_json::from_value::<super::Report>(p.clone())
                .unwrap()
                .validate(10, 2, 6)
        };
        validate(p).unwrap();
        let report = serde_json::from_value::<super::Report>(p.clone()).unwrap();
        assert_eq!(
            report.reason_line().as_deref(),
            Some("read pool full 3  ·  read pending 1")
        );
        p["reasons"]["read_pending"] = 0.into();
        p["reasons"]["read_pool_full"] = 4.into();
        assert!(validate(p).is_err());
        p["reasons"] = serde_json::Value::Null;
        for invalid in [[5, 8], [6, 9], [3, 5]] {
            p["longest_miss_range"] = serde_json::json!(invalid);
            assert!(validate(p).is_err());
        }
    }

    #[test]
    fn exact_return_survives_skipped_samples_but_wrong_source_and_late_claims_fail() {
        let mut data: serde_json::Value =
            serde_json::from_str(include_str!("../monitor-example.json")).unwrap();
        data["programme_output"]["last_return"] =
            serde_json::json!({"tick":7,"kind":"present","camera":0,"source":1,"late":false});
        let s = crate::decode(data.to_string().as_bytes()).unwrap();
        let output = s.programme_output.unwrap();
        assert_eq!(
            output.return_label(10).unwrap().0,
            "Return at 7 · Delayed A · source 1 published"
        );
        assert!(output.return_label(108).is_none());
        data["programme_output"]["last_return"]["source"] = 2.into();
        assert!(crate::decode(data.to_string().as_bytes()).is_err());
        data["programme_output"]["last_return"]["source"] = 1.into();
        data["programme_output"]["last_return"]["late"] = true.into();
        data["programme_output"]["late"] = 0.into();
        assert!(crate::decode(data.to_string().as_bytes()).is_err());
    }

    #[test]
    fn skipped_substitution_uses_actual_output_ticks_and_expires_after_three_seconds() {
        let mut data = serde_json::json!({
            "misses": 2, "late": 0, "consecutive_misses": 0,
            "last_miss": {"tick": 42, "source": 12, "camera": 0, "reason": "read_pending"},
            "latest": {"tick": 43, "kind": "present", "camera": 1, "source": 13, "late": false}
        });
        let recent = |data: &serde_json::Value| {
            let r: super::Report = serde_json::from_value(data.clone()).unwrap();
            r.validate(r.latest.as_ref().unwrap().tick + 1, 2, 30)
                .unwrap();
            r.recent_substitution()
        };
        assert_eq!(
            recent(&data).as_deref(),
            Some("Published black substitution · 42")
        );
        data["miss_runs"] = 1.into();
        data["longest_miss"] = 2.into();
        data["last_miss_range"] = serde_json::json!([41, 43]);
        data["longest_miss_range"] = data["last_miss_range"].clone();
        data["latest"]["tick"] = 192.into();
        assert_eq!(
            recent(&data).as_deref(),
            Some("Published black substitution · 41–42")
        );
        data["latest"]["tick"] = 193.into();
        assert_eq!(recent(&data), None);
        data["latest"] = serde_json::json!({"tick":42,"kind":"miss","late":false});
        data["consecutive_misses"] = 2.into();
        assert_eq!(recent(&data), None);
    }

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
