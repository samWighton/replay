//! A monitor's editorial Source, media Flow and Grain timestamp must agree
//! before the desk can use its pictures or derive an edit from its clock.
use crate::{Grain, Snapshot};
use anyhow::{Context, Result, ensure};

impl Snapshot {
    /// Pictures can advance during a control round trip. Compare the
    /// clock with the picture seen *before* sending the monitor request.
    pub(super) fn check_control(&self, control: &Self, preceding_tick: u64) -> Result<u64> {
        self.check_run(control)
            .context("session changed between links")?;
        ensure!(
            control.inspection.tick >= preceding_tick,
            "preview clock is behind the preceding picture sample"
        );
        Ok(control.inspection.epoch)
    }

    /// Compare only recorder configuration that is fixed for the run.
    /// Schedule, pressure and publication state may change between requests.
    pub(super) fn check_run(&self, other: &Self) -> Result<()> {
        ensure!(
            self.inspection.epoch == other.inspection.epoch,
            "session epoch changed"
        );
        ensure!(
            self.delay == other.delay && self.instant_lead == other.instant_lead,
            "recorder delay or edit lead changed within the session"
        );
        ensure!(
            self.ingest == other.ingest,
            "HQ publication or sampling schedule changed within the session"
        );
        for (index, (a, b)) in self.inputs.iter().zip(&other.inputs).enumerate() {
            fn ids(i: &crate::Input) -> (&str, &str) {
                (&i.source, &i.flow)
            }
            ensure!(
                a.as_ref().map(ids) == b.as_ref().map(ids),
                "camera {} Source or Flow changed within the session",
                ["A", "B"][index]
            );
        }
        Ok(())
    }

    pub(super) fn validate_identity(&self) -> Result<()> {
        let i = &self.inspection;
        let a = self.inputs[0].as_ref().context("missing primary input")?;
        if let Some(b) = &self.inputs[1] {
            ensure!(
                a.source != b.source && a.flow != b.flow,
                "ambiguous camera identity"
            );
        }
        for input in self.inputs.iter().flatten() {
            ensure!(
                !input.source.is_empty() && !input.flow.is_empty(),
                "missing camera identity"
            );
        }
        // Older saved reports omit some redundant identity fields.
        let absolute = i
            .epoch
            .checked_add(i.tick)
            .context("monitor clock overflow")?;
        ensure!(
            i.next.is_none_or(|t| t == i.tick) && i.output_grain.is_none_or(|g| g == absolute),
            "inconsistent monitor clock"
        );
        for p in [&i.programme, &i.preview].into_iter().flatten() {
            self.validate_grain(&p.grain, i.tick, p.insert.is_none())?;
            if let Some(source) = p.insert.as_ref().and_then(|insert| insert.source.as_ref()) {
                ensure!(*source == p.grain.source, "insert Source mismatch");
            }
            if let Some(feed) = &p.underlying {
                self.validate_grain(feed, i.tick, true)?;
            }
            if let Some(r) = &p.return_point {
                ensure!(
                    r.remaining_ticks > 0
                        && i.tick.checked_add(r.remaining_ticks) == Some(r.at)
                        && r.output_grain
                            .is_none_or(|g| i.epoch.checked_add(r.at) == Some(g)),
                    "inconsistent return point"
                );
                if let Some(source) = &r.source {
                    ensure!(self.camera(source) != "?", "unmapped return Source");
                }
                if let Some(feed) = &r.feed {
                    ensure!(
                        r.source.as_ref() == Some(&feed.source),
                        "return Source mismatch"
                    );
                    self.validate_grain(feed, r.at, true)?;
                }
                if let Some(alt) = &r.alternate {
                    ensure!(
                        r.feed
                            .as_ref()
                            .is_some_and(|feed| feed.source != alt.source),
                        "ambiguous alternate return"
                    );
                    self.validate_grain(alt, r.at, true)?;
                }
            }
        }
        Ok(())
    }

    fn validate_grain(&self, g: &Grain, at: u64, feed: bool) -> Result<()> {
        let input = self
            .inputs
            .iter()
            .flatten()
            .find(|i| i.source == g.source)
            .context("unmapped Source")?;
        ensure!(
            g.flow.as_ref().is_none_or(|flow| flow == &input.flow),
            "Source and Flow mismatch"
        );
        ensure!(
            g.source_tick <= at
                && g.grain
                    .is_none_or(|n| self.inspection.epoch.checked_add(g.source_tick) == Some(n)),
            "inconsistent source Grain"
        );
        if feed && self.delay != 0 {
            ensure!(
                at.checked_sub(self.delay) == Some(g.source_tick),
                "inconsistent delayed feed"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    #[test]
    fn reconnect_uses_the_pre_request_picture_as_its_clock_floor() {
        let sample = || crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let mut picture = sample();
        let mut control = sample();
        let floor = picture.inspection.tick;
        picture.inspection.tick += 5;
        control.inspection.tick = floor - 1;
        assert!(picture.check_control(&control, floor).is_err());
        for delta in [0, 2, 6] {
            control.inspection.tick = floor + delta;
            assert_eq!(picture.check_control(&control, floor).unwrap(), 100);
        }
        control.inputs.swap(0, 1);
        assert!(picture.check_control(&control, floor).is_err());
    }

    #[test]
    fn links_must_agree_on_even_zero_offset_external_sampling() {
        let sample = || crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let mut picture = sample();
        let mut control = sample();
        control.ingest.as_mut().unwrap().capture_lag = 4;
        assert!(picture.check_control(&control, 10).is_err());
        control.ingest.as_mut().unwrap().capture_lag = 3;
        control.ingest.as_mut().unwrap().publication_offset = 1;
        assert!(picture.check_control(&control, 10).is_err());
        control.ingest = None;
        assert!(picture.check_control(&control, 10).is_err());
        picture.ingest = None;
        picture.check_control(&control, 10).unwrap();
    }

    #[test]
    fn independent_links_may_advance_but_must_share_the_same_camera_mapping() {
        let sample = || crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let picture = sample();
        let mut control = sample();
        control.inspection.tick += 3;
        control.preview_revision = Some(200);
        control.latest_mark = None;
        picture.check_run(&control).unwrap();
        control.inputs.swap(0, 1);
        assert!(picture.check_run(&control).is_err());
        control.inputs.swap(0, 1);
        control.inputs[1].as_mut().unwrap().flow = "replacement".into();
        assert!(picture.check_run(&control).is_err());
        let mut control = sample();
        control.delay += 1;
        assert!(picture.check_run(&control).is_err());
        let mut control = sample();
        control.inspection.epoch += 1;
        assert!(picture.check_run(&control).is_err());
    }

    #[test]
    fn parked_preview_must_agree_with_the_freeze_not_just_the_camera() {
        let mut data: Value =
            serde_json::from_str(include_str!("../monitor-example.json")).unwrap();
        let valid = |v: &Value| crate::decode(&serde_json::to_vec(v).unwrap()).is_ok();
        data["preview_cue"] = json!({
            "id":7,"source":data["inputs"][0]["source"],"start":2,"end":4,
            "at":10,"finish":14,"until":500,"ready":false
        });
        assert!(valid(&data));
        for (field, value) in [
            ("/preview_cue/ready", json!(true)),
            ("/preview_cue/start", json!(1)),
            ("/preview_cue/finish", json!(13)),
            ("/inspection/preview/insert/speed", json!("half")),
            ("/inspection/preview/insert/at", json!(9)),
            ("/inspection/preview/insert/end", json!(4)),
            ("/inspection/preview/insert", Value::Null),
        ] {
            let mut changed = data.clone();
            *changed.pointer_mut(field).unwrap() = value;
            assert!(!valid(&changed), "{field}");
        }
        data["next_preview"] = data["inspection"]["preview"]["insert"].clone();
        data["inspection"]["preview"] = Value::Null;
        data["preview_cue"]["at"] = json!(13);
        data["preview_cue"]["finish"] = json!(63);
        data["next_preview"]["at"] = json!(13);
        data["next_preview"]["finish"] = json!(63);
        data["next_preview"]["duration"] = json!(50);
        assert!(valid(&data));
        data["next_preview"]["source"] = data["inputs"][1]["source"].clone();
        assert!(!valid(&data));
        data["next_preview"] = Value::Null;
        assert!(!valid(&data));
    }

    #[test]
    fn reject_crossed_angles_and_clocks_even_when_the_return_tick_matches() {
        let example: Value = serde_json::from_str(include_str!("../monitor-example.json")).unwrap();
        let a = &example["inputs"][0];
        let b = &example["inputs"][1];
        for (field, wrong) in [
            ("/inputs/1/source", a["source"].clone()),
            ("/inputs/1/flow", a["flow"].clone()),
            ("/inspection/next", json!(11)),
            ("/inspection/output_grain", json!(109)),
            ("/inspection/preview/insert/source", b["source"].clone()),
            ("/inspection/preview/underlying/flow", a["flow"].clone()),
            ("/inspection/preview/return_point/output_grain", json!(115)),
            ("/inspection/preview/return_point/feed/grain", json!(107)),
            (
                "/inspection/preview/return_point/alternate",
                example["inspection"]["preview"]["return_point"]["feed"].clone(),
            ),
        ] {
            let mut data = example.clone();
            *data.pointer_mut(field).unwrap() = wrong;
            assert!(
                crate::decode(data.to_string().as_bytes()).is_err(),
                "{field}"
            );
        }
    }
}
