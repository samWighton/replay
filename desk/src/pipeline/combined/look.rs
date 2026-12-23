//! A measured ProcessList replacement is a source interval, not a
//! change to every job running at a particular release-clock instant.
use super::{Grade, Report};
use gpui::{prelude::*, rgb};
use serde::Deserialize;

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
        let target = if lane == 5 { 5 } else { 4 };
        Some((next + self.delay(target), target))
    }
}
