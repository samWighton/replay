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
        div().flex().flex_col().gap_3().child(buses)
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
