//! A published picture, an upcoming schedule and a production switcher
//! tally are distinct observations. Only the first two are available here.
use super::{AMBER, MINT, MUTED, Picture, Queued, Return, Snapshot, panel};
use gpui::{div, prelude::*, px, rgb};

/// Image ceilings. Returns shrink further to fit the actual wrapped
/// controls, timing and footer rather than guessing their line counts.
#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub compact: bool,
    pub review: f32,
    replay: f32,
    director: f32,
}

impl Layout {
    pub fn new(viewport: gpui::Size<gpui::Pixels>) -> Self {
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let image = |margins: f32, reserved: f32, limit: f32| {
            ((width - margins) * 9. / 32.)
                .min(height - reserved)
                .clamp(112., limit)
        };
        Self {
            compact: width < 1000. || height < 700.,
            review: image(60., 460., 280.),
            replay: image(140., 350., 420.),
            director: image(64., 270., 520.),
        }
    }
}

pub fn seconds(ticks: u64) -> String {
    format!("{}.{:02} s", ticks / 50, (ticks % 50) * 2)
}

/// Editorial labels name the first and last visible pictures. Commands
/// and receipts retain their exclusive end.
pub(crate) fn pictures(start: u64, end: u64) -> String {
    if start >= end {
        return "—".into();
    }
    if end - start == 1 {
        start.to_string()
    } else {
        format!("{start}–{}", end - 1)
    }
}

fn speed(name: &str) -> &str {
    match name {
        "normal" => "1×",
        "half" => "½×",
        "quarter" => "¼×",
        other => other,
    }
}

// A new booking need not be a visible cut. Compare exclusive source
// boundaries, not the currently displayed Grain or the final feed return.
fn same_rate_cut(p: &Picture, q: &Queued, tick: u64) -> Option<String> {
    let active = p.insert.as_ref()?;
    let (start, end, at) = (active.start?, active.end?, active.at?);
    if active.finish != Some(q.at)
        || at > tick
        || tick >= q.at
        || active.source.as_ref()? != &q.source
        || q.start >= q.end
    {
        return None;
    }
    let scale = match active.speed.as_str() {
        "normal" => 1,
        "half" => 2,
        "quarter" => 4,
        "freeze" => {
            return (start == p.grain.source_tick
                && start != q.start
                && start.checked_add(1) == Some(end)
                && q.start.checked_add(1) == Some(q.end))
            .then(|| "Still change".into());
        }
        _ => return None,
    };
    if end.checked_sub(start)?.checked_mul(scale)? != q.at - at
        || start.checked_add((tick - at) / scale)? != p.grain.source_tick
        || (q.end - q.start).checked_mul(scale)? != q.finish.checked_sub(q.at)?
        || end == q.start
    {
        return None;
    }
    let direction = if q.start < end { "back" } else { "forward" };
    Some(format!("Jump {direction} {} fr", end.abs_diff(q.start)))
}

struct Timing {
    headline: String,
    emphasis: bool,
    return_picture: Option<(&'static str, u32)>,
    next_picture: Option<(String, u32)>,
    detail: Option<(String, u32)>,
    feed_cut: Option<String>,
}

impl Timing {
    fn new(headline: String, emphasis: bool) -> Self {
        Self {
            headline,
            emphasis,
            return_picture: None,
            next_picture: None,
            detail: None,
            feed_cut: None,
        }
    }

    fn view(self, director: bool, compact: bool) -> gpui::Div {
        let mut row = div().flex().flex_wrap().gap_x_3().gap_y_1().text_sm();
        let details = self.return_picture.is_some() || self.next_picture.is_some();
        if let Some((label, colour)) = self.return_picture {
            row = row.child(div().text_color(rgb(colour)).child(label));
        }
        if let Some((label, colour)) = self.next_picture {
            row = row.child(div().text_color(rgb(colour)).child(label));
        }
        let line = if director {
            div().text_2xl()
        } else {
            div().text_xl()
        };
        let title = div().text_sm().text_color(rgb(MUTED)).child("SCHEDULE");
        let headline = line
            .text_color(rgb(if self.emphasis { AMBER } else { MINT }))
            .child(self.headline);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .child(if compact && !director {
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .child(title)
                    .child(headline.text_base())
            } else {
                div().flex().flex_col().gap_1().child(title).child(headline)
            })
            .when(details, |card| card.child(row))
            .when_some(self.detail, |card, (label, colour)| {
                card.child(div().text_sm().text_color(rgb(colour)).child(label))
            })
            .when_some(self.feed_cut, |card, label| {
                card.child(div().text_sm().child(label))
            })
    }
}

impl Snapshot {
    // This is a hole in the underlying camera, independent of routing or
    // inserts. Never predict a programme miss from it.
    pub(super) fn feed_warning(&self, stale: bool) -> Option<String> {
        if stale {
            return None;
        }
        let mut warnings = self.inputs.iter().flatten().filter_map(|input| {
            let [start, end] = input.upcoming_gap?;
            let left = (start + self.delay).saturating_sub(self.inspection.tick);
            let when = if left == 0 {
                "now".into()
            } else {
                format!("in {}", seconds(left))
            };
            Some(format!(
                "{} feed gap {when} · {} fr",
                self.camera(&input.source),
                end - start
            ))
        });
        let mut label = warnings.next()?;
        for warning in warnings {
            label.push_str("     /     ");
            label.push_str(&warning);
        }
        Some(label)
    }

    fn feed_alert(&self, stale: bool) -> Option<gpui::Div> {
        self.feed_warning(stale)
            .map(|label| div().flex_none().text_color(rgb(AMBER)).child(label))
    }

    /// Show actual returns prominently. The switcher's choice of source
    /// cannot be determined from the replay server's schedule.
    pub fn director(&self, stale: bool, layout: Layout) -> gpui::Div {
        let i = &self.inspection;
        let mut cards = div()
            .id("director-returns")
            .flex()
            .pb(px(1.))
            .min_h(px(0.))
            .overflow_y_scroll()
            .gap_4();
        for (index, (title, report, picture, next)) in [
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
        .enumerate()
        {
            let mut card = div().flex().flex_col().flex_1().min_w(px(0.)).gap_3();
            let (label, warn) = report
                .as_ref()
                .map(|r| r.director_label())
                .unwrap_or(("No publication data".into(), true));
            card = card.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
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
                card = card.child(return_screen(report, layout.director, stale));
            }
            card = card.child(
                self.bus_timing(index, picture.as_ref(), next.as_ref(), stale)
                    .view(true, layout.compact),
            );
            cards = cards
                .child(card.children(report.as_ref().and_then(|r| recent_substitution(r, stale))));
        }
        div()
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .children(self.feed_alert(stale))
            .child(cards)
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("Replay returns only   ·   Switcher tally unavailable"),
            )
    }

    fn return_picture(&self, ret: &Return) -> (&'static str, u32) {
        let Some(feed) = ret.feed.as_ref().filter(|f| {
            ret.source.as_ref() == Some(&f.source)
                && self.camera(&f.source) != "?"
                && ret.at.checked_sub(self.delay) == Some(f.source_tick)
        }) else {
            return ("Return picture unconfirmed", AMBER);
        };
        if feed.capture_gap.is_some() {
            return ("Return: capture gap", AMBER);
        }
        if feed.capture_pending == Some(true) {
            return ("Return: awaiting capture", MUTED);
        }
        match feed.delivery.as_str() {
            "ready" => ("Return picture buffered", MINT),
            "recorded" => ("Return: recorded, not buffered", MUTED),
            "reading" => ("Return: reading", MUTED),
            "writing" => ("Return: recording", MUTED),
            "missing" if feed.capture_pending == Some(false) => ("Return picture missing", AMBER),
            "failed" => ("Return: delivery failed", AMBER),
            _ => ("Return picture unconfirmed", AMBER),
        }
    }

    fn bus_timing(
        &self,
        index: usize,
        picture: Option<&Picture>,
        queued: Option<&Queued>,
        stale: bool,
    ) -> Timing {
        let mut timing = self.timing(picture, queued, stale);
        if !stale {
            let route = if index == 0 {
                &self.programme_cut
            } else {
                &self.preview_cut
            };
            timing.feed_cut = route.as_ref().map(|cut| {
                let camera = self.camera(&cut.source);
                let remaining = seconds(cut.at.saturating_sub(self.inspection.tick));
                let context = match picture.and_then(|p| p.return_point.as_ref()) {
                    Some(ret) if cut.at < ret.at => " · under insert",
                    Some(ret)
                        if cut.at == ret.at && !(index == 1 && self.preview_cue.is_some()) =>
                    {
                        " · at OUT"
                    }
                    _ => "",
                };
                format!("Feed cut to {camera} in {remaining}{context}")
            });
        }
        if index == 1
            && !stale
            && let Some(cue) = &self.preview_cue
        {
            timing.headline = cue.countdown(self);
            let (window, warn) = cue.roll_window(self);
            timing.detail = Some((
                format!(
                    "{} · {} source   ·   {window}",
                    cue.range_label(),
                    seconds(cue.source_frames())
                ),
                if warn { AMBER } else { MUTED },
            ));
            // An adjacent booking takes precedence over the eventual
            // return. Never attach a later feed's readiness to that shot.
            let expiry = cue.finish();
            let ret = picture
                .and_then(|p| p.return_point.as_ref())
                .filter(|r| r.at == expiry && r.output_grain.is_some());
            timing.next_picture = if let Some(q) = queued.filter(|q| q.at == expiry) {
                timing.return_picture = None;
                Some((
                    format!(
                        "Expiry → {} {} insert",
                        self.camera(&q.source),
                        speed(&q.speed)
                    ),
                    MINT,
                ))
            } else if let Some(r) = ret {
                Some(match &r.source {
                    Some(source) => (format!("Expiry → delayed {}", self.camera(source)), MUTED),
                    None => ("Expiry → BLACK".into(), AMBER),
                })
            } else {
                timing.return_picture = None;
                None
            };
        } else if !stale && picture.is_none_or(|p| p.insert.is_none()) {
            let output = if index == 0 {
                &self.programme_output
            } else {
                &self.preview_output
            };
            timing.detail = output
                .as_ref()
                .and_then(|report| report.return_label(self.inspection.tick));
        }
        timing
    }

    fn timing(&self, picture: Option<&Picture>, queued: Option<&Queued>, stale: bool) -> Timing {
        if stale {
            return Timing::new("Clock stale — timing unavailable".into(), true);
        }
        let tick = self.inspection.tick;
        let mut timing = if let Some(p) = picture
            && let Some(ret) = &p.return_point
        {
            if ret.output_grain.is_none() {
                return Timing::new("Return outside clock range".into(), true);
            }
            let target = match &ret.source {
                Some(source) if self.delay > 0 => format!("DELAYED {}", self.camera(source)),
                Some(source) => format!("FEED {}", self.camera(source)),
                None => "BLACK".into(),
            };
            let rate = p
                .insert
                .as_ref()
                .map_or("Replay", |insert| speed(&insert.speed));
            // The return is the first gap after all contiguous inserts.
            // A booking beyond it belongs to a separate replay.
            let headline = format!(
                "OUT {} → {target}   ·   {rate}",
                seconds(ret.remaining_ticks)
            );
            let mut timing =
                Timing::new(headline, ret.remaining_ticks <= 100 || ret.source.is_none());
            if let Some(q) = queued
                && q.at > tick
                && q.at < ret.at
                && q.finish <= ret.at
            {
                let change = if q.source != p.grain.source || rate != speed(&q.speed) {
                    Some(format!("{} {}", self.camera(&q.source), speed(&q.speed)))
                } else {
                    same_rate_cut(p, q, tick)
                };
                timing.detail = change.map(|what| {
                    (
                        format!(
                            "{what} in {}   ·   {} run",
                            seconds(q.at - tick),
                            seconds(q.finish - q.at)
                        ),
                        MINT,
                    )
                });
            }
            timing.return_picture = ret.source.as_ref().map(|_| self.return_picture(ret));
            timing
        } else if let Some(next) = queued {
            Timing::new(
                format!(
                    "{} {} in {}   ·   {} long",
                    self.camera(&next.source),
                    speed(&next.speed),
                    seconds(next.at.saturating_sub(tick)),
                    seconds(next.finish.saturating_sub(next.at))
                ),
                false,
            )
        } else {
            Timing::new(
                match picture {
                    Some(p) => format!("Feed {}", self.camera(&p.grain.source)),
                    None => "Black".to_owned(),
                },
                false,
            )
        };
        timing.next_picture = queued.map(|q| {
            if let Ok(Some(buffered)) = q.buffered_ticks()
                && buffered > 0
            {
                let total = q.finish - q.at;
                return (
                    format!(
                        "Next {}: {} / {} buffered",
                        self.camera(&q.source),
                        seconds(buffered),
                        seconds(total)
                    ),
                    if buffered == total { MINT } else { MUTED },
                );
            }
            let (state, colour) = match q.first_delivery.as_deref() {
                Some("ready") => ("buffered", MINT),
                Some("recorded") => ("recorded, not buffered", MUTED),
                Some("reading") => ("reading", MUTED),
                Some("failed") => ("delivery failed", AMBER),
                _ => ("unconfirmed", AMBER),
            };
            (
                format!("Next {}: first picture {state}", self.camera(&q.source)),
                colour,
            )
        });
        timing
    }

    pub fn operator(&self, stale: bool, pinned: Option<[u64; 3]>, layout: Layout) -> gpui::Div {
        let i = &self.inspection;
        // One flexible image row between two content-sized rows. A longer
        // schedule on either bus must shrink both pictures equally.
        let mut headers = div().flex().flex_none().gap_3();
        let mut pictures = div().flex().min_h(px(96.)).gap_3();
        let mut schedules = div().flex().flex_none().gap_3();
        let buses = div()
            .id("replay-returns")
            .flex()
            .flex_col()
            .min_h(px(0.))
            .overflow_y_scroll();
        for (index, (title, colour, report, picture, queued)) in [
            (
                "REPLAY PROGRAMME",
                AMBER,
                &self.programme_output,
                &i.programme,
                &self.next_programme,
            ),
            (
                "PREVIEW",
                MINT,
                &self.preview_output,
                &i.preview,
                &self.next_preview,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            if index == 1 && self.inputs[1].is_none() {
                break;
            }
            let mut header = panel(title.into(), colour)
                .min_w(px(0.))
                .pt_2()
                .pb_1()
                .gap_1()
                .rounded_b_none();
            let cell = || div().flex_1().min_w(px(0.)).px_5().bg(rgb(0x1a2532));
            let mut image = cell().flex().flex_col();
            if let Some(report) = report {
                header = header.child(report.publication());
                image = image.child(return_screen(report, layout.replay, stale));
            }
            headers = headers.child(header);
            pictures = pictures.child(image);
            schedules = schedules.child(
                cell()
                    .rounded_b_lg()
                    .pt_1()
                    .pb_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        self.bus_timing(index, picture.as_ref(), queued.as_ref(), stale)
                            .view(false, layout.compact),
                    )
                    .children(report.as_ref().and_then(|r| recent_substitution(r, stale))),
            );
        }
        let buses = buses.child(headers).child(pictures).child(schedules);
        let totals = [
            ("Misses", self.misses),
            ("Capture gaps", self.capture_gaps),
            ("Late outputs", self.late_outputs),
            ("Telemetry drops", self.dropped),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(label, n)| format!("{label} {n}"))
        .collect::<Vec<_>>();
        let mut coverage = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap_x_3()
            .gap_y_1()
            .text_sm();
        if !stale {
            for input in self.inputs.iter().flatten() {
                let n = input.cue_frames();
                coverage = coverage.child(
                    div()
                        .text_color(rgb(if n == 0 { AMBER } else { MINT }))
                        .child(if layout.compact {
                            format!("{}: {} available", self.camera(&input.source), seconds(n))
                        } else {
                            format!(
                                "{}   ·   {} available",
                                self.camera(&input.source),
                                seconds(n)
                            )
                        }),
                );
            }
            if let Some([start, end, until]) = pinned.or(self.latest_mark) {
                let label = if pinned.is_some() { "Pinned" } else { "Latest" };
                coverage = coverage.child(format!(
                    "{label} mark {}   ·   {}   ·   expires in {}",
                    self::pictures(start, end),
                    seconds(end - start),
                    seconds(until - i.tick)
                ));
            }
        }
        div().h_full().flex().flex_col().gap_1().children(self.feed_alert(stale)).child(buses)
            .when(!stale,|row|row.child(coverage))
            .child(div().flex_none().text_sm().text_color(rgb(MUTED)).child(format!("Epoch {}    ·    Tick {}    ·    Sampled server timing    ·    Switcher tally unavailable",i.epoch,i.tick)))
            .when(!totals.is_empty(),|row|row.child(div().flex_none().text_sm().text_color(rgb(MUTED)).child(format!("Session totals   ·   {}   ·   3 Engineering",totals.join("   ·   ")))))
    }
}

fn recent_substitution(report: &crate::output::Report, stale: bool) -> Option<gpui::Div> {
    if stale {
        return None;
    }
    Some(
        div()
            .text_sm()
            .text_color(rgb(AMBER))
            .child(report.recent_substitution()?),
    )
}

fn return_screen(report: &crate::output::Report, height: f32, stale: bool) -> gpui::Div {
    // The schedule can scroll out of sight while the picture remains.
    // Keep the warning attached to the pixels, including on a stall.
    report.screen(height).min_h(px(96.)).relative().when(
        stale && (report.proxy.is_some() || report.still.is_some()),
        |screen| {
            screen.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(gpui::rgba(0x070b1199))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .bg(rgb(AMBER))
                            .text_color(rgb(0x0e151e))
                            .text_sm()
                            .px_2()
                            .py_1()
                            .child("LAST RECEIVED · Not live"),
                    ),
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Snapshot {
        crate::decode(include_bytes!("../monitor-example.json")).unwrap()
    }

    fn two_angles() -> (Snapshot, Picture, Queued) {
        let mut s = example();
        let mut p = s.inspection.preview.take().unwrap();
        p.insert.as_mut().unwrap().speed = "half".into();
        let r = p.return_point.as_mut().unwrap();
        r.at = s.inspection.tick + 200;
        r.remaining_ticks = 200;
        r.output_grain = Some(s.inspection.epoch + r.at);
        r.feed.as_mut().unwrap().source_tick = r.at - s.delay;
        let q = Queued {
            source: s.inputs[1].as_ref().unwrap().source.clone(),
            start: 0,
            end: 50,
            at: r.at - 100,
            finish: r.at,
            speed: "half".into(),
            first_delivery: Some("ready".into()),
            ready_grains: Some(1),
        };
        (s, p, q)
    }

    #[test]
    fn camera_gap_countdown_does_not_claim_a_programme_miss_or_survive_staleness() {
        let mut s = example();
        s.inspection.tick = 2069;
        s.delay = 1500;
        s.inputs[0].as_mut().unwrap().upcoming_gap = Some([609, 612]);
        s.inputs[1].as_mut().unwrap().upcoming_gap = None;
        assert_eq!(
            s.feed_warning(false).unwrap(),
            "A feed gap in 0.80 s · 3 fr"
        );
        assert!(s.feed_warning(true).is_none());
        s.inspection.tick = 2109;
        assert_eq!(s.feed_warning(false).unwrap(), "A feed gap now · 3 fr");
    }

    #[test]
    fn feed_cut_context_follows_the_insert_not_the_original_return_booking() {
        let (mut s, p, q) = two_angles();
        let out = p.return_point.as_ref().unwrap().at;
        s.preview_cut = Some(crate::Route {
            source: q.source,
            at: out,
        });
        let timing = s.bus_timing(1, Some(&p), None, false);
        assert_eq!(
            timing.feed_cut.as_deref(),
            Some("Feed cut to B in 4.00 s · at OUT")
        );
        assert!(s.bus_timing(0, None, None, false).feed_cut.is_none());
        assert!(s.bus_timing(1, Some(&p), None, true).feed_cut.is_none());
        s.preview_cut.as_mut().unwrap().at = out - 50;
        assert_eq!(
            s.bus_timing(1, Some(&p), None, false).feed_cut.as_deref(),
            Some("Feed cut to B in 3.00 s · under insert")
        );
        s.inspection.tick += 100;
        assert_eq!(
            s.bus_timing(1, None, None, false).feed_cut.as_deref(),
            Some("Feed cut to B in 1.00 s")
        );
    }

    #[test]
    fn angle_change_drops_only_the_shot_countdown() {
        let (mut s, mut p, q) = two_angles();
        let first = s.timing(Some(&p), Some(&q), false);
        assert_eq!(first.headline, "OUT 4.00 s → DELAYED B   ·   ½×");
        assert_eq!(first.detail.unwrap().0, "B ½× in 2.00 s   ·   2.00 s run");
        assert!(!first.emphasis);
        assert_eq!(
            first.next_picture,
            Some(("Next B: 0.04 s / 2.00 s buffered".into(), MUTED))
        );

        s.inspection.tick = q.at;
        p.grain.source = q.source;
        p.return_point.as_mut().unwrap().remaining_ticks = 100;
        let second = s.timing(Some(&p), None, false);
        assert_eq!(second.headline, "OUT 2.00 s → DELAYED B   ·   ½×");
        assert!(second.detail.is_none());
        assert!(second.emphasis);
        assert!(second.next_picture.is_none());
        assert_eq!(seconds(53), "1.06 s");
    }

    #[test]
    fn parked_expiry_distinguishes_feed_from_adjacent_insert_and_later_return() {
        let (mut s, p, mut q) = two_angles();
        let at = p.return_point.as_ref().unwrap().at;
        s.preview_cue = Some(
            serde_json::from_value(serde_json::json!({
                "id":1,"source":p.grain.source,"start":2,"end":3,"until":300,
                "at":10,"finish":at,"ready":true
            }))
            .unwrap(),
        );
        let feed = s.bus_timing(1, Some(&p), None, false);
        assert_eq!(feed.next_picture.unwrap().0, "Expiry → delayed B");
        assert_eq!(feed.return_picture.unwrap().0, "Return: awaiting capture");
        q.at = at;
        q.finish = at + 100;
        let mut p = p;
        p.return_point.as_mut().unwrap().at = q.finish;
        let adjacent = s.bus_timing(1, Some(&p), Some(&q), false);
        assert_eq!(adjacent.next_picture.unwrap().0, "Expiry → B ½× insert");
        assert!(adjacent.return_picture.is_none());
        let stale = s.bus_timing(1, Some(&p), Some(&q), true);
        assert!(stale.next_picture.is_none() && stale.return_picture.is_none());
        let unknown = s.bus_timing(1, Some(&p), None, false);
        assert!(unknown.next_picture.is_none() && unknown.return_picture.is_none());
    }

    #[test]
    fn standby_separates_source_duration_from_hold_and_booked_roll() {
        let (mut s, mut p, mut q) = two_angles();
        s.preview_cue=Some(serde_json::from_value(serde_json::json!({
            "id":1,"source":q.source,"start":2,"end":102,"until":2000,"at":108,"finish":930,"ready":true
        })).unwrap());
        s.inspection.tick = 104;
        assert_eq!(
            s.bus_timing(1, None, None, false).headline,
            "Cue B in 0.08 s · 16.44 s hold"
        );
        s.inspection.tick = 110;
        assert!(
            s.bus_timing(1, None, None, false)
                .headline
                .contains("Awaiting publication")
        );
        s.preview_output = Some(
            serde_json::from_value(serde_json::json!({
                "latest":{"tick":109,"kind":"present","camera":1,"source":2,"late":false},
                "misses":0,"consecutive_misses":0,"late":0
            }))
            .unwrap(),
        );
        let standby = s.bus_timing(1, None, None, false);
        assert_eq!(standby.headline, "Parked B · 16.40 s hold left");
        assert_eq!(
            standby.detail.unwrap().0,
            "2–101 · 2.00 s source   ·   Roll not booked"
        );
        assert!(s.bus_timing(1, None, None, true).detail.is_none());
        assert!(s.bus_timing(0, None, None, false).detail.is_none());
        q.at = 930;
        q.finish = 1030;
        s.next_preview = Some(q);
        s.inspection.tick = 728;
        assert_eq!(
            s.bus_timing(1, None, s.next_preview.as_ref(), false)
                .detail
                .unwrap(),
            (
                "2–101 · 2.00 s source   ·   Next shot blocks Roll".into(),
                AMBER
            )
        );
        s.inspection.tick = 727;
        assert_eq!(
            s.bus_timing(1, None, s.next_preview.as_ref(), false)
                .detail
                .unwrap(),
            (
                "2–101 · 2.00 s source   ·   Only ½× · window 0.02 s".into(),
                AMBER
            )
        );
        q = s.next_preview.take().unwrap();
        s.inspection.tick = 110;
        s.preview_cue = None;
        p.insert.as_mut().unwrap().speed = "freeze".into();
        p.grain.source = q.source.clone();
        q.at = 113;
        q.finish = 313;
        q.start = 2;
        q.end = 102;
        let point = p.return_point.as_mut().unwrap();
        point.at = q.finish;
        point.remaining_ticks = q.finish - s.inspection.tick;
        let roll = s.bus_timing(1, Some(&p), Some(&q), false);
        assert_eq!(roll.detail.unwrap().0, "B ½× in 0.06 s   ·   4.00 s run");
    }

    #[test]
    fn only_full_buffer_coverage_is_shown_as_complete() {
        let (s, p, mut q) = two_angles();
        let next = |shot: &Queued| s.timing(Some(&p), Some(shot), false).next_picture.unwrap();
        q.ready_grains = Some(50);
        assert_eq!(next(&q), ("Next B: 2.00 s / 2.00 s buffered".into(), MINT));
        q.ready_grains = None;
        assert_eq!(next(&q).0, "Next B: first picture buffered");
        q.first_delivery = Some("recorded".into());
        q.ready_grains = Some(0);
        assert_eq!(next(&q).0, "Next B: first picture recorded, not buffered");
    }

    #[test]
    fn later_booking_and_same_camera_are_not_angle_changes() {
        let (s, p, mut q) = two_angles();
        let single = s.timing(Some(&p), None, false).headline;
        q.at += 101;
        q.finish += 101;
        let separate = s.timing(Some(&p), Some(&q), false);
        assert_eq!(separate.headline, single);
        assert!(separate.detail.is_none());
        assert!(separate.next_picture.is_some());
        q.at -= 101;
        q.finish -= 101;
        q.source = p.grain.source.clone();
        assert_eq!(s.timing(Some(&p), Some(&q), false).headline, single);
    }

    #[test]
    fn adjacent_same_camera_jump_uses_source_time_not_slow_motion_duration() {
        let (s, mut p, mut q) = two_angles();
        q.source = p.grain.source.clone();
        let active = p.insert.as_mut().unwrap();
        active.start = Some(2);
        active.end = Some(52);
        active.at = Some(s.inspection.tick);
        active.finish = Some(q.at);
        p.grain.source_tick = 2;
        let call = |p: &Picture, q: &Queued| s.timing(Some(p), Some(q), false).detail.map(|d| d.0);
        assert_eq!(
            call(&p, &q).unwrap(),
            "Jump back 52 fr in 2.00 s   ·   2.00 s run"
        );
        q.start = 52;
        q.end = 102;
        assert_eq!(call(&p, &q), None);
        q.start += 1;
        q.end += 1;
        assert_eq!(
            call(&p, &q).unwrap(),
            "Jump forward 1 fr in 2.00 s   ·   2.00 s run"
        );
        p.insert.as_mut().unwrap().finish = None;
        assert_eq!(call(&p, &q), None);
    }

    #[test]
    fn extending_a_freeze_does_not_call_a_still_change() {
        let (s, mut p, mut q) = two_angles();
        q.source = p.grain.source.clone();
        q.speed = "freeze".into();
        q.start = p.grain.source_tick;
        q.end = q.start + 1;
        let active = p.insert.as_mut().unwrap();
        active.speed = "freeze".into();
        active.finish = Some(q.at);
        assert!(s.timing(Some(&p), Some(&q), false).detail.is_none());
        q.start += 1;
        q.end += 1;
        assert_eq!(
            s.timing(Some(&p), Some(&q), false).detail.unwrap().0,
            "Still change in 2.00 s   ·   2.00 s run"
        );
        assert!(s.timing(Some(&p), Some(&q), true).detail.is_none());
    }

    #[test]
    fn stale_clock_hides_both_countdowns_and_picture_evidence() {
        let (s, p, q) = two_angles();
        let stale = s.timing(Some(&p), Some(&q), true);
        assert_eq!(stale.headline, "Clock stale — timing unavailable");
        assert!(stale.return_picture.is_none() && stale.next_picture.is_none());
    }

    #[test]
    fn pending_capture_is_not_a_fault_and_recording_is_not_buffering() {
        let mut s = example();
        let mut r = s.inspection.preview.take().unwrap().return_point.unwrap();
        assert_eq!(s.return_picture(&r), ("Return: awaiting capture", MUTED));
        r.feed.as_mut().unwrap().capture_pending = Some(false);
        assert_eq!(s.return_picture(&r), ("Return picture missing", AMBER));
        r.feed.as_mut().unwrap().capture_gap = Some("disk".into());
        assert_eq!(s.return_picture(&r), ("Return: capture gap", AMBER));
        r.feed.as_mut().unwrap().capture_gap = None;
        r.feed.as_mut().unwrap().capture_pending = None;
        for (state, label, colour) in [
            ("recorded", "Return: recorded, not buffered", MUTED),
            ("reading", "Return: reading", MUTED),
            ("failed", "Return: delivery failed", AMBER),
            ("ready", "Return picture buffered", MINT),
        ] {
            r.feed.as_mut().unwrap().delivery = state.into();
            assert_eq!(s.return_picture(&r), (label, colour));
        }
        r.feed.as_mut().unwrap().source_tick += 1;
        assert_eq!(s.return_picture(&r), ("Return picture unconfirmed", AMBER));
        r.feed = None;
        assert_eq!(s.return_picture(&r), ("Return picture unconfirmed", AMBER));
    }

    #[test]
    fn black_and_unrepresentable_returns_do_not_claim_feed_readiness() {
        let (s, mut p, _) = two_angles();
        p.return_point.as_mut().unwrap().source = None;
        let black = s.timing(Some(&p), None, false);
        assert!(black.headline.contains("→ BLACK"));
        assert!(black.return_picture.is_none());
        p.return_point.as_mut().unwrap().output_grain = None;
        let outside = s.timing(Some(&p), None, false);
        assert_eq!(outside.headline, "Return outside clock range");
        assert!(outside.return_picture.is_none());
    }
}
