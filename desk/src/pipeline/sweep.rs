//! Measure the whole bounded lead range: eager work may be invalidated
//! by an edit, so increasing lead isn't assumed to improve the result.
use super::{AMBER, ArrivalTrace, BLUE, Lab, MINT, MUTED, Scenario, text};
use gpui::{Context, prelude::*, rgb};

#[derive(serde::Serialize)]
pub(super) struct Sweep {
    misses_by_lead: Vec<usize>,
    new_misses_by_lead: Vec<usize>,
    best_lead: u8,
    best_misses: usize,
    minimum_margin_ms_by_lead: Vec<Option<u64>>,
    margin_lead: Option<u8>,
    delay_at_current_lead: Vec<Delay>,
    best_delay_seconds: u8,
    joint_rescue: Option<Rescue>,
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize)]
struct Rescue {
    seconds: u8,
    lead: u8,
    minimum_margin_ms: u64,
}

// Only searched if changing either setting alone still loses pictures.
// Complete the whole lead sweep at the first feasible delay: a later
// revision can invalidate speculative work, so lead is not monotonic.
fn rescue(s: Scenario, trace: Option<&ArrivalTrace>, baseline: &super::Report) -> Option<Rescue> {
    let mut earliest = 10 * 50;
    for f in &baseline.frames {
        let needed =
            f.recorded?.saturating_sub(f.plan.production.timestamp) + u64::from(s.minimum_notice());
        earliest = earliest.max(needed);
    }
    // Beyond this delay every selected Grain is recorded by the
    // earliest possible read. Include original A even under the insert:
    // discarded work can compete with a revision. Whole-second shifts
    // preserve fractional service phase at 50 ticks/s.
    let extra = trace.map_or(0, |rows| {
        rows.iter().flatten().flatten().copied().max().unwrap_or(0)
    });
    let latest = u64::from(s.arrival) + u64::from(extra) + u64::from(s.minimum_notice());
    let ceiling = (latest + 50).div_ceil(50).clamp(10, 30);
    for seconds in earliest.div_ceil(50)..=ceiling {
        let seconds = u8::try_from(seconds).ok()?;
        if seconds == s.delay_seconds {
            continue;
        }
        let mut best = None;
        for lead in 0..=50 {
            if lead == s.ahead {
                continue;
            }
            let candidate = Scenario {
                delay_seconds: seconds,
                ahead: lead,
                ..s
            }
            .run_with(trace)
            .ok()?;
            if let Some(ms) = spare(&candidate)
                && best.is_none_or(|b: Rescue| ms > b.minimum_margin_ms)
            {
                best = Some(Rescue {
                    seconds,
                    lead,
                    minimum_margin_ms: ms,
                });
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

#[derive(serde::Serialize)]
struct Delay {
    seconds: u8,
    misses: usize,
    new_misses: usize,
    minimum_margin_ms: Option<u64>,
}

fn spare(report: &super::Report) -> Option<u64> {
    (report.misses == 0).then(|| {
        report
            .frames
            .iter()
            .map(|f| (f.plan.render_by - f.finished.unwrap()) * 20)
            .min()
            .unwrap()
    })
}

pub(super) fn compare(s: Scenario, trace: Option<&ArrivalTrace>) -> Option<Sweep> {
    let baseline = s.run_with(trace).ok()?;
    let mut misses_by_lead = Vec::with_capacity(51);
    let mut new_misses_by_lead = Vec::with_capacity(51);
    let mut best = (baseline.misses, s.ahead);
    let mut margins = Vec::with_capacity(51);
    let mut strongest = None;
    // A smaller count alone can hide a newly missed cut or return.
    let regressions = |candidate: &super::Report| {
        baseline
            .frames
            .iter()
            .zip(&candidate.frames)
            .filter(|(old, new)| old.picture().is_some() && new.picture().is_none())
            .count()
    };
    for ahead in 0..=50 {
        let candidate = Scenario { ahead, ..s }.run_with(trace).ok()?;
        let new_misses = regressions(&candidate);
        if new_misses == 0 {
            best = best.min((candidate.misses, ahead));
        }
        // A single hole disqualifies the whole run from a margin claim.
        let margin = spare(&candidate);
        if let Some(ms) = margin
            && strongest.is_none_or(|(old, _)| ms > old)
        {
            strongest = Some((ms, ahead));
        }
        margins.push(margin);
        misses_by_lead.push(candidate.misses);
        new_misses_by_lead.push(new_misses);
    }
    let mut delays = Vec::with_capacity(21);
    for seconds in 10..=30 {
        let candidate = Scenario {
            delay_seconds: seconds,
            ..s
        }
        .run_with(trace)
        .ok()?;
        delays.push(Delay {
            seconds,
            misses: candidate.misses,
            new_misses: regressions(&candidate),
            minimum_margin_ms: spare(&candidate),
        });
    }
    let best_delay_seconds = delays
        .iter()
        .filter(|d| d.new_misses == 0)
        .min_by_key(|d| (d.misses, std::cmp::Reverse(d.minimum_margin_ms), d.seconds))?
        .seconds;
    let joint_rescue = if best.0 > 0 && delays.iter().all(|d| d.misses > 0) {
        rescue(s, trace, &baseline)
    } else {
        None
    };
    Some(Sweep {
        joint_rescue,
        delay_at_current_lead: delays,
        best_delay_seconds,
        best_lead: best.1,
        best_misses: best.0,
        misses_by_lead,
        new_misses_by_lead,
        minimum_margin_ms_by_lead: margins,
        margin_lead: strongest.map(|(_, ahead)| ahead),
    })
}

#[derive(Default)]
pub(super) enum Search {
    #[default]
    Idle,
    Running,
    Ready(Sweep),
    Failed,
}

impl Search {
    pub(super) fn invalidate(&mut self) {
        if !matches!(self, Self::Running) {
            *self = Self::Idle;
        }
    }
}

impl Lab {
    pub(super) fn joint_action(&mut self, cx: &mut Context<Self>) {
        if self.inspect.is_none()
            && let Search::Ready(r) = &self.sweep
            && let Some(choice) = r.joint_rescue
        {
            self.field = 1;
            self.replace(Scenario {
                delay_seconds: choice.seconds,
                ahead: choice.lead,
                ..self.draft
            });
            cx.notify();
        }
    }

    pub(super) fn delay_action(&mut self, cx: &mut Context<Self>) {
        if let Search::Ready(result) = &self.sweep
            && self.inspect.is_none()
            && result.joint_rescue.is_none()
            && result.delay_at_current_lead[usize::from(result.best_delay_seconds - 10)].misses
                < super::FRAMES
            && result.best_delay_seconds != self.draft.delay_seconds
        {
            let delay_seconds = result.best_delay_seconds;
            self.field = 1;
            self.replace(Scenario {
                delay_seconds,
                ..self.draft
            });
            cx.notify();
        }
    }

    pub(super) fn delay_result(&self, cx: &Context<Self>) -> Option<gpui::Div> {
        let Search::Ready(result) = &self.sweep else {
            return None;
        };
        let s = self.draft;
        if let Some(choice) = result.joint_rescue {
            let Rescue {
                seconds,
                lead,
                minimum_margin_ms: ms,
            } = choice;
            return Some(
                gpui::div().child(
                    text(
                        format!(
                            "J · Use {seconds} s + {lead} fr together · All ready · {ms} ms spare"
                        ),
                        BLUE,
                    )
                    .id("joint-rescue")
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(move |lab, _, _, cx| {
                        if lab.draft == s
                            && matches!(&lab.sweep,Search::Ready(r) if r.joint_rescue==Some(choice))
                        {
                            lab.joint_action(cx);
                        }
                    })),
                ),
            );
        }
        let seconds = result.best_delay_seconds;
        let d = &result.delay_at_current_lead[usize::from(seconds - 10)];
        if d.misses == super::FRAMES {
            return Some(text("No pictures delivered at any tested delay", AMBER));
        }
        let outcome = d.minimum_margin_ms.map_or_else(
            || format!("{} missed", d.misses),
            |ms| format!("{ms} ms spare"),
        );
        if seconds == s.delay_seconds {
            return Some(text(
                format!("Delay {seconds} s · No gain at this lead · {outcome}"),
                MUTED,
            ));
        }
        Some(
            gpui::div().child(
                text(
                    format!(
                        "D · Use {seconds} s delay at {} fr lead · {outcome}",
                        s.ahead
                    ),
                    BLUE,
                )
                .id("apply-delay")
                .cursor_pointer()
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(move |lab, _, _, cx| {
                    if lab.draft == s
                        && matches!(&lab.sweep,Search::Ready(r) if r.best_delay_seconds==seconds)
                    {
                        lab.delay_action(cx);
                    }
                })),
            ),
        )
    }

    pub(super) fn margin_action(&mut self, cx: &mut Context<Self>) {
        if let Search::Ready(result) = &self.sweep
            && let Some(ahead) = result.margin_lead
            && ahead != result.best_lead
            && ahead != self.draft.ahead
        {
            self.field = 2;
            self.replace(Scenario {
                ahead,
                ..self.draft
            });
            cx.notify();
        }
    }

    pub(super) fn lead_action(&mut self, cx: &mut Context<Self>) {
        if self.model.is_none() {
            return;
        }
        let s = self.draft;
        match &self.sweep {
            Search::Running => return,
            Search::Ready(result)
                if result.best_misses == super::FRAMES || result.joint_rescue.is_some() =>
            {
                return;
            }
            Search::Ready(result) => {
                self.field = 2;
                self.replace(Scenario {
                    ahead: result.best_lead,
                    ..s
                });
            }
            Search::Idle | Search::Failed => {
                self.sweep = Search::Running;
                let trace = self.trace.clone();
                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { compare(s, trace.as_deref()) })
                        .await;
                    let _ = this.update(cx, |lab, cx| {
                        lab.sweep = if lab.draft == s {
                            result.map_or(Search::Failed, Search::Ready)
                        } else {
                            Search::Idle
                        };
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    pub(super) fn lead_control(&self, cx: &Context<Self>) -> Option<gpui::Div> {
        self.model.as_ref()?;
        let s = self.draft;
        let (label, colour, target) = match &self.sweep {
            Search::Idle => ("L · Compare lead and delay".into(), BLUE, None),
            Search::Running => return Some(text("Testing 0–50 frames and 10–30 s…", MUTED)),
            Search::Failed => ("L · Comparison failed · Retry".into(), AMBER, None),
            Search::Ready(result) => {
                let n = result.best_lead;
                let misses = result.best_misses;
                if result.joint_rescue.is_some() {
                    return Some(text(
                        if self.inspect.is_some() {
                            "Esc · See combined fix"
                        } else {
                            "Neither lead nor delay alone covers all pictures"
                        },
                        MUTED,
                    ));
                }
                if misses == super::FRAMES {
                    return Some(text("Changing lead alone delivers no pictures", AMBER));
                }
                let colour = if misses == 0 { MINT } else { AMBER };
                if let Some(h) = result.margin_lead {
                    let choice = |lead: u8, key: &'static str, heading: &str| {
                        let ms = result.minimum_margin_ms_by_lead[usize::from(lead)].unwrap();
                        let active = lead == s.ahead;
                        let prefix = if active { "Current" } else { key };
                        let label = format!("{prefix} · {heading} {lead} fr · {ms} ms spare");
                        text(label, if active { MINT } else { BLUE })
                            .id(key)
                            .rounded_md()
                            .p_1()
                            .when(!active, |el| {
                                el.cursor_pointer()
                                    .hover(|el| el.bg(rgb(0x25435b)))
                                    .on_click(cx.listener(move |lab, _, _, cx| {
                                        let Search::Ready(r) = &lab.sweep else { return };
                                        if lab.draft == s
                                            && r.best_lead == n
                                            && r.margin_lead == Some(h)
                                        {
                                            if lead == n {
                                                lab.lead_action(cx);
                                            } else {
                                                lab.margin_action(cx);
                                            }
                                        }
                                    }))
                            })
                    };
                    return Some(
                        super::row()
                            .flex_wrap()
                            .child(choice(n, "L", "Minimum"))
                            .when(h != n, |el| el.child(choice(h, "H", "Headroom"))),
                    );
                }
                let label = format!("Lead {n} fr · {misses} missed");
                if n == s.ahead {
                    return Some(text(label, colour));
                }
                (format!("{label} · L to apply"), colour, Some(n))
            }
        };
        Some(
            gpui::div().child(
                text(label, colour)
                    .id("lead-search")
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(move |lab, _, _, cx| {
                        let current = match &lab.sweep {
                            Search::Ready(r) => Some(r.best_lead),
                            _ => None,
                        };
                        if lab.draft == s && current == target {
                            lab.lead_action(cx);
                        }
                    })),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_pipeline::rehearsal::FRAMES;

    #[test]
    fn late_ingress_and_stalls_can_require_both_settings() {
        let s = Scenario {
            arrival: 500,
            ahead: 0,
            ..Scenario::default()
        };
        let sweep = compare(s, None).unwrap();
        assert_eq!(sweep.best_misses, FRAMES);
        assert!(sweep.delay_at_current_lead.iter().all(|d| d.misses > 0));
        let choice = sweep.joint_rescue.unwrap();
        assert_eq!(
            choice,
            Rescue {
                seconds: 11,
                lead: 19,
                minimum_margin_ms: 140
            }
        );
        let selected = Scenario {
            delay_seconds: choice.seconds,
            ahead: choice.lead,
            ..s
        }
        .run()
        .unwrap();
        assert!(selected.frames.iter().all(|f| f.picture().is_some()));
        let mut trace = [[Some(0); 2]; FRAMES];
        trace[s.at][1] = Some(50);
        let delayed = compare(s, Some(&trace)).unwrap().joint_rescue.unwrap();
        assert_eq!(delayed.seconds, 12);
        trace[s.at][1] = None;
        assert!(compare(s, Some(&trace)).unwrap().joint_rescue.is_none());
    }

    #[test]
    fn lower_total_cannot_trade_away_a_previously_delivered_picture() {
        let s: Scenario = "DMFP3:10:50:9:20:57:9:grade:73:15:5:101".parse().unwrap();
        let sweep = compare(s, None).unwrap();
        // Lead 29 drops picture 75, which the original lead of 20 delivered.
        assert!(sweep.misses_by_lead[29] < sweep.best_misses);
        assert_eq!(sweep.new_misses_by_lead[29], 1);
        assert_eq!(sweep.new_misses_by_lead[usize::from(sweep.best_lead)], 0);
        assert!(sweep.best_misses < sweep.misses_by_lead[20]);
    }

    #[test]
    fn delay_can_rescue_late_ingress_but_not_restore_missing_hq() {
        let s = Scenario {
            arrival: 500,
            ..Scenario::default()
        };
        let mut trace = [[Some(0); 2]; FRAMES];
        trace[s.at][1] = Some(50);
        let late = compare(s, Some(&trace)).unwrap();
        assert_eq!(late.best_delay_seconds, 12);
        assert_eq!(late.best_misses, FRAMES);
        // B's later indices queue behind the late picture. The read,
        // render and handoff each need one more tick after that release.
        assert_eq!(late.delay_at_current_lead[1].misses, 3);
        assert_eq!(late.delay_at_current_lead[2].minimum_margin_ms, Some(140));
        trace[s.at][1] = None;
        let lost = compare(s, Some(&trace)).unwrap();
        assert_eq!(lost.best_delay_seconds, 11);
        assert!(
            lost.delay_at_current_lead
                .iter()
                .all(|d| d.misses >= 1 && d.minimum_margin_ms.is_none())
        );
    }

    #[test]
    fn a_lead_can_cover_a_stall_but_never_replaces_a_lost_source() {
        let s = Scenario::default();
        let clean = compare(s, None).unwrap();
        assert!(clean.best_lead > 0);
        assert_eq!(clean.best_misses, 0);
        let high = clean.margin_lead.unwrap();
        assert!(high > clean.best_lead);
        let strongest = clean.minimum_margin_ms_by_lead[usize::from(high)];
        assert!(strongest > clean.minimum_margin_ms_by_lead[usize::from(clean.best_lead)]);
        assert_eq!(
            clean.minimum_margin_ms_by_lead.iter().max(),
            Some(&strongest)
        );
        assert_eq!(clean.new_misses_by_lead[0], clean.misses_by_lead[0]);
        let mut trace = [[Some(0); 2]; FRAMES];
        trace[s.at][1] = None;
        let loss = compare(s, Some(&trace)).unwrap();
        assert!(loss.joint_rescue.is_none());
        assert_eq!(loss.best_misses, 1);
        assert!(loss.margin_lead.is_none());
        assert_eq!(loss.misses_by_lead.len(), 51);
        assert!(
            loss.misses_by_lead[..usize::from(loss.best_lead)]
                .iter()
                .all(|&n| n > 1)
        );
    }
}
