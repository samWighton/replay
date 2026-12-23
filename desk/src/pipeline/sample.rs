//! One still per Source, repeated across the rehearsal. Only the timing is simulated.
use super::{AMBER, BLUE, MINT, MUTED, Model, PANEL, Scenario, row, text};
use crate::compare::{image_from_bgra, read_picture};
use anyhow::{Result, ensure};
use gpui::{RenderImage, div, img, prelude::*, px, rgb};
use replay_pipeline::rehearsal::{Change, Picture};
use replay_processing::{clf, v210};
use serde_json::{Value, json};
use std::{io::Write, path::Path, sync::Arc};

pub(super) struct Fixture {
    a: Vec<u8>,
    b: Vec<u8>,
    graded: Vec<u8>,
    graded_b: Vec<u8>,
    process: String,
    edge: u8,
}

impl Fixture {
    pub fn load(a: &Path, b: &Path, file: &Path) -> Result<Self> {
        let transform = clf::load(file)?;
        let a = read_picture(a)?;
        let b = read_picture(b)?;
        let mut graded = vec![0; v210::FRAME_BYTES];
        transform.frame(&a, &mut graded)?;
        let mut graded_b = vec![0; v210::FRAME_BYTES];
        transform.frame(&b, &mut graded_b)?;
        Ok(Self {
            a,
            b,
            graded,
            graded_b,
            edge: transform.edge(),
            process: transform.id.to_string(),
        })
    }

    fn candidate(&self, change: Change) -> &[u8] {
        match change {
            Change::Angle => &self.b,
            Change::Grade => &self.graded,
            Change::GradedCut => &self.graded_b,
        }
    }

    pub fn describe(&self, s: Scenario) -> Result<Value> {
        let name = match s.change {
            Change::Angle => "b",
            Change::Grade => "graded_a",
            Change::GradedCut => "graded_b",
        };
        Ok(json!({
            "mode": "repeated_stills",
            "candidate": name,
            "process_list": (s.change != Change::Angle).then_some(&self.process),
            "candidate_vs_a": v210::difference(&self.a, self.candidate(s.change))?,
        }))
    }

    pub fn export(
        &self,
        s: Scenario,
        trace: Option<&super::ArrivalTrace>,
        at: usize,
    ) -> Result<()> {
        let report = s
            .run_with(trace)
            .map_err(|e| anyhow::anyhow!("edit refused: {e:?}"))?;
        let picture = expected(s, at);
        ensure!(
            report.frames[at].picture() == Some(picture),
            "no HQ handoff at frame {at}"
        );
        let pixels = match picture {
            Picture::Original => &self.a,
            Picture::Revised(change) => self.candidate(change),
        };
        std::io::stdout().lock().write_all(pixels)?;
        Ok(())
    }

    pub fn pictures(self) -> Result<Pictures> {
        let proxy = |frame: &[u8]| {
            let mut pixels = vec![0; v210::PROXY_BYTES];
            v210::thumbnail(frame, &mut pixels)?;
            image_from_bgra(pixels)
        };
        Ok(Pictures {
            a: proxy(&self.a)?,
            b: proxy(&self.b)?,
            graded: proxy(&self.graded)?,
            graded_b: proxy(&self.graded_b)?,
            edge: self.edge,
        })
    }
}

fn expected(s: Scenario, at: usize) -> Picture {
    if (s.at..s.end).contains(&at) {
        Picture::Revised(s.change)
    } else {
        Picture::Original
    }
}

pub(super) struct Pictures {
    a: Arc<RenderImage>,
    b: Arc<RenderImage>,
    graded: Arc<RenderImage>,
    graded_b: Arc<RenderImage>,
    edge: u8,
}

impl Pictures {
    pub fn panel(&self, s: Scenario, model: Option<&Model>, inspect: Option<usize>) -> gpui::Div {
        let monitor = |label: &str, picture: Option<&Arc<RenderImage>>, color| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(text(label, color))
                .child(
                    div()
                        .w(px(192.))
                        .h(px(108.))
                        .bg(rgb(0x0b1420))
                        .when_some(picture, |el, p| el.child(img(p.clone()).size_full())),
                )
        };
        let at = inspect.unwrap_or(s.at);
        let (candidate, stage) = match s.change {
            _ if at >= s.end => (&self.a, "Return to A".to_owned()),
            _ if at < s.at => (&self.a, "Original A".to_owned()),
            Change::Angle => (&self.b, "Cut to B".to_owned()),
            Change::Grade => (&self.graded, format!("Grade A · {}³ CLF", self.edge)),
            Change::GradedCut => (
                &self.graded_b,
                format!("Cut → Grade B · {}³ CLF", self.edge),
            ),
        };
        let (label, image, color) = match model {
            None => ("Edit refused", None, AMBER),
            Some(m) if m.report.frames[at].picture() != Some(expected(s, at)) => {
                ("Missed handoff", None, AMBER)
            }
            Some(_) => ("HQ result · scaled", Some(candidate), MINT),
        };
        row()
            .flex_wrap()
            .rounded_md()
            .bg(rgb(PANEL))
            .p_2()
            .child(monitor("A · proxy", Some(&self.a), BLUE))
            .child(monitor("B · proxy", Some(&self.b), BLUE))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(text("REPEATED STILLS", MUTED))
                    .child(stage)
                    .child(format!("Frame {at} → +{} s", s.delay_seconds)),
            )
            .child(monitor(label, image, color))
    }
}
