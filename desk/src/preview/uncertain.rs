//! Waiting out an edit's admission window cannot tell us whether it ran.
use super::{Action, Controls, Playback, Range, Snapshot, Transport};
use crate::Role;

pub(super) struct Uncertain {
    pub epoch: u64,
    pub expiry: u64,
}

// Only explicit pre-commit refusals are conclusive. In particular, the
// recorder can fail to serialize a reply *after* applying an edit.
pub(super) fn rejection(reply: &[u8]) -> Option<&'static str> {
    Some(match reply {
        b"command expired" => "Command expired. Check the latest pictures.",
        b"session epoch mismatch" => "Session changed. Verify the recorder epoch.",
        b"preview revision changed"
        | b"replay return changed"
        | b"replay return tick changed"
        | b"no current replay"
        | b"no current insert"
        | b"no delayed feed at return"
        | b"expected alternate return camera" => "Preview changed. Check the current return.",
        b"alternate return grain not available" => "Alternate return picture unavailable.",
        b"cue picture not ready" => "Wait for the parked picture to be buffered.",
        b"cue picture not published" => "Wait for Preview to publish the parked picture.",
        b"cue expires before playback" | b"cue too short to play" | b"stale preview cue" => {
            "Cue changed or expired. Check Preview before cueing again."
        }
        b"preview already cued" | b"preview cued; use cancel-cue" => {
            "Preview already has a parked cue."
        }
        b"mark no longer present on all cameras" | b"selection outside mark" => {
            "Check the protected range on both angles."
        }
        b"output overlap" | b"another cut occupies that tick" => {
            "Another booking occupies that time. Check Preview."
        }
        b"timeline full" | b"cut queue full" | b"too many requirements" => {
            "Schedule full. Check upcoming bookings."
        }
        b"range is not fully recorded"
        | b"insufficient recorded history"
        | b"feed not started"
        | b"mark extends beyond elapsed feed" => "Not enough recorded history. Check both angles.",
        b"hold list full" => "All hold slots are occupied.",
        b"no room for ingest"
        | b"insufficient delayed-playout capacity"
        | b"reads still occupy recording slots" => {
            "Recording capacity reserved. Check storage pressure."
        }
        _ => return None,
    })
}

impl Controls {
    // Bind the button to both the edit and the uninterrupted link on which
    // it was rendered. Newer pictures on that link are fine.
    pub(super) fn ack_ticket(&self, fresh: Option<&Snapshot>) -> Option<u64> {
        let unknown = self.uncertain.as_ref()?;
        let s = fresh?;
        let clock = &s.inspection;
        (self.linked()
            && !self.pending
            && !self.refresh
            && !s.preview_proxy_missing()
            && self.epoch == Some(unknown.epoch)
            && clock.epoch == unknown.epoch
            && clock.tick >= unknown.expiry)
            .then_some(self.interaction)
    }

    pub(super) fn acknowledge(
        &mut self,
        ticket: u64,
        role: Role,
        fresh: Option<&Snapshot>,
    ) -> bool {
        if role != Role::Replay || self.ack_ticket(fresh) != Some(ticket) {
            return false;
        }
        self.uncertain = None;
        self.retire_actions();
        self.message = "Outcome acknowledged · no edit retried".into();
        true
    }
}

impl Action {
    pub(super) fn description(&self, s: &Snapshot) -> String {
        let speed = |quarter| if quarter { "¼×" } else { "½×" };
        match self {
            Self::Clear { end } => format!("Clear replay ending at {end}"),
            Self::ReturnCut { end, source } => format!("Return to {} at {end}", s.camera(source)),
            Self::Double {
                sources: [a, b],
                frames,
                quarter,
            } => {
                format!(
                    "Roll {} → {} · {frames} frames each · {}",
                    s.camera(a),
                    s.camera(b),
                    speed(*quarter)
                )
            }
            Self::Cue {
                source,
                playback,
                range,
            } => {
                let camera = s.camera(source);
                if let Playback::Freeze(n) = playback {
                    return format!("Freeze {camera} · {n} ticks");
                }
                let rate = speed(*playback == Playback::Quarter);
                match range {
                    Range::Feed(n) => format!("Roll {camera} · {n} frames · {rate}"),
                    Range::Mark([a, b, _]) => format!(
                        "Recall {camera} {} · {rate}",
                        crate::operator::pictures(*a, *b)
                    ),
                }
            }
            Self::Transport(Transport::Mark([a, b, _])) => {
                format!("Mark both angles {}", crate::operator::pictures(*a, *b))
            }
            Self::Transport(Transport::Park {
                source,
                mark,
                selection,
                ..
            }) => {
                let [a, b] = selection.unwrap_or([mark[0], mark[1]]);
                format!(
                    "Cue {} {}",
                    s.camera(source),
                    crate::operator::pictures(a, b)
                )
            }
            Self::Transport(Transport::Play { quarter, cue }) => {
                format!("Roll {} · {}", cue.identity(s), speed(*quarter))
            }
            Self::Transport(Transport::Cancel(cue)) => format!("Cancel {}", cue.identity(s)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Endpoint, preview::Guard};

    fn session() -> (Controls, Snapshot) {
        let s = crate::decode(include_bytes!("../../monitor-example.json")).unwrap();
        let mut c = Controls::new(Endpoint {
            path: "/fixture".into(),
            remote: None,
        });
        c.observe(Some(&s));
        (c, s)
    }

    fn lose(c: &mut Controls, s: &Snapshot, action: Action) {
        let guard = Guard::for_action(s, &action).unwrap();
        c.begin(&action, s);
        c.finish(
            s.inspection.epoch,
            &action,
            guard,
            Err(anyhow::anyhow!("lost reply")),
        );
    }

    #[test]
    fn arbitrary_text_and_post_commit_errors_cannot_unlock_preview() {
        for reply in [
            "response too large",
            "accepted ",
            "OK",
            "null",
            "command expired?",
        ] {
            let (mut c, s) = session();
            let action = Action::Clear { end: 14 };
            c.begin(&action, &s);
            c.finish(
                s.inspection.epoch,
                &action,
                Guard::for_action(&s, &action).unwrap(),
                Ok(reply.as_bytes().to_vec()),
            );
            c.observe(Some(&s));
            assert!(c.uncertain.is_some() && !c.enabled(), "{reply}");
        }
        assert!(
            rejection(b"preview revision changed")
                .unwrap()
                .contains("current return")
        );
    }

    #[test]
    fn clear_waits_for_its_shortened_deadline_and_explicit_ack() {
        let (mut c, mut s) = session();
        lose(&mut c, &s, Action::Clear { end: 14 });
        assert!(c.message.contains("Clear replay ending at 14"));
        s.inspection.tick = 14;
        assert!(c.ack_ticket(Some(&s)).is_none()); // No post-completion observation yet.
        s.inspection.tick = 13;
        s.inspection.preview = None;
        s.preview_revision = Some(99);
        c.observe(Some(&s));
        assert!(c.ack_ticket(Some(&s)).is_none());
        s.inspection.tick = 14;
        c.observe(Some(&s));
        let ticket = c.ack_ticket(Some(&s)).unwrap();
        assert!(!c.enabled());
        assert!(!c.acknowledge(ticket, Role::Director, Some(&s)));
        assert!(!c.acknowledge(ticket, Role::Engineering, Some(&s)));
        assert!(!c.acknowledge(ticket, Role::Replay, None));
        s.preview_output.as_mut().unwrap().proxy_missing = true;
        assert!(c.ack_ticket(Some(&s)).is_none());
        assert!(!c.acknowledge(ticket, Role::Replay, Some(&s)));
        s.preview_output.as_mut().unwrap().proxy_missing = false;
        s.inspection.epoch += 1;
        assert!(!c.acknowledge(ticket, Role::Replay, Some(&s)));
        s.inspection.epoch -= 1;
        s.inspection.tick = 13;
        assert!(!c.acknowledge(ticket, Role::Replay, Some(&s)));
        s.inspection.tick = 15;
        c.observe(Some(&s));
        assert!(c.acknowledge(ticket, Role::Replay, Some(&s)));
        assert!(c.enabled());
        assert!(!c.acknowledge(ticket, Role::Replay, Some(&s)));
    }

    #[test]
    fn proxy_recovery_cannot_reactivate_a_pre_gap_acknowledgement() {
        let (mut c, mut s) = session();
        lose(&mut c, &s, Action::Clear { end: 14 });
        s.inspection.tick = 14;
        c.observe(Some(&s));
        let old = c.ack_ticket(Some(&s)).unwrap();
        s.preview_output.as_mut().unwrap().proxy_missing = true;
        c.observe(Some(&s));
        assert!(c.ack_ticket(Some(&s)).is_none());
        s.preview_output.as_mut().unwrap().proxy_missing = false;
        c.observe(Some(&s));
        assert!(!c.acknowledge(old, Role::Replay, Some(&s)));
        let current = c.ack_ticket(Some(&s)).unwrap();
        assert!(c.acknowledge(current, Role::Replay, Some(&s)));
    }

    #[test]
    fn returning_to_replay_requires_a_new_acknowledgement_listener() {
        let (mut c, mut s) = session();
        lose(&mut c, &s, Action::Clear { end: 14 });
        s.inspection.tick = 14;
        c.observe(Some(&s));
        let old = c.ack_ticket(Some(&s)).unwrap();
        let links = (c.generation, c.probe_generation);
        c.close_menu(); // Leaving Replay, even without an open menu.
        c.close_menu(); // Returning to the same monitor snapshot.
        assert_eq!(links, (c.generation, c.probe_generation));
        assert!(!c.acknowledge(old, Role::Replay, Some(&s)));
        assert!(!c.enabled());
        let fresh = c.ack_ticket(Some(&s)).unwrap();
        assert!(c.acknowledge(fresh, Role::Replay, Some(&s)));
    }

    #[test]
    fn unknown_roll_keeps_original_identity_when_preview_is_replaced() {
        let (mut c, mut s) = session();
        let cue: super::super::transport::Parked = serde_json::from_value(serde_json::json!({
            "id": 7, "source": s.inputs[1].as_ref().unwrap().source,
            "start":1,"end":3,"until":3010,"at":8,"finish":1508,"ready":true
        }))
        .unwrap();
        s.preview_cue = Some(cue.clone());
        let cancel = Action::Transport(Transport::Cancel(cue.clone()));
        assert_eq!(cancel.description(&s), "Cancel cue 7 · B 1–2");
        lose(&mut c, &s, cue.roll(true));
        s.preview_cue = None;
        c.observe(Some(&s));
        assert!(c.message.contains("Roll cue 7 · B 1–2 · ¼×"));
        assert!(!c.enabled());
    }

    #[test]
    fn matching_mark_never_pins_or_unlocks_and_old_buttons_expire() {
        let (mut c, mut s) = session();
        let mark = [0, 4, 3010];
        let action = Action::Transport(Transport::Mark(mark));
        lose(&mut c, &s, action.clone());
        s.latest_mark = Some(mark);
        s.inspection.tick += super::super::VALID_TICKS;
        c.observe(Some(&s));
        let old = c.ack_ticket(Some(&s)).unwrap();
        assert!(!c.enabled() && c.pinned.is_none());
        c.observe(None);
        assert!(!c.acknowledge(old, Role::Replay, Some(&s)));
        c.observe(Some(&s));
        assert!(!c.acknowledge(old, Role::Replay, Some(&s)));
        let ticket = c.ack_ticket(Some(&s)).unwrap();
        assert!(c.acknowledge(ticket, Role::Replay, Some(&s)));
        assert!(c.pinned.is_none() && c.recipe == Default::default());
        lose(&mut c, &s, action);
        s.inspection.tick += super::super::VALID_TICKS;
        c.observe(Some(&s));
        assert!(c.ack_ticket(Some(&s)).is_some());
        assert!(!c.acknowledge(ticket, Role::Replay, Some(&s)));
        assert!(!c.enabled());
    }

    #[test]
    fn lost_review_cue_names_the_dispatched_angle_and_trim() {
        let (mut c, s) = session();
        let source = s.inputs[1].as_ref().unwrap().source.clone();
        lose(
            &mut c,
            &s,
            Action::Transport(Transport::Park {
                source,
                mark: [0, 4, 3010],
                selection: Some([1, 3]),
                ticks: 1500,
            }),
        );
        assert!(c.message.contains("Cue B 1–2"));
        assert!(c.message.contains("lost reply"));
    }
}
