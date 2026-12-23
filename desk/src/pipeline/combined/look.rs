//! A measured ProcessList replacement is a source interval, not a
//! change to every job running at a particular release-clock instant.
use super::{Grade, Report};
use gpui::{prelude::*, rgb};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Revision {
    cancel_drafts: Option<bool>,
    draft_work: Option<Vec<(usize, usize, u64)>>,
    after: usize,
    offset_us: u64,
    // Source, completion of the old look, resubmission of the same input.
    reused: Vec<(usize, u64, u64)>,
}

impl Revision {
    fn valid_work(&self, at: usize) -> bool {
        let (enabled, work) = match (self.cancel_drafts, &self.draft_work) {
            (None, None) => return true,
            (Some(enabled), Some(work)) => (enabled, work),
            _ => return false,
        };
        work.len() == self.reused.len()
            && work
                .iter()
                .zip(&self.reused)
                .all(|(&(i, rows, cpu), &(source, finish, _))| {
                    i == source
                        && rows <= 1080
                        && rows.is_multiple_of(8)
                        && cpu <= super::clock_allowance(finish)
                        && (rows == 1080
                            || (enabled
                                && finish >= (at - i) as u64 * super::PERIOD + self.offset_us))
                })
    }
}

#[derive(Deserialize)]
pub(super) struct Look {
    pub start: usize,
    pub end: usize,
    pub process_list: String,
    verified: usize,
}

impl Look {
    pub fn contains(&self, i: usize) -> bool {
        (self.start..self.end).contains(&i)
    }
}

impl Grade {
    // Whole ticks left to presentation. Round down so the simulated
    // decision never receives extra notice from fractional timing.
    pub(super) fn revision_notice(&self, source: usize) -> Option<u8> {
        let rev = self.revision.as_ref()?;
        if source != self.look.as_ref()?.start {
            return None;
        }
        let nominal = (self.input_slots + 1 - rev.after) as u64 * super::PERIOD;
        Some((nominal.saturating_sub(rev.offset_us) / super::PERIOD) as u8)
    }

    pub(super) fn first_look_fault(&self) -> Option<&'static str> {
        let start = self.look.as_ref()?.start;
        self.programme.fault_at(start)
    }

    pub(super) fn decision_tip(&self) -> Option<String> {
        let look = self.look.as_ref()?;
        let rev = self.revision.as_ref()?;
        let remaining = (self.input_slots - rev.after) as f64 * 20. - rev.offset_us as f64 / 1000.;
        Some(format!(
            "Output index {} · At decision: {remaining:+.3} ms to grade deadline · {} HQ reused",
            look.start,
            rev.reused.len()
        ))
    }

    pub(super) fn look_legend(&self) -> String {
        let ms = self.budget_us / 1000;
        if let Some(fault) = self.first_look_fault() {
            return format!("Violet look 2 · First picture: {fault}");
        }
        if let (Some(rev), Some(look)) = (&self.revision, &self.look) {
            let finish =
                self.finish_us.samples[look.start].expect("validated timely Programme grade");
            let remaining = (self.budget_us - finish) as f64 / 1000.;
            return format!(
                "Violet look 2 · First grade {remaining:.3} ms spare · {} HQ reused",
                rev.reused.len()
            );
        }
        if self.look.is_some() {
            format!("Grade {ms} ms · Others 20 ms · Violet look 2 · Amber fault")
        } else {
            format!("Height: % of deadline · Grade {ms} ms, others 20 ms · Amber fault · Grey idle")
        }
    }

    pub(super) fn loan_count(&self, end: usize, eligible: impl Fn(usize) -> bool) -> usize {
        self.finish_us.samples[..end]
            .iter()
            .enumerate()
            .filter(|(i, t)| t.is_some() && eligible(*i))
            .count()
            + self
                .declined
                .iter()
                .filter(|&&i| i < end && eligible(i))
                .count()
            + self.revision.as_ref().map_or(0, |rev| {
                rev.reused
                    .iter()
                    .filter(|(i, _, _)| {
                        *i < end
                            && eligible(*i)
                            && self.finish_us.samples[*i].is_none()
                            && self.declined.binary_search(i).is_err()
                    })
                    .count()
            })
    }

    pub(super) fn valid_revision(&self) -> bool {
        let mut late = self
            .refused
            .iter()
            .flatten()
            .filter_map(|&(i, why)| matches!(why, super::Refusal::DecisionLate).then_some(i));
        let Some(rev) = &self.revision else {
            return late.count() == 0;
        };
        let Some(look) = &self.look else { return false };
        if !(1..self.input_slots).contains(&rev.after)
            || (self.reserve_us != 0 && self.declined_at_us.is_none())
        {
            return false;
        }
        let at = look.start + rev.after;
        if late.any(|i| i < at || i >= look.end) {
            return false;
        }
        let mut previous = None;
        for &(i, _, submitted) in &rev.reused {
            if !look.contains(i) || i >= at || previous.is_some_and(|prev| i <= prev) {
                return false;
            }
            let earliest = ((at - i) as u64 * super::PERIOD).checked_add(rev.offset_us);
            if earliest.is_none_or(|t| submitted < t)
                || self.finish_us.samples[i].is_some_and(|finish| submitted > finish)
                || self
                    .declined_at(i)
                    .is_some_and(|declined| submitted > declined)
                || self.job(i).is_some_and(|job| job.submitted_us != submitted)
                || (self.finish_us.samples[i].is_none()
                    && self.declined_at(i).is_none()
                    && !matches!(
                        self.refused.iter().flatten().find(|r| r.0 == i),
                        Some((_, super::Refusal::QueueFull))
                    ))
            {
                return false;
            }
            previous = Some(i);
        }
        rev.valid_work(at)
    }

    pub(super) fn revision_detail(&self, source: usize) -> Option<String> {
        let rev = self.revision.as_ref()?;
        let look = self.look.as_ref()?;
        let ms = |us: u64| us as f64 / 1000.;
        let (_, old, submitted) = rev.reused.iter().find(|r| r.0 == source)?;
        let decision = (look.start + rev.after - source) as u64 * super::PERIOD + rev.offset_us;
        if let Some((_, rows, cpu)) = rev
            .draft_work
            .as_ref()
            .and_then(|w| w.iter().find(|r| r.0 == source && r.1 < 1080))
        {
            return Some(format!(
                "Edit +{:.3} ms · HQ reused +{:.3} ms · Old stopped at {rows}/1080 rows · {:.3} ms CPU",
                ms(decision),
                ms(*submitted),
                ms(*cpu)
            ));
        }
        let state = if *old < decision && *old < self.budget_us {
            "Ready before edit"
        } else if *old >= self.budget_us {
            "Old missed deadline"
        } else {
            "Not ready at edit"
        };
        Some(format!(
            "Regrade · Edit +{:.3} ms · Reused HQ +{:.3} ms · Old +{:.3} ms · {state}",
            ms(decision),
            ms(*submitted),
            ms(*old)
        ))
    }

    pub(super) fn valid_look(&self) -> bool {
        let Some(look) = &self.look else {
            return self
                .slowest_jobs
                .as_ref()
                .is_none_or(|jobs| jobs.iter().all(|j| j.alternate != Some(true)));
        };
        let samples = &self.finish_us.samples;
        self.camera_cycle.is_some()
            && look.start > 0
            && look.start < look.end
            && look.end < samples.len()
            && !look.process_list.is_empty()
            && self
                .process_list
                .as_deref()
                .is_some_and(|id| !id.is_empty() && id != look.process_list)
            && samples[look.start..look.end].iter().flatten().count() == look.verified
            && self.slowest_jobs.as_ref().is_none_or(|jobs| {
                jobs.iter()
                    .all(|job| job.alternate == Some(look.contains(job.source)))
            })
    }
}

#[test]
fn a_replacement_cannot_be_dispatched_before_the_decision_or_finish_before_dispatch() {
    let mut g = super::tests::fixture().grade;
    g.look = Some(Look {
        start: 13,
        end: 20,
        process_list: "second".into(),
        verified: 7,
    });
    g.finish_us.samples[13] = Some(222_000);
    g.revision = Some(Revision {
        cancel_drafts: None,
        draft_work: None,
        after: 7,
        offset_us: 70,
        reused: vec![(13, 86_000, 140_080)],
    });
    assert!(g.valid_revision());
    assert!(g.look_legend().contains("18.000 ms spare"));
    assert!(g.decision_tip().unwrap().contains("+99.930 ms"));
    g.programme.black_staged.push(13);
    assert_eq!(g.first_look_fault(), Some("Black"));
    assert!(!g.look_legend().contains("spare"));
    let original = g.programme.offset_us[13];
    g.programme.offset_us[13] = Some(super::PERIOD);
    assert_eq!(g.first_look_fault(), Some("Late black"));
    g.programme.offset_us[13] = None;
    assert_eq!(g.first_look_fault(), Some("Skipped"));
    g.programme.black_staged.clear();
    g.programme.offset_us[13] = Some(super::PERIOD);
    assert_eq!(g.first_look_fault(), Some("Late output"));
    g.programme.offset_us[13] = original;
    assert!(g.revision_detail(13).unwrap().contains("Ready before edit"));
    g.revision.as_mut().unwrap().reused[0].2 = 140_069;
    assert!(!g.valid_revision());
    g.revision.as_mut().unwrap().reused[0].2 = 222_001;
    assert!(!g.valid_revision());
    g.revision.as_mut().unwrap().reused[0] = (13, 157_000, 140_080);
    assert!(g.valid_revision());
    assert!(g.revision_detail(13).unwrap().contains("Not ready at edit"));
    let rev = g.revision.as_mut().unwrap();
    rev.draft_work = Some(vec![(13, 800, 28_000)]);
    rev.cancel_drafts = Some(false);
    assert!(!g.valid_revision());
    g.revision.as_mut().unwrap().cancel_drafts = Some(true);
    assert!(g.valid_revision());
    assert!(g.revision_detail(13).unwrap().contains("800/1080"));
    g.revision.as_mut().unwrap().draft_work.as_mut().unwrap()[0].2 = 158_000;
    assert!(!g.valid_revision());
    g.revision.as_mut().unwrap().draft_work.as_mut().unwrap()[0].2 = 28_000;
    // A requeued input is still a single loan when final admission
    // declines it. Its worker check must follow resubmission.
    g.reserve_us = g.budget_us - 140_000;
    g.finish_us.samples[13] = None;
    g.declined.push(13);
    g.declined_at_us = Some(vec![140_079]);
    assert!(!g.valid_revision());
    g.declined_at_us = Some(vec![140_080]);
    assert!(g.valid_revision());
    assert_eq!(g.loan_count(14, |_| true), 14);
    g.revision.as_mut().unwrap().reused[0].1 = 140_069;
    assert!(!g.valid_revision());
    g.revision.as_mut().unwrap().reused[0].1 = 157_000;
    g.revision
        .as_mut()
        .unwrap()
        .reused
        .push((13, 90_000, 140_100));
    assert!(!g.valid_revision());
}

impl super::View {
    pub(super) fn look_control(&self, cx: &super::Context<Self>) -> Option<gpui::AnyElement> {
        let g = &self.report.grade;
        let look = g.look.as_ref()?;
        let source = self.slot - self.report.delay(self.anchor);
        let (label, at) = if look.contains(source) {
            ("Return", look.end)
        } else {
            ("Look", look.start)
        };
        let tip = format!(
            "Sources {}–{} · {} verified · {} → {}",
            look.start,
            look.end - 1,
            look.verified,
            g.process_list.as_deref()?,
            look.process_list
        );
        Some(
            super::text(format!("V  {label} {at} ›"), super::BLUE)
                .id(("visit-look", at))
                .cursor_pointer()
                .px_2()
                .bg(rgb(super::PANEL))
                .hover(|el| el.bg(rgb(0x25435b)))
                .tooltip(move |_, cx| cx.new(|_| crate::pipeline::TimelineTip(tip.clone())).into())
                .on_click(cx.listener(|v, _, _, cx| v.next_look(cx)))
                .into_any_element(),
        )
    }

    pub(super) fn next_look(&mut self, cx: &mut super::Context<Self>) {
        if let Some((slot, lane)) = self.report.look_boundary(self.slot, self.anchor) {
            self.slot = slot;
            self.anchor = lane;
            cx.notify();
        }
    }
}

#[test]
fn same_angle_lab_tracks_primary_hq_and_only_whole_ticks_before_presentation() {
    use replay_pipeline::rehearsal::Change;
    let mut r = super::tests::fixture();
    r.first_grain = Some(1000);
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    r.grade.look = Some(Look {
        start: 1,
        end: 2,
        process_list: "second".into(),
        verified: 1,
    });
    r.grade.revision = Some(Revision {
        after: r.grade.input_slots - 1,
        offset_us: 68,
        reused: vec![],
        cancel_drafts: None,
        draft_work: None,
    });
    r.missing_masks = vec![(1, 2)];
    let setup = r.rehearsal(1).unwrap();
    assert_eq!(setup.draft.change, Change::Grade);
    assert_eq!(setup.draft.notice, 1);
    assert_eq!(setup.draft.end, 2);
    assert_eq!(setup.probe.unwrap().rotation.unwrap().cameras, ['A', 'B']);
    assert!(setup.trace.unwrap()[1][1].is_none());
    r.missing_masks = vec![(1, 1)];
    assert!(r.rehearsal(1).is_err());
    r.grade.programme.black_staged = vec![1];
    assert!(r.rehearsal(1).is_ok());
    assert!(r.rehearsal(2).is_ok());
    assert!(r.rehearsal(3).is_err());
}

#[test]
fn both_boundaries_follow_the_selected_source_on_either_clock() {
    let mut r = super::tests::fixture();
    r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
    r.grade.process_list = Some("base".into());
    r.grade.look = Some(Look {
        start: 13,
        end: 14,
        process_list: "alternate".into(),
        verified: 1,
    });
    assert!(r.grade.valid_look());
    for release in [false, true] {
        r.release = release;
        for lane in 0..6 {
            let target = if lane == 5 { 5 } else { 4 };
            for (source, boundary) in [(12, 13), (13, 14), (14, 13)] {
                assert_eq!(
                    r.look_boundary(source + r.delay(lane), lane),
                    Some((boundary + r.delay(target), target))
                );
            }
        }
    }
    let look = r.grade.look.as_mut().unwrap();
    look.verified = 0;
    assert!(!r.grade.valid_look());
    r.grade.finish_us.samples[13] = None;
    assert!(r.grade.valid_look());
    r.grade.look.as_mut().unwrap().end = 188;
    assert!(!r.grade.valid_look());
}

impl Report {
    pub(super) fn look_boundary(&self, slot: usize, lane: usize) -> Option<(usize, usize)> {
        let source = slot.checked_sub(self.delay(lane))?;
        let look = self.grade.look.as_ref()?;
        let next = if look.contains(source) {
            look.end
        } else {
            look.start
        };
        let target = lane.max(4);
        Some((next + self.delay(target), target))
    }
}
