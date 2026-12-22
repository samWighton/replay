//! A monitor's editorial Source, media Flow and Grain timestamp must agree
//! before the desk can use its pictures or derive an edit from its clock.
use crate::{Grain, Snapshot};
use anyhow::{Context, Result, ensure};

impl Snapshot {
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
