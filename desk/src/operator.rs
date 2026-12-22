//! A published picture, an upcoming schedule and a production switcher
//! tally are distinct observations. Only the first two are available here.
use super::{AMBER, MINT, MUTED, Picture, Queued, Snapshot, panel};
use gpui::{div, prelude::*, rgb};

pub fn seconds(ticks: u64) -> String {
    format!("{}.{:02} s", ticks / 50, (ticks % 50) * 2)
}

fn speed(name: &str) -> &str {
    match name {
        "normal" => "1×",
        "half" => "½×",
        "quarter" => "¼×",
        other => other,
    }
}

impl Snapshot {
    /// Show actual returns prominently. The switcher's choice of source
    /// cannot be determined from the replay server's schedule.
    pub fn director(&self, stale: bool) -> gpui::Div {
        let i = &self.inspection;
        let mut cards = div().flex().gap_4();
        for (title, report, picture, next) in [
            (
                "Replay programme",
                &self.programme_output,
                &i.programme,
                &self.next_programme,
            ),
            (
                "Preview",
                &self.preview_output,
                &i.preview,
                &self.next_preview,
            ),
        ]
        .into_iter()
        .take(if self.inputs[1].is_some() { 2 } else { 1 })
        {
            let mut card = div().flex().flex_col().flex_1().gap_3();
            let (label, warn) = report
                .as_ref()
                .map(|r| r.director_label())
                .unwrap_or(("No publication data".into(), true));
            card = card.child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xl().child(title))
                    .child(
                        div()
                            .text_color(rgb(if warn { AMBER } else { MUTED }))
                            .child(label),
                    ),
            );
            if let Some(report) = report {
                card = card.child(report.screen(292.));
            }
            let imminent = picture
                .as_ref()
                .and_then(|p| p.return_point.as_ref())
                .is_some_and(|r| r.remaining_ticks <= 100);
            card = card
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child("Scheduled timing"),
                )
                .child(
                    div()
                        .text_2xl()
                        .text_color(rgb(if stale || imminent { AMBER } else { MINT }))
                        .child(self.call(picture.as_ref(), next.as_ref(), stale)),
                );
            if !stale && let Some(shot) = next {
                let evidence = match shot.first_delivery.as_deref() {
                    Some("ready") => "First picture buffered",
                    Some("reading" | "recorded") => "First picture not yet buffered",
                    _ => "First picture unconfirmed",
                };
                card = card.child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                    "Next: {}   ·   {evidence}",
                    self.camera(&shot.source)
                )));
            }
            cards = cards.child(card);
        }
        div().flex().flex_col().gap_5().child(cards).child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child("Replay returns only   ·   Switcher tally unavailable"),
        )
    }

    fn call(&self, picture: Option<&Picture>, queued: Option<&Queued>, stale: bool) -> String {
        if stale {
            return "Clock stale — timing unavailable".into();
        }
        if let Some(p) = picture
            && let Some(ret) = &p.return_point
        {
            if ret.output_grain.is_none() {
                return "Return outside clock range".into();
            }
            let target = ret
                .source
                .as_ref()
                .map_or("black", |source| self.camera(source));
            let rate = p
                .insert
                .as_ref()
                .map_or("Replay", |insert| speed(&insert.speed));
            return format!(
                "{rate}   ·   {} to feed {target}",
                seconds(ret.remaining_ticks)
            );
        }
        if let Some(next) = queued {
            return format!(
                "{} {} in {}   ·   {} long",
                self.camera(&next.source),
                speed(&next.speed),
                seconds(next.at.saturating_sub(self.inspection.tick)),
                seconds(next.finish.saturating_sub(next.at))
            );
        }
        match picture {
            Some(p) => format!("Feed {}", self.camera(&p.grain.source)),
            None => "Black".to_owned(),
        }
    }

    pub fn operator(&self, stale: bool) -> gpui::Div {
        let i = &self.inspection;
        let mut buses = div().flex().gap_3();
        for (index, (title, colour, report, picture, queued, route)) in [
            (
                "REPLAY PROGRAMME",
                AMBER,
                &self.programme_output,
                &i.programme,
                &self.next_programme,
                &self.programme_cut,
            ),
            (
                "PREVIEW",
                MINT,
                &self.preview_output,
                &i.preview,
                &self.next_preview,
                &self.preview_cut,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            if index == 1 && self.inputs[1].is_none() {
                break;
            }
            let mut card = panel(title.into(), colour);
            if let Some(report) = report {
                card = card.child(report.monitor(250.));
            }
            card = card
                .child(div().text_sm().text_color(rgb(MUTED)).child("SCHEDULE"))
                .child(
                    div()
                        .text_xl()
                        .child(self.call(picture.as_ref(), queued.as_ref(), stale)),
                );
            if !stale {
                if let Some(q) = queued {
                    let first = q.first_delivery.as_deref().unwrap_or("unknown");
                    card = card.child(
                        div()
                            .text_sm()
                            .text_color(rgb(if first == "ready" { MINT } else { AMBER }))
                            .child(format!(
                                "Next shot {}   ·   first Grain {first}",
                                self.camera(&q.source)
                            )),
                    );
                }
                if let Some(cut) = route {
                    card = card.child(format!(
                        "Feed cut to {} in {}",
                        self.camera(&cut.source),
                        seconds(cut.at.saturating_sub(i.tick))
                    ));
                }
            }
            buses = buses.child(card);
        }
        let warn =
            self.misses > 0 || self.capture_gaps > 0 || self.late_outputs > 0 || self.dropped > 0;
        let mut coverage = div().flex().flex_wrap().gap_4().text_sm();
        if !stale {
            for input in self.inputs.iter().flatten() {
                let n = input.cue_frames();
                coverage = coverage.child(
                    div()
                        .text_color(rgb(if n == 0 { AMBER } else { MINT }))
                        .child(format!(
                            "{}   ·   {} available for replay",
                            self.camera(&input.source),
                            seconds(n)
                        )),
                );
            }
            if let Some([start, end, until]) = self.latest_mark {
                coverage = coverage.child(format!(
                    "Mark {}   ·   expires in {}",
                    seconds(end - start),
                    seconds(until - i.tick)
                ));
            }
        }
        div().flex().flex_col().gap_3().child(buses)
            .when(!stale,|row|row.child(coverage))
            .child(div().text_sm().text_color(rgb(MUTED)).child(format!("Epoch {}    ·    Tick {}    ·    Sampled server timing    ·    Switcher tally unavailable",i.epoch,i.tick)))
            .when(warn,|row|row.child(div().text_color(rgb(AMBER)).child(format!("Session: {} misses   ·   {} capture gaps   ·   {} late outputs   ·   {} telemetry drops",self.misses,self.capture_gaps,self.late_outputs,self.dropped))))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stale_clock_hides_return_countdown() {
        let s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let p = s.inspection.preview.as_ref();
        let n = p.unwrap().return_point.as_ref().unwrap().remaining_ticks;
        assert!(s.call(p, None, false).contains(&super::seconds(n)));
        assert!(!s.call(p, None, true).contains(" to feed"));
        assert_eq!(super::seconds(53), "1.06 s");
    }
}
