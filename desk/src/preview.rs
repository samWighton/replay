//! Preview-only controls. Each action is bound to the displayed session
//! and has an exclusive expiry on the server's 50 Hz timeline.
use super::{Desk, MINT, MUTED, Snapshot, exchange, query};
use gpui::{Context, div, prelude::*, rgb};
use serde::Deserialize;
use std::path::PathBuf;

const VALID_TICKS: u64 = 25;
const FRAMES: u64 = 10;

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Cue { source: String, quarter: bool },
    Clear { end: u64 },
}

impl Action {
    fn available(&self, snapshot: &Snapshot) -> bool {
        let returning = snapshot
            .inspection
            .preview
            .as_ref()
            .and_then(|p| p.return_point.as_ref())
            .map(|r| r.at);
        match self {
            Self::Cue { source, .. } => {
                returning.is_none()
                    && snapshot
                        .inputs
                        .iter()
                        .flatten()
                        .any(|input| input.source == *source && input.feed_frames() >= FRAMES)
            }
            Self::Clear { end } => returning == Some(*end),
        }
    }

    fn command(&self, epoch: u64, tick: u64) -> Option<String> {
        let expiry = tick.checked_add(VALID_TICKS)?;
        let body = match self {
            Self::Cue { source, quarter } => {
                if source.len() != 36 || !source.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                {
                    return None;
                }
                let speed = if *quarter { "--quarter" } else { "--half" };
                format!("instant-feed preview {source} {FRAMES} {speed}")
            }
            Self::Clear { end } if *end > tick => format!("clear-current preview {end}"),
            Self::Clear { .. } => return None,
        };
        Some(format!("@{epoch} before {expiry} {body}"))
    }

    fn receipt(&self, reply: &[u8], tick: u64) -> Option<String> {
        #[derive(Deserialize)]
        struct Booking {
            source: String,
            start: u64,
            end: u64,
            at: u64,
            finish: u64,
            speed: String,
        }
        #[derive(Deserialize)]
        struct Removal {
            at: u64,
            removed: usize,
        }
        let valid = tick..tick.checked_add(VALID_TICKS)?;
        match self {
            Self::Cue { source, quarter } => {
                let b: Booking = serde_json::from_slice(reply).ok()?;
                let (speed, span) = if *quarter {
                    ("quarter", 4)
                } else {
                    ("half", 2)
                };
                (b.source == *source
                    && valid.contains(&b.at.checked_sub(3)?)
                    && b.speed == speed
                    && b.end.checked_sub(b.start) == Some(FRAMES)
                    && b.finish.checked_sub(b.at) == Some(FRAMES * span))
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
    path: PathBuf,
    pub generation: u64,
    pub pending: bool,
    message: String,
    epoch: Option<u64>,
}

impl Controls {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            generation: 0,
            pending: false,
            message: String::new(),
            epoch: None,
        }
    }

    pub fn observe(&mut self, snapshot: Option<&Snapshot>) {
        if let Some(s) = snapshot {
            if self.epoch.is_some_and(|epoch| epoch != s.inspection.epoch) {
                self.message = "Session changed".into();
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
            let tick = s.inspection.tick;
            let button = |label: &'static str, action: Action| {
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
                        desk.preview(action.clone(), epoch, tick, cx)
                    }))
            };
            if let Some(r) = s
                .inspection
                .preview
                .as_ref()
                .and_then(|p| p.return_point.as_ref())
            {
                row = row.child(button("End current replay", Action::Clear { end: r.at }));
            } else if tick >= s.delay.saturating_add(FRAMES) {
                row = row.child(format!("Last {FRAMES} feed frames"));
                for (input, labels) in s
                    .inputs
                    .iter()
                    .flatten()
                    .zip([["A ½×", "A ¼×"], ["B ½×", "B ¼×"]])
                {
                    if input.feed_frames() < FRAMES {
                        row = row.child(format!(
                            "{}: {}/{FRAMES} recorded",
                            s.camera(&input.source),
                            input.feed_frames()
                        ));
                        continue;
                    }
                    for (label, quarter) in labels.into_iter().zip([false, true]) {
                        row = row.child(button(
                            label,
                            Action::Cue {
                                source: input.source.clone(),
                                quarter,
                            },
                        ));
                    }
                }
            } else {
                row = row.child("Waiting for feed history");
            }
        }
        row.child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(self.message.clone()),
        )
    }
}

impl Desk {
    fn preview(&mut self, action: Action, epoch: u64, tick: u64, cx: &mut Context<Self>) {
        let (Some(c), Ok(snapshot)) = (&mut self.controls, &self.state) else {
            return;
        };
        if c.pending
            || snapshot.inspection.epoch != epoch
            || snapshot.inputs[1].is_none()
            || snapshot.delay == 0
            || !action.available(snapshot)
        {
            return;
        }
        let Some(command) = action.command(epoch, tick) else {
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
                    let result = exchange(&path, command.as_bytes());
                    let state = query(&path)
                        .map_err(|e| format!("Disconnected   /   {}   /   {e}", path.display()));
                    (result, state)
                })
                .await;
            let message = match result {
                Ok(reply) => action.receipt(&reply, tick).unwrap_or_else(|| {
                    if !reply.is_empty()
                        && reply.len() <= 128
                        && reply.iter().all(|b| b.is_ascii_graphic() || *b == b' ')
                        && !reply.starts_with(b"{")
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
                    desk.state = state;
                    cx.notify();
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
    fn a_gap_disables_only_the_affected_angle_and_a_new_insert_blocks_stale_cues() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let [a, b] = s.inputs.each_ref().map(|i| Action::Cue {
            source: i.as_ref().unwrap().source.clone(),
            quarter: false,
        });
        assert!(Action::Clear { end: 14 }.available(&s));
        assert!(!Action::Clear { end: 15 }.available(&s));
        s.inspection.tick = 20;
        s.inputs[0].as_mut().unwrap().feed_range = Some([4, 14]);
        s.inputs[1].as_mut().unwrap().feed_range = Some([5, 14]);
        assert!(!a.available(&s));
        s.inspection.preview = None;
        assert!(a.available(&s));
        assert!(!b.available(&s));
    }

    #[test]
    fn only_accept_a_matching_preview_booking_from_the_guarded_window() {
        let source = "ed180445-195c-4205-a442-f69c93ab277e";
        let cue = Action::Cue {
            source: source.into(),
            quarter: true,
        };
        assert_eq!(
            cue.command(42, 100).unwrap(),
            format!("@42 before 125 instant-feed preview {source} 10 --quarter")
        );
        let mut booking =
            json!({"source":source,"speed":"quarter","start":65,"end":75,"at":103,"finish":143});
        assert!(cue.receipt(booking.to_string().as_bytes(), 100).is_some());
        for (key, wrong) in [
            ("source", json!("B")),
            ("speed", json!("half")),
            ("finish", json!(142)),
            ("start", json!(60)),
        ] {
            let previous = booking[key].take();
            booking[key] = wrong;
            assert!(cue.receipt(booking.to_string().as_bytes(), 100).is_none());
            booking[key] = previous;
        }
        assert!(cue.receipt(booking.to_string().as_bytes(), 75).is_none());
        assert!(cue.receipt(b"accepted", 100).is_none());
        let clear = Action::Clear { end: 110 };
        assert!(clear.command(42, 110).is_none());
        assert!(clear.receipt(br#"{"at":110,"removed":1}"#, 100).is_none());
        assert!(clear.receipt(br#"{"at":109,"removed":1}"#, 100).is_some());
    }
}
