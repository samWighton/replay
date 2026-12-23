//! Rehearse just the outgoing and incoming cameras of a measured cut.
//! The lab owns a separate clock. Never import the measured output as
//! the result of a different scheduling decision.
use super::{AMBER, BLUE, Context, MUTED, PANEL, PERIOD, READ, Report, View, mask, text};
use crate::pipeline::{Setup, preflight::ProbeWindow};
use anyhow::{Result, ensure};
use gpui::{prelude::*, rgb};
use replay_pipeline::rehearsal::{ArrivalTrace, Change, FRAMES, Scenario};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::pipeline) struct WindowCut {
    pub(in crate::pipeline) source: usize,
    pub(in crate::pipeline) frame: usize,
    pub(in crate::pipeline) cameras: [char; 2],
    output_ticks: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retained_extra_ticks: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fixed_pair: Option<char>,
    timely: bool,
    skipped: bool,
    black: bool,
    #[serde(default)]
    pub(in crate::pipeline) alternate: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(in crate::pipeline) same_angle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<u8>,
}

impl WindowCut {
    pub(in crate::pipeline) fn validate(
        self,
        first: u64,
        lag: u16,
        trace: &ArrivalTrace,
    ) -> Result<()> {
        let extra = usize::from(self.retained_extra_ticks.unwrap_or(0));
        let read = usize::from(lag) + READ + extra;
        ensure!(
            self.source < super::MAX_FRAMES - READ
                && self.source > 0
                && self.frame < FRAMES - READ
                && self.frame >= self.source.min(FRAMES / 2)
                && self.frame <= self.source
                && first > (self.source - self.frame) as u64
                && lag <= 1503
                && self
                    .retained_extra_ticks
                    .is_none_or(|e| (1..=48).contains(&e) && (1..=3).contains(&lag))
                && self
                    .fixed_pair
                    .is_none_or(|c| extra > 0 && matches!(c, 'A' | 'C' | 'E' | 'G'))
                && !(self.timely && (self.skipped || self.black))
                && (!self.timely || trace[self.frame][usize::from(!self.same_angle)].is_some())
                && (self.source + READ).is_multiple_of(25) != self.same_angle
                && self.notice.is_none_or(|n| self.alternate
                    && usize::from(n) <= self.output_ticks.saturating_sub(read + 1))
                && (13..=51).contains(&self.output_ticks.saturating_sub(read)),
            "Invalid eight-camera cut window"
        );
        let cycle = self
            .fixed_pair
            .map_or(['A', 'C', 'E', 'G', 'B', 'D', 'F', 'H'], |a| {
                let b = char::from(a as u8 + 1);
                [a, b, a, b, a, b, a, b]
            });
        let visit = (self.source + READ) / 25;
        let current = cycle[visit % 8];
        let expected = if self.same_angle {
            [current, char::from(b'A' + ((current as u8 - b'A') ^ 1))]
        } else {
            [cycle[(visit - 1) % 8], current]
        };
        ensure!(
            self.cameras == expected,
            "Cut camera order disagrees with source"
        );
        Ok(())
    }

    pub(in crate::pipeline) fn label(self, grain: u64, lag: u16, misses: usize) -> String {
        let [from, to] = self.cameras;
        format!(
            "Lab A: camera {from} · B: camera {to} · Grain {grain} · HQ +{lag} ticks + 1 write · Proxy gaps {misses}"
        )
    }

    pub(in crate::pipeline) fn verdict(self) -> gpui::Div {
        let [from, to] = self.cameras;
        let outcome = if self.skipped {
            "skipped"
        } else if self.black {
            "black"
        } else if self.timely {
            "on time"
        } else {
            "late"
        };
        let look = if self.alternate { " · Look 2" } else { "" };
        let action = if self.same_angle {
            format!("Grade {from}")
        } else {
            format!("{from} → {to}")
        };
        let notice = self.notice.map_or(String::new(), |n| {
            if n == 1 {
                " · 1 full tick of notice".into()
            } else {
                format!(" · {n} full ticks of notice")
            }
        });
        text(
            format!(
                "Measured · Synthetic {action} at source {} · +{:.2} s{look}{notice} · Programme {outcome}",
                self.source,
                self.output_ticks as f64 / 50.
            ),
            if self.timely { super::MINT } else { AMBER },
        )
    }
}

impl Report {
    fn change_at(&self, i: usize) -> bool {
        i > 0
            && i < self.frames - READ
            && (self.grade.camera(i - 1) != self.grade.camera(i)
                || self
                    .grade
                    .look
                    .as_ref()
                    .is_some_and(|l| i == l.start || i == l.end))
    }

    pub(in crate::pipeline) fn check_bank(
        &self,
        bank: &crate::pipeline::sample::Bank,
    ) -> Result<()> {
        ensure!(
            self.grade.camera_cycle.is_some()
                && self.clip_frames == 8
                && self.frames >= FRAMES
                && self.first_grain.is_some(),
            "Local bank requires an eight-angle clip run of at least 200 frames"
        );
        ensure!(
            self.grade.process_list.as_deref() == Some(bank.id())
                && self.grade.look.as_ref().map(|l| l.process_list.as_str()) == bank.alternate_id(),
            "Supply the run's matching base and scheduled --look ProcessList IDs"
        );
        Ok(())
    }

    fn cut_start(&self, i: usize) -> Result<usize> {
        ensure!(
            self.grade.camera_cycle.is_some()
                && self.first_grain.is_some()
                && self.frames >= FRAMES,
            "Need 200+ pictures and eight-camera rotation"
        );
        ensure!(
            self.change_at(i),
            "Choose the first source of a camera or look change"
        );
        let start = i.saturating_sub(FRAMES / 2).min(self.frames - FRAMES);
        ensure!(
            !self.overlaps_insert(start),
            "Lab requires continuous camera time"
        );
        // Only the last capture completion across all shards is known.
        // An overrun cannot be attributed to either chosen angle.
        ensure!(
            self.capture_finish_us.samples[start..start + FRAMES]
                .iter()
                .all(|&t| t < PERIOD),
            "Capture overrun in cut window"
        );
        Ok(start)
    }
    fn overlaps_insert(&self, start: usize) -> bool {
        self.replay_start
            .is_some_and(|s| s < start + FRAMES && s + self.grade.replay_ticks() > start)
    }

    pub(in crate::pipeline) fn rehearsal(&self, i: usize) -> Result<Setup> {
        let start = self.cut_start(i)?;
        let at = i - start;
        let incoming = self.grade.camera(i);
        let same_angle = incoming == self.grade.camera(i - 1);
        let cameras = if same_angle {
            [incoming, incoming ^ 1]
        } else {
            [self.grade.camera(i - 1), incoming]
        };
        let notice = self.grade.revision_notice(i);
        let selected = (1 << cameras[0]) | (1 << cameras[1]);
        let p = &self.grade.programme;
        let ticks = self.programme_delay();
        let probe = ProbeWindow {
            first_grain: self.first_grain.unwrap() + start as u64,
            capture_lag: self.mxl_lag.try_into()?,
            proxy_misses: (start..start + FRAMES)
                .filter(|&j| mask(&self.desk.missing_masks, j) & selected != 0)
                .count(),
            rotation: Some(WindowCut {
                same_angle,
                notice,
                alternate: self.grade.look.as_ref().is_some_and(|l| l.contains(i)),
                source: i,
                frame: at,
                cameras: cameras.map(|id| char::from(b'A' + id as u8)),
                output_ticks: ticks,
                retained_extra_ticks: (self.retained_extra_ticks > 0)
                    .then_some(self.retained_extra_ticks as u8),
                fixed_pair: self.fixed().map(|a| char::from(b'A' + a as u8)),
                skipped: p.offset_us[i].is_none(),
                black: p.black_staged.binary_search(&i).is_ok(),
                timely: p.offset_us[i].is_some_and(|t| t < PERIOD)
                    && p.black_staged.binary_search(&i).is_err(),
            }),
        };
        let trace = Box::new(std::array::from_fn(|j| {
            let gaps = mask(&self.missing_masks, start + j);
            cameras.map(|camera| (gaps & (1 << camera) == 0).then_some(probe.capture_lag + 1))
        }));
        probe.validate(Some(&trace))?;
        let mut draft = Scenario {
            at,
            arrival: 0,
            stall: 0,
            delay_seconds: ticks.div_ceil(50).clamp(10, 30).try_into()?,
            ..Scenario::default()
        };
        if same_angle {
            draft.change = Change::Grade;
            if let Some(look) = &self.grade.look
                && i == look.start
            {
                draft.end = (look.end - start).min(FRAMES);
            }
        }
        if let Some(n) = notice {
            draft.notice = n;
        }
        Ok(Setup {
            draft,
            trace: Some(trace),
            inspect: Some(at),
            probe: Some(probe),
        })
    }
}

impl View {
    pub(super) fn rehearse(&mut self, cx: &mut Context<Self>) {
        let source = self.slot - self.report.delay(self.anchor);
        if let Ok(mut setup) = self.report.rehearsal(source) {
            let fixture = self.bank.as_ref().map(|b| b.attach(&mut setup)).transpose();
            self.failed_open = fixture
                .and_then(|f| {
                    crate::pipeline::window(cx, setup, f.map(crate::pipeline::sample::Monitor::new))
                })
                .is_err();
            cx.notify();
        }
    }

    pub(super) fn cut_action(&self, source: usize, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let r = &self.report;
        if r.grade.camera_cycle.is_none() || r.frames < FRAMES || r.first_grain.is_none() {
            return None;
        }
        if !r.change_at(source) {
            return Some(
                text(
                    if r.grade.look.is_some() {
                        "J cut / V look to rehearse"
                    } else {
                        "J · Select cut to rehearse"
                    },
                    MUTED,
                )
                .into_any_element(),
            );
        }
        if r.cut_start(source).is_err() {
            let start = source.saturating_sub(FRAMES / 2).min(r.frames - FRAMES);
            return Some(
                text(
                    if r.overlaps_insert(start) {
                        "Replay in window · No lab"
                    } else {
                        "Capture overrun · No test"
                    },
                    AMBER,
                )
                .into_any_element(),
            );
        }
        let label = if self.failed_open {
            "R · Retry opening test".to_string()
        } else {
            let action = if self.bank.is_some() { "View" } else { "Test" };
            if r.grade.camera(source) == r.grade.camera(source - 1) {
                format!("R  {action} {} grade ›", r.grade.angle(source))
            } else {
                format!(
                    "R  {action} {} → {} cut ›",
                    r.grade.angle(source - 1),
                    r.grade.angle(source)
                )
            }
        };
        Some(
            text(label, BLUE)
                .id(("test-cut", source))
                .cursor_pointer()
                .px_2()
                .bg(rgb(PANEL))
                .hover(|e| e.bg(rgb(0x25435b)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if source == v.slot - v.report.delay(v.anchor) {
                        v.rehearse(cx);
                    }
                }))
                .into_any_element(),
        )
    }
}
