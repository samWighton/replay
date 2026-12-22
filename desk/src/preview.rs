//! Preview-only controls. Each action is bound to the displayed session
//! and has an exclusive expiry on the server's 50 Hz timeline.
use super::{Desk, Endpoint, MINT, MUTED, Snapshot};
use gpui::{Context, div, prelude::*, rgb};
use serde::Deserialize;

const VALID_TICKS: u64 = 25;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Playback {
    Half,
    Quarter,
    Freeze(u64),
}

impl Playback {
    fn ticks(self, range: Range) -> Option<u64> {
        match self {
            Self::Half => range.frames()?.checked_mul(2),
            Self::Quarter => range.frames()?.checked_mul(4),
            Self::Freeze(n) if range == Range::Feed(1) && (1..=65535).contains(&n) => Some(n),
            Self::Freeze(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Range {
    Feed(u64),
    Mark([u64; 3]),
}

impl Range {
    fn frames(self) -> Option<u64> {
        match self {
            Self::Feed(n) => Some(n),
            Self::Mark([start, end, ..]) => end.checked_sub(start),
        }
        .filter(|&n| n > 0)
    }
}
const LENGTHS: [(u64, &str); 4] = [(10, "0.2 s"), (25, "0.5 s"), (50, "1 s"), (100, "2 s")];

#[derive(Clone, Copy)]
struct Guard {
    tick: u64,
    expiry: u64,
    lead: u64,
    delay: u64,
}

impl Guard {
    fn for_action(s: &Snapshot, action: &Action) -> Option<Self> {
        let tick = s.inspection.tick;
        let mut expiry = tick.checked_add(VALID_TICKS)?;
        let lead = s.instant_lead?;
        let duration = match action {
            Action::Cue {
                playback, range, ..
            } => {
                if let Range::Mark([_, _, until]) = range {
                    expiry = expiry.min(*until);
                }
                Some(playback.ticks(*range)?)
            }
            Action::Double {
                frames, quarter, ..
            } => Some(frames.checked_mul(if *quarter { 8 } else { 4 })?),
            Action::Clear { end } | Action::ReturnCut { end, .. } => {
                expiry = expiry.min(*end);
                None
            }
        };
        if let Some(length) = duration {
            let span = lead.checked_add(length)?;
            tick.checked_add(span)?;
            if let Some(next) = &s.next_preview {
                // Finishing exactly on the next shot's start is legal.
                expiry = expiry.min(next.at.checked_sub(span)?.checked_add(1)?);
            }
        }
        (tick < expiry).then_some(Self {
            tick,
            expiry,
            lead,
            delay: s.delay,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Double {
        sources: [String; 2],
        frames: u64,
        quarter: bool,
    },
    Cue {
        source: String,
        playback: Playback,
        range: Range,
    },
    Clear {
        end: u64,
    },
    ReturnCut {
        end: u64,
        source: String,
    },
}

impl Action {
    fn selected_length(&self) -> Option<u64> {
        match self {
            Self::Double { frames, .. } => Some(*frames),
            Self::Cue {
                playback: Playback::Freeze(n),
                ..
            } => Some(*n),
            Self::Cue {
                range: Range::Feed(n),
                ..
            } => Some(*n),
            _ => None,
        }
    }

    fn alternate(s: &Snapshot) -> Option<Self> {
        let point = s.inspection.preview.as_ref()?.return_point.as_ref()?;
        let alt = point.alternate.as_ref()?;
        let feed = point.feed.as_ref()?;
        if point.cut_blocked_by.is_some()
            || point.output_grain.is_none()
            || point.source.as_deref() != Some(&feed.source)
            || feed.source == alt.source
            || s.camera(&alt.source) == "?"
            || s.camera(&feed.source) == "?"
            || feed.source_tick != alt.source_tick
            || point.at.checked_sub(s.delay) != Some(alt.source_tick)
            || !matches!(alt.delivery.as_str(), "recorded" | "reading" | "ready")
        {
            return None;
        }
        Some(Self::ReturnCut {
            end: point.at,
            source: alt.source.clone(),
        })
    }

    fn available(&self, snapshot: &Snapshot) -> bool {
        let returning = snapshot
            .inspection
            .preview
            .as_ref()
            .and_then(|p| p.return_point.as_ref())
            .map(|r| r.at);
        match self {
            Self::Double {
                sources, frames, ..
            } => {
                returning.is_none()
                    && sources[0] != sources[1]
                    && sources.iter().all(|source| {
                        snapshot
                            .inputs
                            .iter()
                            .flatten()
                            .any(|input| input.source == *source && input.cue_frames() >= *frames)
                    })
            }
            Self::Cue { source, range, .. } => {
                returning.is_none()
                    && snapshot.inputs.iter().flatten().any(|input| {
                        input.source == *source
                            && match range {
                                Range::Feed(frames) => input.cue_frames() >= *frames,
                                Range::Mark(mark) => {
                                    snapshot.latest_mark == Some(*mark)
                                        && snapshot.inspection.tick < mark[2]
                                }
                            }
                    })
            }
            Self::Clear { end } => returning == Some(*end),
            Self::ReturnCut { .. } => Self::alternate(snapshot).as_ref() == Some(self),
        }
    }

    fn command(&self, epoch: u64, guard: Guard) -> Option<String> {
        let Guard { tick, expiry, .. } = guard;
        let sources: &[String] = match self {
            Self::Double { sources, .. } => sources,
            Self::Cue { source, .. } | Self::ReturnCut { source, .. } => {
                std::slice::from_ref(source)
            }
            Self::Clear { .. } => &[],
        };
        if sources.iter().any(|source| {
            source.len() != 36 || !source.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        }) {
            return None;
        }
        let body = match self {
            Self::Double {
                sources: [a, b],
                frames,
                quarter,
            } => {
                let speed = if *quarter { "--quarter" } else { "--half" };
                format!("double-feed preview {a} {b} {frames} {speed}")
            }
            Self::Cue {
                source,
                playback: Playback::Freeze(n),
                range: Range::Feed(1),
            } => format!("freeze-feed preview {source} {n}"),
            Self::Cue {
                source,
                playback,
                range,
            } => {
                let speed = match playback {
                    Playback::Half => "--half",
                    Playback::Quarter => "--quarter",
                    Playback::Freeze(_) => return None,
                };
                match range {
                    Range::Feed(frames) => {
                        format!("instant-feed preview {source} {frames} {speed}")
                    }
                    Range::Mark([start, end, until]) => {
                        format!("recall preview {source} {start} {end} {until} {speed}")
                    }
                }
            }
            Self::Clear { end } if *end > tick => format!("clear-current preview {end}"),
            Self::ReturnCut { end, source } if *end > tick => {
                format!("return-cut preview {source} {end}")
            }
            _ => return None,
        };
        Some(format!("@{epoch} before {expiry} {body}"))
    }

    fn receipt(&self, reply: &[u8], guard: Guard) -> Option<String> {
        #[derive(Deserialize)]
        struct Booking {
            source: String,
            start: u64,
            end: u64,
            at: u64,
            finish: u64,
            speed: String,
            duration: Option<u64>,
        }
        #[derive(Deserialize)]
        struct Removal {
            at: u64,
            removed: usize,
        }
        let valid = guard.tick..guard.expiry;
        match self {
            Self::Double {
                sources,
                frames,
                quarter,
            } => {
                let [a, b]: [Booking; 2] = serde_json::from_slice(reply).ok()?;
                let accepted = a.at.checked_sub(guard.lead)?;
                let (name, scale) = if *quarter {
                    ("quarter", 4)
                } else {
                    ("half", 2)
                };
                let duration = frames.checked_mul(scale)?;
                (valid.contains(&accepted)
                    && accepted.checked_sub(guard.delay) == Some(a.end)
                    && a.end.checked_sub(a.start) == Some(*frames)
                    && a.finish == b.at
                    && [&a, &b].into_iter().zip(sources).all(|(shot, source)| {
                        shot.source == *source
                            && shot.start == a.start
                            && shot.end == a.end
                            && shot.speed == name
                            && shot.duration.is_none()
                            && shot.finish.checked_sub(shot.at) == Some(duration)
                    }))
                .then(|| {
                    format!(
                        "Both angles [{}, {}) at {} → {} → {}",
                        a.start, a.end, a.at, b.at, b.finish
                    )
                })
            }
            Self::ReturnCut { end, .. } => {
                (reply == b"accepted").then(|| format!("Preview feed cut booked at {end}"))
            }
            Self::Cue {
                source,
                playback,
                range,
            } => {
                let frames = range.frames()?;
                let b: Booking = serde_json::from_slice(reply).ok()?;
                let (speed, duration) = match playback {
                    Playback::Half => ("half", None),
                    Playback::Quarter => ("quarter", None),
                    Playback::Freeze(n) => ("freeze", Some(*n)),
                };
                let accepted = b.at.checked_sub(guard.lead)?;
                (b.source == *source
                    && valid.contains(&accepted)
                    && match range {
                        Range::Feed(_) => accepted.checked_sub(guard.delay) == Some(b.end),
                        Range::Mark([start, end, until]) => {
                            accepted < *until && b.start == *start && b.end == *end
                        }
                    }
                    && b.speed == speed
                    && b.duration == duration
                    && b.end.checked_sub(b.start) == Some(frames)
                    && b.finish.checked_sub(b.at) == Some(playback.ticks(*range)?))
                .then(|| format!("Booked [{}, {}) at {} → {}", b.start, b.end, b.at, b.finish))
            }
            Self::Clear { end } => {
                let r: Removal = serde_json::from_slice(reply).ok()?;
                (valid.contains(&r.at) && r.at < *end && r.removed > 0)
                    .then(|| format!("Cleared {} preview shots at {}", r.removed, r.at))
            }
        }
    }
}

pub struct Controls {
    path: Endpoint,
    pub generation: u64,
    pub pending: bool,
    message: String,
    epoch: Option<u64>,
    frames: u64,
}

impl Controls {
    pub fn new(path: Endpoint) -> Self {
        Self {
            path,
            generation: 0,
            pending: false,
            message: String::new(),
            epoch: None,
            frames: LENGTHS[0].0,
        }
    }

    pub fn observe(&mut self, snapshot: Option<&Snapshot>) {
        if let Some(s) = snapshot {
            if self.epoch.is_some_and(|epoch| epoch != s.inspection.epoch) {
                self.message = "Session changed".into();
                self.frames = LENGTHS[0].0;
            }
            self.epoch = Some(s.inspection.epoch);
        }
    }

    pub fn view(&self, snapshot: Option<&Snapshot>, cx: &mut Context<Desk>) -> gpui::Div {
        let mut row = div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().text_color(rgb(MINT)).child("PREVIEW"));
        if let Some(s) = snapshot.filter(|_| !self.pending) {
            if s.inputs[1].is_none() || s.delay == 0 {
                return row.child("Cue controls require a delayed two-camera session");
            }
            let epoch = s.inspection.epoch;
            if s.instant_lead.is_none() {
                return row.child("Session does not advertise cue timing");
            }
            let button = |label: &'static str, action: Action, guard: Guard| {
                div()
                    .id(label)
                    .rounded_md()
                    .bg(rgb(0x26444b))
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x34606a)))
                    .child(label)
                    .on_click(cx.listener(move |desk, _, _, cx| {
                        desk.preview(action.clone(), epoch, guard, cx)
                    }))
            };
            if let Some(r) = s
                .inspection
                .preview
                .as_ref()
                .and_then(|p| p.return_point.as_ref())
            {
                let action = Action::Clear { end: r.at };
                if let Some(guard) = Guard::for_action(s, &action) {
                    row = row.child(button("End current replay", action, guard));
                }
                if let Some(action) = Action::alternate(s)
                    && let Action::ReturnCut { source, .. } = &action
                    && let Some(guard) = Guard::for_action(s, &action)
                {
                    let label = match s.camera(source) {
                        "A" => "Return to A",
                        _ => "Return to B",
                    };
                    row = row.child(button(label, action, guard));
                }
            } else {
                let frames = self.frames;
                row = row.child("Last");
                for (length, label) in LENGTHS {
                    row = row.child(
                        div()
                            .id(label)
                            .rounded_md()
                            .px_2()
                            .py_2()
                            .bg(rgb(if frames == length { 0x34606a } else { 0x1b2937 }))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x26444b)))
                            .child(label)
                            .on_click(cx.listener(move |desk, _, _, cx| {
                                if let Some(controls) = &mut desk.controls
                                    && !controls.pending
                                    && controls.epoch == Some(epoch)
                                {
                                    controls.frames = length;
                                    cx.notify();
                                }
                            })),
                    );
                }
                let cue_buttons =
                    |mut line: gpui::Div, source: &str, labels: [&'static str; 2], range: Range| {
                        for (label, playback) in
                            labels.into_iter().zip([Playback::Half, Playback::Quarter])
                        {
                            let action = Action::Cue {
                                source: source.to_owned(),
                                playback,
                                range,
                            };
                            line = if let Some(guard) = Guard::for_action(s, &action) {
                                line.child(button(label, action, guard))
                            } else {
                                line.child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(MUTED))
                                        .child(format!("{label} busy")),
                                )
                            };
                        }
                        line
                    };
                for (input, labels) in s
                    .inputs
                    .iter()
                    .flatten()
                    .zip([["A ½×", "A ¼×"], ["B ½×", "B ¼×"]])
                {
                    if input.feed_frames() < frames {
                        row = row.child(format!(
                            "{}: {}/{frames} recorded",
                            s.camera(&input.source),
                            input.feed_frames()
                        ));
                        continue;
                    }
                    if input.cue_frames() < frames {
                        row = row.child(format!(
                            "{}: {}/{frames} fit disk budget",
                            s.camera(&input.source),
                            input.cue_frames()
                        ));
                        continue;
                    }
                    row = cue_buttons(row, &input.source, labels, Range::Feed(frames));
                }
                let mut freezes = div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(format!("Last feed picture   ·   hold {frames} ticks"));
                for (input, label) in s.inputs.iter().flatten().zip(["Freeze A", "Freeze B"]) {
                    let action = Action::Cue {
                        source: input.source.clone(),
                        range: Range::Feed(1),
                        playback: Playback::Freeze(frames),
                    };
                    freezes = if input.cue_frames() == 0 {
                        freezes.child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(format!("{label} unavailable")),
                        )
                    } else if let Some(guard) = Guard::for_action(s, &action) {
                        freezes.child(button(label, action, guard))
                    } else {
                        freezes.child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child(format!("{label} busy")),
                        )
                    };
                }
                row = div().flex().flex_col().gap_1().child(row).child(freezes);
                if let [Some(a), Some(b)] = &s.inputs {
                    let mut angles = div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child("Same interval twice");
                    let common = a.cue_frames().min(b.cue_frames());
                    if common < frames {
                        angles =
                            angles.child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                                "{common}/{frames} frames available on both angles"
                            )));
                    } else {
                        for (first, second, labels) in [
                            (a, b, ["A → B ½×", "A → B ¼×"]),
                            (b, a, ["B → A ½×", "B → A ¼×"]),
                        ] {
                            for (label, quarter) in labels.into_iter().zip([false, true]) {
                                let action = Action::Double {
                                    sources: [first.source.clone(), second.source.clone()],
                                    frames,
                                    quarter,
                                };
                                angles = if let Some(guard) = Guard::for_action(s, &action) {
                                    angles.child(button(label, action, guard))
                                } else {
                                    angles.child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(MUTED))
                                            .child(format!("{label} busy")),
                                    )
                                };
                            }
                        }
                    }
                    row = row.child(angles);
                }
                if let Some(mark @ [start, end, until]) = s.latest_mark {
                    let mut recall = div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(format!("Recall [{start}, {end})   ·   expires {until}"));
                    for (input, labels) in s
                        .inputs
                        .iter()
                        .flatten()
                        .zip([["Mark A ½×", "Mark A ¼×"], ["Mark B ½×", "Mark B ¼×"]])
                    {
                        recall = cue_buttons(recall, &input.source, labels, Range::Mark(mark));
                    }
                    row = div().flex().flex_col().gap_1().child(row).child(recall);
                }
            }
        }
        if self.message.is_empty() {
            return row;
        }
        div().flex().flex_col().gap_1().child(row).child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(self.message.clone()),
        )
    }
}

impl Desk {
    fn preview(&mut self, action: Action, epoch: u64, mut guard: Guard, cx: &mut Context<Self>) {
        if self
            .remote
            .as_ref()
            .is_some_and(super::remote::Progress::stale)
        {
            return;
        }
        let (Some(c), Ok(snapshot)) = (&mut self.controls, &self.state) else {
            return;
        };
        if c.pending
            || action.selected_length().is_some_and(|n| n != c.frames)
            || snapshot.inspection.epoch != epoch
            || snapshot.inputs[1].is_none()
            || snapshot.delay == 0
            || !action.available(snapshot)
        {
            return;
        }
        let Some(latest) = Guard::for_action(snapshot, &action) else {
            return;
        };
        guard.expiry = guard.expiry.min(latest.expiry);
        if latest.tick >= guard.expiry || guard.lead != latest.lead || guard.delay != latest.delay {
            return;
        }
        let Some(command) = action.command(epoch, guard) else {
            return;
        };
        let path = c.path.clone();
        c.pending = true;
        c.generation += 1;
        c.message = "Waiting for reply…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (result, state) = cx
                .background_executor()
                .spawn(async move {
                    let result = path.command(command.as_bytes());
                    let state = path.monitor().map_err(|e| {
                        format!("Disconnected   /   {}   /   {e}", path.path.display())
                    });
                    (result, state)
                })
                .await;
            let message = match result {
                Ok(reply) => action.receipt(&reply, guard).unwrap_or_else(|| {
                    if !reply.is_empty()
                        && reply.len() <= 128
                        && reply.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
                        && !reply.starts_with(b"{")
                        && !reply.starts_with(b"[")
                    {
                        format!("Server: {}", String::from_utf8_lossy(&reply))
                    } else {
                        "Unrecognised reply; outcome unknown".into()
                    }
                }),
                Err(e) => format!("Outcome unknown; check timeline ({e})"),
            };
            let _ = this.update(cx, |desk, cx| {
                if let Some(c) = &mut desk.controls {
                    c.pending = false;
                    c.generation += 1;
                    c.message = message;
                    c.observe(state.as_ref().ok());
                    desk.replace(state, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[ignore = "requires the isolated Linux remote_fixture session"]
    fn remote_preview_cue() -> anyhow::Result<()> {
        let host = std::env::var("REPLAY_TEST_HOST")?;
        let path = std::env::var("REPLAY_TEST_SESSION")?;
        anyhow::ensure!(
            path.starts_with("/dev/shm/replay-bridge-test-") && !path[9..].contains('/'),
            "test session only"
        );
        let remote = crate::remote::Remote::new(&host, &path)?;
        let before = remote.sample()?;
        assert_eq!(
            (
                before.inspection.epoch,
                before.inspection.tick,
                before.delay
            ),
            (100, 30, 10)
        );
        assert!(before.programme_output.as_ref().unwrap().proxy.is_some());
        assert!(before.preview_output.as_ref().unwrap().proxy.is_some());
        assert!(before.next_preview.is_none());
        let cue = Action::Cue {
            source: before.inputs[0].as_ref().unwrap().source.clone(),
            range: Range::Feed(10),
            playback: Playback::Half,
        };
        assert!(cue.available(&before));
        let guard = Guard::for_action(&before, &cue).unwrap();
        let cmd = cue.command(before.inspection.epoch, guard).unwrap();
        let _ = crate::decode(&remote.control(b"monitor")?)?;
        let receipt = remote.control(cmd.as_bytes())?;
        assert!(cue.receipt(&receipt, guard).is_some());
        let after = crate::decode(&remote.control(b"monitor")?)?;
        assert_eq!(after.next_preview.unwrap().at, 33);
        let refreshed = remote.sample()?;
        assert_eq!(refreshed.next_preview.unwrap().finish, 53);
        assert!(refreshed.next_programme.is_none());
        assert_eq!(
            remote.control(b"@100 before 30 clear-current preview 53")?,
            b"command expired"
        );
        assert_eq!(
            remote.control(b"@100 before 55 clear-current programme 53")?,
            b"preview edits only"
        );
        Ok(())
    }

    #[test]
    fn both_angles_need_coverage_and_a_contiguous_matching_receipt() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        s.inspection.tick = 30;
        let [a, b] = s
            .inputs
            .each_ref()
            .map(|i| i.as_ref().unwrap().source.clone());
        let cue = Action::Double {
            sources: [b.clone(), a.clone()],
            frames: 10,
            quarter: false,
        };
        for input in s.inputs.iter_mut().flatten() {
            input.feed_range = Some([14, 24]);
            input.protectable_feed_frames = Some(10);
        }
        assert!(cue.available(&s));
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: a.clone(),
            at: 73,
            finish: 74,
            speed: "normal".into(),
        });
        let guard = Guard::for_action(&s, &cue).unwrap();
        assert_eq!(
            cue.command(100, guard).unwrap(),
            format!("@100 before 31 double-feed preview {b} {a} 10 --half")
        );
        let reply = json!([
            {"source":b,"start":14,"end":24,"at":33,"finish":53,"speed":"half"},
            {"source":a,"start":14,"end":24,"at":53,"finish":73,"speed":"half"}
        ]);
        assert!(cue.receipt(reply.to_string().as_bytes(), guard).is_some());
        for (field, value) in [
            ("start", json!(15)),
            ("at", json!(54)),
            ("source", json!(b)),
            ("speed", json!("quarter")),
        ] {
            let mut bad = reply.clone();
            bad[1][field] = value;
            assert!(cue.receipt(bad.to_string().as_bytes(), guard).is_none());
        }
        s.next_preview.as_mut().unwrap().at = 72;
        assert!(Guard::for_action(&s, &cue).is_none());
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(9);
        assert!(!cue.available(&s));
    }

    #[test]
    fn recall_uses_exact_mark_even_when_feed_history_is_short() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        s.inspection.tick = 30;
        let mark = [2, 12, 34];
        s.latest_mark = Some(mark);
        let source = s.inputs[1].as_ref().unwrap().source.clone();
        let action = Action::Cue {
            source: source.clone(),
            playback: Playback::Half,
            range: Range::Mark(mark),
        };
        assert!(action.available(&s));
        let guard = Guard::for_action(&s, &action).unwrap();
        assert_eq!(
            action.command(100, guard).unwrap(),
            format!("@100 before 34 recall preview {source} 2 12 34 --half")
        );
        let mut reply =
            json!({"source":source,"start":2,"end":12,"at":33,"finish":53,"speed":"half"});
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_some()
        );
        reply["start"] = 14.into();
        reply["end"] = 24.into();
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_none()
        );
        s.latest_mark = Some([2, 12, 35]);
        assert!(!action.available(&s));
        s.inspection.tick = 34;
        assert!(Guard::for_action(&s, &action).is_none());
    }

    #[test]
    fn a_gap_disables_only_the_affected_angle_and_a_new_insert_blocks_stale_cues() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let [a, b] = s.inputs.each_ref().map(|i| Action::Cue {
            source: i.as_ref().unwrap().source.clone(),
            playback: Playback::Half,
            range: Range::Feed(10),
        });
        assert!(Action::Clear { end: 14 }.available(&s));
        assert!(!Action::Clear { end: 15 }.available(&s));
        s.inspection.tick = 20;
        s.inputs[0].as_mut().unwrap().feed_range = Some([4, 14]);
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(10);
        s.inputs[1].as_mut().unwrap().feed_range = Some([5, 14]);
        assert!(!a.available(&s));
        s.inspection.preview = None;
        assert!(a.available(&s));
        assert!(!b.available(&s));
    }

    #[test]
    fn return_cut_tracks_the_admitted_alternate_and_expires_on_return() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        assert!(Action::alternate(&s).is_none());
        fn point(s: &mut Snapshot) -> &mut crate::Return {
            s.inspection
                .preview
                .as_mut()
                .unwrap()
                .return_point
                .as_mut()
                .unwrap()
        }
        point(&mut s).cut_blocked_by = None;
        assert!(Action::alternate(&s).is_none());
        let alt = point(&mut s).alternate.as_mut().unwrap();
        alt.delivery = "recorded".into();
        alt.capture_pending = None;
        let source = alt.source.clone();
        let action = Action::alternate(&s).unwrap();
        let guard = Guard::for_action(&s, &action).unwrap();
        assert_eq!(
            action.command(100, guard).unwrap(),
            format!("@100 before 14 return-cut preview {source} 14")
        );
        assert!(action.receipt(b"accepted", guard).is_some());
        point(&mut s).cut_blocked_by = Some("cut queue full".into());
        assert!(!action.available(&s));
        point(&mut s).cut_blocked_by = None;
        point(&mut s).alternate.as_mut().unwrap().source_tick += 1;
        assert!(!action.available(&s));
    }

    #[test]
    fn long_cue_needs_continuous_history_and_space_for_the_whole_slow_replay() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        s.inspection.tick = 106;
        let source = s.inputs[0].as_ref().unwrap().source.clone();
        let action = Action::Cue {
            source: source.clone(),
            playback: Playback::Quarter,
            range: Range::Feed(100),
        };
        s.inputs[0].as_mut().unwrap().feed_range = Some([1, 100]);
        assert!(!action.available(&s));
        s.inputs[0].as_mut().unwrap().feed_range = Some([0, 100]);
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(99);
        assert!(!action.available(&s));
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(100);
        assert!(action.available(&s));
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: source.clone(),
            at: 508,
            finish: 550,
            speed: "normal".into(),
        });
        assert!(Guard::for_action(&s, &action).is_none());
        s.next_preview.as_mut().unwrap().at = 509;
        let guard = Guard::for_action(&s, &action).unwrap();
        assert_eq!(guard.expiry, 107);
        assert_eq!(
            action.command(42, guard).unwrap(),
            format!("@42 before 107 instant-feed preview {source} 100 --quarter")
        );
        let mut reply =
            json!({"source":source,"start":0,"end":100,"at":109,"finish":509,"speed":"quarter"});
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_some()
        );
        reply["start"] = 90.into();
        reply["finish"] = 149.into();
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_none()
        );
    }

    #[test]
    fn freeze_requires_one_grain_and_reserves_the_whole_selected_output_duration() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        let input = s.inputs[0].as_mut().unwrap();
        input.protectable_feed_frames = Some(1);
        let source = input.source.clone();
        let cue = Action::Cue {
            source: source.clone(),
            range: Range::Feed(1),
            playback: Playback::Freeze(50),
        };
        assert!(cue.available(&s));
        assert_eq!(cue.selected_length(), Some(50));
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: source.clone(),
            at: 63,
            finish: 70,
            speed: "normal".into(),
        });
        let guard = Guard::for_action(&s, &cue).unwrap();
        assert_eq!(
            cue.command(100, guard).unwrap(),
            format!("@100 before 11 freeze-feed preview {source} 50")
        );
        let reply = json!({"source":source,"start":3,"end":4,"at":13,"finish":63,"speed":"freeze","duration":50});
        assert!(cue.receipt(reply.to_string().as_bytes(), guard).is_some());
        for (field, value) in [("duration", 49), ("start", 2), ("finish", 62)] {
            let mut bad = reply.clone();
            bad[field] = value.into();
            assert!(cue.receipt(bad.to_string().as_bytes(), guard).is_none());
        }
        s.next_preview.as_mut().unwrap().at = 62;
        assert!(Guard::for_action(&s, &cue).is_none());
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(0);
        assert!(!cue.available(&s));
    }

    #[test]
    fn adjacent_shots_shorten_the_command_window_per_speed() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        let source = s.inputs[0].as_ref().unwrap().source.clone();
        let cue = |quarter| Action::Cue {
            source: source.clone(),
            playback: if quarter {
                Playback::Quarter
            } else {
                Playback::Half
            },
            range: Range::Feed(10),
        };
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: source.clone(),
            at: 33,
            finish: 60,
            speed: "normal".into(),
        });
        assert_eq!(Guard::for_action(&s, &cue(false)).unwrap().expiry, 11);
        assert!(Guard::for_action(&s, &cue(true)).is_none());
        s.inspection.tick += 1;
        assert!(Guard::for_action(&s, &cue(false)).is_none());
        s.next_preview.as_mut().unwrap().at = 54;
        assert_eq!(Guard::for_action(&s, &cue(true)).unwrap().expiry, 12);
        assert_eq!(Guard::for_action(&s, &cue(false)).unwrap().expiry, 32);
    }

    #[test]
    fn only_accept_a_matching_preview_booking_from_the_guarded_window() {
        let source = "ed180445-195c-4205-a442-f69c93ab277e";
        let cue = Action::Cue {
            source: source.into(),
            playback: Playback::Quarter,
            range: Range::Feed(10),
        };
        let guard = Guard {
            tick: 100,
            expiry: 125,
            lead: 3,
            delay: 25,
        };
        assert_eq!(
            cue.command(42, guard).unwrap(),
            format!("@42 before 125 instant-feed preview {source} 10 --quarter")
        );
        let mut booking =
            json!({"source":source,"speed":"quarter","start":65,"end":75,"at":103,"finish":143});
        assert!(cue.receipt(booking.to_string().as_bytes(), guard).is_some());
        assert!(
            cue.receipt(booking.to_string().as_bytes(), Guard { delay: 24, ..guard })
                .is_none()
        );
        for (key, wrong) in [
            ("source", json!("B")),
            ("speed", json!("half")),
            ("finish", json!(142)),
            ("start", json!(60)),
        ] {
            let previous = booking[key].take();
            booking[key] = wrong;
            assert!(cue.receipt(booking.to_string().as_bytes(), guard).is_none());
            booking[key] = previous;
        }
        assert!(
            cue.receipt(
                booking.to_string().as_bytes(),
                Guard {
                    tick: 75,
                    expiry: 100,
                    ..guard
                }
            )
            .is_none()
        );
        assert!(cue.receipt(b"accepted", guard).is_none());
        let clear = Action::Clear { end: 110 };
        assert!(clear.command(42, Guard { tick: 110, ..guard }).is_none());
        assert!(clear.receipt(br#"{"at":110,"removed":1}"#, guard).is_none());
        assert!(clear.receipt(br#"{"at":109,"removed":1}"#, guard).is_some());
    }
}
