//! Mark the delayed feed shown by a specific monitor sample. Never move
//! the selected interval forward by the network transit time.
use super::{Action, Guard, Playback, Range, Snapshot};
use anyhow::{Result, ensure};
use serde::Deserialize;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Endpoint,
        preview::{Controls, Field, Mode},
    };
    use anyhow::Context;
    use serde_json::json;

    fn session() -> (Controls, Snapshot) {
        let mut s = crate::decode(include_bytes!("../../monitor-example.json")).unwrap();
        s.inspection.tick = 30;
        s.inspection.preview = None;
        s.delay = 10;
        s.cue_limit = Some(1500);
        s.next_preview = None;
        for input in s.inputs.iter_mut().flatten() {
            input.feed_range = Some([0, 20]);
            input.protectable_feed_frames = Some(10);
        }
        let mut c = Controls::new(Endpoint {
            path: "/fixture".into(),
            remote: None,
        });
        c.observe(Some(&s));
        (c, s)
    }

    #[test]
    #[ignore = "requires the isolated Linux stepped_fixture session"]
    fn stepped_preview_transport() -> anyhow::Result<()> {
        let host = std::env::var("REPLAY_TEST_HOST")?;
        let path = std::env::var("REPLAY_TEST_SESSION")?;
        anyhow::ensure!(path.starts_with("/dev/shm/replay-step-test-") && !path[9..].contains('/'));
        let remote = std::sync::Arc::new(crate::remote::Remote::new(&host, &path)?);
        let lose_reply = std::env::var_os("REPLAY_TEST_LOST_ROLL").is_some();
        let mut c = Controls::new(Endpoint {
            path: path.clone().into(),
            remote: lose_reply.then(|| remote.clone()),
        });
        let sample = || -> anyhow::Result<Snapshot> {
            let s = remote.sample()?;
            assert_eq!(s.inspection.epoch, 100);
            assert!(s.next_programme.is_none());
            for (bus, report) in [
                ("programme", &s.programme_output),
                ("preview", &s.preview_output),
            ] {
                assert!(
                    report.as_ref().unwrap().proxy.is_some(),
                    "missing {bus} proxy at output {}",
                    s.inspection.tick - 1
                );
            }
            assert_eq!(
                s.programme_output.as_ref().unwrap().published_input(),
                Some((0, s.inspection.tick - 11))
            );
            Ok(s)
        };
        let press = |c: &mut Controls, s: &Snapshot, key: &str| -> anyhow::Result<Vec<u8>> {
            c.observe(Some(s));
            let (mut action, guard) = c
                .shortcut(key, s)
                .ok_or_else(|| anyhow::anyhow!("disabled {key} at {}", s.inspection.tick))?;
            if key == "b"
                && let Action::Transport(Transport::Park { selection, .. }) = &mut action
            {
                *selection = Some([12, 18]);
                assert!(action.available(s));
            }
            let cmd = action.command(s.inspection.epoch, guard).unwrap();
            c.begin(&action, s);
            let reply = remote.control(cmd.as_bytes())?;
            eprintln!("{cmd}: {}", String::from_utf8_lossy(&reply));
            assert!(action.receipt(&reply, guard).is_some());
            c.finish(s.inspection.epoch, &action, guard, Ok(reply.clone()));
            Ok(reply)
        };
        let first = sample()?;
        if lose_reply {
            c.observe(Some(&first));
            reconnect_preview(&mut c, &first)?;
        }
        let reserved = first.next_preview.is_some();
        if reserved {
            assert_eq!(first.next_preview.as_ref().unwrap().at, 145);
        }
        press(&mut c, &first, "m")?;
        let marked = sample()?;
        assert_eq!(marked.latest_mark, Some([10, 20, 3030]));
        let marked = if std::env::var_os("REPLAY_TEST_RESELECT").is_some() {
            ensure!(
                std::env::var_os("REPLAY_TEST_EXPIRY").is_some(),
                "reselect requires expiry drill"
            );
            let mut next = sample()?;
            for _ in 0..4 {
                if next.inspection.tick > 30 {
                    break;
                }
                next = sample()?;
            }
            assert!(next.inspection.tick > 30);
            press(&mut c, &next, "m")?;
            let both = sample()?;
            c.observe(Some(&both));
            let latest = both.latest_mark.context("missing second mark")?;
            assert!(latest[1] > 20 && c.pinned_mark(&both) == Some(latest));
            let generation = c.generation;
            for key in ["k", "left", "enter"] {
                c.bind_keys(Some(&both));
                assert!(c.browse(&both, key));
                assert!(c.rendered.is_empty());
            }
            assert_eq!(generation, c.generation);
            assert_eq!(c.pinned_mark(&both), Some([10, 20, 3030]));
            eprintln!("Selected original mark locally; latest remains {latest:?}");
            both
        } else {
            marked
        };
        press(&mut c, &marked, "a")?;
        let pending = sample()?;
        // Bypass the desk gate deliberately. A direct control client also
        // has to wait for the first publication before it can roll.
        let cue = pending.preview_cue.as_ref().unwrap();
        assert_eq!(cue.mark(), [10, 20, 3030]);
        assert_eq!(cue.finish - cue.at, if reserved { 50 } else { 1500 });
        assert!(pending.inspection.tick < cue.at);
        let premature = format!(
            "@100 before {} play-cue {} --half",
            pending.inspection.tick + 25,
            cue.id
        );
        let rejection = remote.control(premature.as_bytes())?;
        assert_eq!(rejection, b"cue picture not published");
        if std::env::var_os("REPLAY_TEST_EXPIRY").is_some() {
            ensure!(
                reserved && !lose_reply,
                "expiry drill requires a future booking and normal receipts"
            );
            let mut visible = sample()?;
            for _ in 0..20 {
                c.observe(Some(&visible));
                if c.shortcut("space", &visible).is_some() {
                    break;
                }
                visible = sample()?;
            }
            assert!(c.shortcut("space", &visible).is_some());
            press(&mut c, &visible, "escape")?;
            let mut back = sample()?;
            for _ in 0..8 {
                if back.preview_output.as_ref().unwrap().published_input()
                    == Some((1, back.inspection.tick - 11))
                {
                    break;
                }
                back = sample()?;
            }
            assert!(back.preview_cue.is_none());
            assert_eq!(
                back.preview_output.as_ref().unwrap().published_input(),
                Some((1, back.inspection.tick - 11))
            );
            press(&mut c, &back, "b")?;
            return expire_without_roll(&mut c, sample, marked.latest_mark.unwrap());
        }
        press(&mut c, &pending, "escape")?;
        let cancelled = sample()?;
        assert!(cancelled.preview_cue.is_none());
        press(&mut c, &cancelled, "b")?;
        let mut parked = sample()?;
        if reserved {
            let cue = parked.preview_cue.as_ref().unwrap();
            assert_eq!(cue.finish - cue.at, 50);
        }
        c.observe(Some(&parked));
        let scale = if std::env::var_os("REPLAY_TEST_QUARTER").is_some() {
            c.bind_keys(Some(&parked));
            assert!(c.change_parked_speed(&parked));
            assert!(c.rendered.is_empty());
            4
        } else {
            2
        };
        for _ in 0..20 {
            if c.shortcut("space", &parked).is_some() {
                break;
            }
            parked = sample()?;
        }
        if std::env::var_os("REPLAY_TEST_INTERRUPT").is_some() {
            parked = recover_parked(&remote, &parked)?;
        }
        let at = if lose_reply {
            lose_roll(&mut c, &parked, scale)?
        } else {
            let reply = press(&mut c, &parked, "space")?;
            let booking: serde_json::Value = serde_json::from_slice(&reply)?;
            let at = booking["at"].as_u64().unwrap();
            assert_eq!(booking["start"], 12);
            assert_eq!(booking["end"], 18);
            assert_eq!(booking["finish"], at + 6 * scale);
            at
        };
        let finish = at + 6 * scale;
        let mut seen = 0;
        let mut last = parked.inspection.tick - 1;
        for _ in 0..110 {
            let s = sample().with_context(|| format!(
                "watching B at 1/{scale} speed [{at},{finish}), saw {seen}/{} ticks, last output {last}",
                6 * scale
            ))?;
            assert!(s.preview_cue.is_none());
            assert_eq!(s.latest_mark, Some([10, 20, 3030]));
            let tick = s.inspection.tick - 1;
            last = tick;
            let published = s.preview_output.as_ref().unwrap().published_input();
            if lose_reply {
                c.observe(Some(&s));
                c.bind_keys(Some(&s));
                assert!(c.rendered.is_empty() && !c.enabled());
                let expiry = c.uncertain.as_ref().unwrap().expiry;
                let ticket = c.ack_ticket(Some(&s));
                assert_eq!(ticket.is_some(), s.inspection.tick >= expiry);
                if tick >= finish {
                    let Some(ticket) = ticket else { continue };
                    assert!(c.acknowledge(ticket, crate::Role::Replay, Some(&s)));
                    assert!(c.rendered.is_empty());
                    eprintln!(
                        "Roll explicitly acknowledged at {} after deadline {expiry}",
                        s.inspection.tick
                    );
                }
            }
            if tick >= finish {
                assert_eq!(published, Some((1, tick - 10)));
                assert_eq!(
                    s.preview_output
                        .as_ref()
                        .unwrap()
                        .return_label(tick + 1)
                        .unwrap()
                        .0,
                    format!(
                        "Return at {finish} · Delayed B · source {} published",
                        finish - 10
                    )
                );
                assert_eq!(seen, 6 * scale);
                // No second trim: the other camera must use the confirmed
                // selection, even though the shared mark is longer.
                let reverse: Parked = serde_json::from_slice(&press(&mut c, &s, "a")?)?;
                assert_eq!(reverse.mark(), [12, 18, 3030]);
                if reserved {
                    assert_eq!(reverse.finish - reverse.at, 50);
                }
                assert_eq!(s.camera(&reverse.source), "A");
                let pending = sample()?;
                assert_eq!(pending.latest_mark, Some([10, 20, 3030]));
                press(&mut c, &pending, "escape")?;
                let restored = sample()?;
                assert!(restored.preview_cue.is_none());
                return competing_desks(
                    &remote,
                    &crate::remote::Remote::new(&host, &path)?,
                    &restored,
                );
            }
            if tick >= at {
                assert_eq!(published, Some((1, 12 + (tick - at) / scale)));
                if tick == at + seen {
                    seen += 1;
                }
            }
        }
        anyhow::bail!("no scheduled return")
    }

    // Let the whole shortened hold elapse using only picture requests.
    // Test both sides of the lead cutoff and the publication boundary.
    fn expire_without_roll(
        c: &mut Controls,
        sample: impl Fn() -> Result<Snapshot>,
        latest: [u64; 3],
    ) -> Result<()> {
        let pending = sample()?;
        let cue = pending.preview_cue.context("expected pending B")?;
        assert_eq!(cue.finish - cue.at, 50);
        let mut next = cue.at;
        let mut armed = false;
        let mut closed = false;
        for _ in 0..225 {
            let s = sample()?;
            c.observe(Some(&s));
            let tick = s.inspection.tick;
            let published = s.preview_output.as_ref().unwrap().published_input();
            assert_eq!(s.latest_mark, Some(latest));
            assert_eq!(c.pinned_mark(&s), Some([10, 20, 3030]));
            if tick > cue.at && tick <= cue.finish {
                assert_eq!(published, Some((1, 12)));
                assert!(tick - 1 <= next);
                next = tick;
            }
            let roll = c.shortcut("space", &s).is_some();
            let cancel = c.shortcut("escape", &s).is_some();
            if tick < cue.finish {
                assert_eq!(s.preview_cue.as_ref().unwrap().id, cue.id);
                assert!(cancel);
                let open = tick > cue.at && tick + s.instant_lead.unwrap() < cue.finish;
                assert_eq!(roll, open);
                armed |= roll;
                closed |= armed && !roll;
            } else {
                assert!(s.preview_cue.is_none() && !roll && !cancel);
                assert_eq!(s.next_preview.as_ref().unwrap().at, 145);
                if tick > cue.finish {
                    assert!(armed && closed && next == cue.finish);
                    assert_eq!(published, Some((1, cue.finish - 10)));
                    assert!(
                        s.preview_output
                            .as_ref()
                            .unwrap()
                            .return_label(tick)
                            .is_some()
                    );
                    eprintln!(
                        "B held {}→{}, Roll closed before expiry, delayed B returned without edit",
                        cue.at, cue.finish
                    );
                    return Ok(());
                }
            }
        }
        anyhow::bail!("missing expiry publication")
    }

    fn reconnect_preview(c: &mut Controls, picture: &Snapshot) -> Result<Snapshot> {
        let probe = c.probe().context("expected read-only Preview probe")?;
        let monitor = c.path.monitor()?;
        c.complete_probe(
            probe,
            picture.check_control(&monitor, picture.inspection.tick),
        );
        assert!(c.linked());
        Ok(monitor)
    }

    fn lose_roll(c: &mut Controls, parked: &Snapshot, scale: u64) -> Result<u64> {
        c.observe(Some(parked));
        let (action, guard) = c.shortcut("space", parked).context("expected armed Roll")?;
        let epoch = parked.inspection.epoch;
        let command = action.command(epoch, guard).unwrap();
        c.begin(&action, parked);
        c.path.remote.as_ref().unwrap().lose_roll_reply(&command)?;
        c.finish(
            epoch,
            &action,
            guard,
            Err(anyhow::anyhow!("intentional partial reply")),
        );
        assert!(!c.linked() && !c.enabled());
        assert!(c.message.contains("Outcome unknown: Roll cue 2 · B 12–17"));
        eprintln!("{command}: {}", c.message);
        // Inspect the schedule only as the fixture's picture oracle. The
        // desk must stay latched even when every publication later matches.
        let monitor = reconnect_preview(c, parked)?;
        assert!(!c.enabled() && c.ack_ticket(Some(&monitor)).is_none());
        let shot = monitor.next_preview.context("missing queued Roll")?;
        assert_eq!(
            (shot.start, shot.end, shot.finish - shot.at),
            (12, 18, 6 * scale)
        );
        Ok(shot.at)
    }

    // Break only the picture socket. The next read must fail, not silently
    // reconnect. A fresh monitor checks the surviving link before any edit.
    fn recover_parked(
        remote: &crate::remote::Remote,
        before: &Snapshot,
    ) -> anyhow::Result<Snapshot> {
        let cue = before.preview_cue.as_ref().unwrap();
        assert!(cue.waiting(before).is_none());
        remote.interrupt_pictures()?;
        let failure = remote
            .sample()
            .err()
            .context("picture interruption went unnoticed")?;
        assert!(format!("{failure:#}").contains("existing pictures SSH link"));
        let monitor = crate::decode(&remote.control(b"monitor")?)?;
        before.check_run(&monitor)?;
        assert_eq!(monitor.preview_cue.as_ref(), Some(cue));
        let first = remote
            .sample()
            .context("reattaching pictures while parked")?;
        before.check_run(&first)?;
        assert_eq!(first.preview_cue.as_ref(), Some(cue));
        assert!(first.inspection.tick >= before.inspection.tick);
        for _ in 0..4 {
            let next = remote.sample().context("confirming recovered clock")?;
            first.check_run(&next)?;
            assert_eq!(next.preview_cue.as_ref(), Some(cue));
            assert!(cue.waiting(&next).is_none());
            assert!(next.programme_output.as_ref().unwrap().proxy.is_some());
            if next.inspection.tick > first.inspection.tick {
                eprintln!(
                    "Pictures recovered on parked cue {}: {} → {}",
                    cue.id, first.inspection.tick, next.inspection.tick
                );
                return Ok(next);
            }
        }
        anyhow::bail!("no clock advance after picture reconnect")
    }

    fn issue(
        desk: &crate::remote::Remote,
        s: &Snapshot,
        action: &Action,
    ) -> anyhow::Result<Vec<u8>> {
        assert!(action.available(s));
        let guard = Guard::for_action(s, action).unwrap();
        let cmd = action.command(s.inspection.epoch, guard).unwrap();
        let reply = desk
            .control(cmd.as_bytes())
            .with_context(|| format!("issuing {cmd}"))?;
        eprintln!("{cmd}: {}", String::from_utf8_lossy(&reply));
        assert!(action.receipt(&reply, guard).is_some());
        Ok(reply)
    }

    // Both desks see the same return tick. One changes the route; an End
    // rendered before that change must not shorten the second replay.
    fn competing_desks(
        first: &crate::remote::Remote,
        second: &crate::remote::Remote,
        before: &Snapshot,
    ) -> anyhow::Result<()> {
        let monitor = second
            .control(b"monitor")
            .context("second desk Preview check")?;
        before.check_run(&crate::decode(&monitor)?)?;
        let replay = crate::preview::Recipe::default().action(before, 1).unwrap();
        let reply = issue(first, before, &replay)?;
        let booking: serde_json::Value = serde_json::from_slice(&reply)?;
        let end = booking["finish"].as_u64().unwrap();
        let mut raced = false;
        for _ in 0..110 {
            let s = first.sample().with_context(|| {
                format!("first desk watching return at {end}, route changed: {raced}")
            })?;
            let tick = s.inspection.tick - 1;
            assert!(s.next_programme.is_none());
            if tick >= end {
                assert!(raced);
                assert_eq!(
                    s.preview_output
                        .as_ref()
                        .unwrap()
                        .return_label(tick + 1)
                        .unwrap()
                        .0,
                    format!(
                        "Return at {end} · Delayed A · source {} published",
                        end - 10
                    )
                );
                assert_eq!(
                    s.preview_output.as_ref().unwrap().published_input(),
                    Some((0, tick - 10))
                );
                return early_end(first, &s);
            }
            if !raced && let Some(alternate) = Action::alternate(&s) {
                let clear = Action::Clear { end };
                let stale = clear
                    .command(s.inspection.epoch, Guard::for_action(&s, &clear).unwrap())
                    .unwrap();
                issue(second, &s, &alternate).context("second desk selecting return")?;
                let reply = first
                    .control(stale.as_bytes())
                    .context("first desk attempting stale End")?;
                eprintln!("{stale}: {}", String::from_utf8_lossy(&reply));
                assert_eq!(reply, b"preview revision changed");
                raced = true;
            }
            if raced && tick >= booking["at"].as_u64().unwrap() {
                assert_eq!(s.preview_output.unwrap().published_input().unwrap().0, 1);
            }
        }
        anyhow::bail!("no return after second desk changed the route")
    }

    // Preview now follows A. Book B, choose B as the eventual destination,
    // then interrupt early. The immediate return is A; the cut stays queued.
    fn early_end(desk: &crate::remote::Remote, before: &Snapshot) -> anyhow::Result<()> {
        let action = crate::preview::Recipe::default().action(before, 1).unwrap();
        let booking: serde_json::Value = serde_json::from_slice(&issue(desk, before, &action)?)?;
        let end = booking["finish"].as_u64().unwrap();
        let mut routed = false;
        let mut cleared = None;
        for _ in 0..110 {
            let s = desk.sample()?;
            let tick = s.inspection.tick - 1;
            assert_eq!(
                s.programme_output.as_ref().unwrap().published_input(),
                Some((0, tick - 10))
            );
            if let Some(at) = cleared {
                if tick < at {
                    continue;
                }
                let output = s.preview_output.as_ref().unwrap();
                assert_eq!(
                    output.published_input(),
                    Some((usize::from(tick >= end), tick - 10))
                );
                assert_eq!(
                    output.return_label(tick + 1).unwrap().0,
                    format!("Return at {at} · Delayed A · source {} published", at - 10)
                );
                if tick >= end {
                    return Ok(());
                }
            } else if !routed {
                if let Some(cut) = Action::alternate(&s) {
                    issue(desk, &s, &cut)?;
                    routed = true;
                }
            } else {
                assert_eq!(s.end_label(), "End → delayed A");
                assert_eq!(s.preview_cut.as_ref().unwrap().at, end);
                let receipt: serde_json::Value =
                    serde_json::from_slice(&issue(desk, &s, &Action::Clear { end })?)?;
                let at = receipt["at"].as_u64().unwrap();
                assert!(at < end);
                cleared = Some(at);
            }
        }
        anyhow::bail!("early End did not return before the preserved camera cut")
    }

    #[test]
    fn displayed_mark_stops_at_preview_takeover_even_before_redraw() {
        let (c, mut s) = session();
        let (action, mut guard) = c.shortcut("m", &s).unwrap();
        s.next_preview = Some(
            serde_json::from_value(json!({
                "source":s.inputs[1].as_ref().unwrap().source,"start":0,"end":1,
                "at":34,"finish":35,"speed":"normal"
            }))
            .unwrap(),
        );
        assert!(guard.revalidate(Guard::for_action(&s, &action).unwrap()));
        assert_eq!(guard.expiry, 34);
        assert_eq!(
            action.command(100, guard).unwrap(),
            "@100 before 34 mark-range 10 20 3030"
        );
        s.inspection.tick = 34;
        s.next_preview = None;
        s.inspection.preview = crate::decode(include_bytes!("../../monitor-example.json"))
            .unwrap()
            .inspection
            .preview;
        assert!(!action.available(&s));
        assert!(c.shortcut("m", &s).is_none());
    }

    #[test]
    fn full_hold_table_blocks_new_marks_but_not_a_confirmed_selection() {
        let (mut c, mut s) = session();
        let (rendered, _) = c.shortcut("m", &s).unwrap();
        let parent = [10, 20, 3030];
        s.latest_mark = Some(parent);
        s.cue_range = true;
        c.recipe.mode = Mode::Park;
        c.pinned = Some(parent);
        c.confirmed_trim = Some([12, 18]);
        s.inputs[1].as_mut().unwrap().holds_full_until = Some(80);
        assert!(!rendered.available(&s));
        assert!(c.shortcut("m", &s).is_none());
        assert!(s.mark_lengths().is_empty());
        assert_eq!(
            c.recipe.mark_shortfall(&s).unwrap(),
            "M unavailable · B holds full · expiry in 1.00 s"
        );
        s.inputs[0].as_mut().unwrap().holds_full_until = Some(130);
        assert_eq!(
            s.hold_shortfall().unwrap(),
            "A holds full · expiry in 2.00 s"
        );
        s.inputs[1].as_mut().unwrap().holds_full_until = Some(130);
        assert_eq!(
            s.hold_shortfall().unwrap(),
            "A/B holds full · expiry in 2.00 s"
        );
        for key in ["a", "b"] {
            let (action, guard) = c.shortcut(key, &s).unwrap();
            assert_eq!(
                Controls::transport_target(&action).as_deref(),
                Some("Trim 12–17")
            );
            assert!(action.command(100, guard).unwrap().ends_with("1500 12 18"));
        }
        for input in s.inputs.iter_mut().flatten() {
            input.holds_full_until = None;
        }
        assert!(c.shortcut("m", &s).is_some());
        assert_eq!(c.trim(&s), Some([12, 18]));
    }

    #[test]
    fn queued_selection_binds_tick_and_never_replays_an_old_click() {
        let (mut c, mut s) = session();
        let inputs = s.inputs.each_ref().map(|i| i.as_ref().unwrap());
        let sources = inputs.map(|i| i.source.clone());
        let flows = inputs.map(|i| i.flow.clone());
        for tick in [20, 19, 24, 25] {
            let spot = crate::spot::Spot::new(100, 100 + tick, &sources, &flows).unwrap();
            c.load_spot(&spot.code(), &s);
        }
        let status = |i: usize, s: &Snapshot| c.queued_moment(&c.other_spots[i], s).0;
        assert_eq!(status(0, &s), "Next on feed");
        assert_eq!(status(1, &s), "Range fits");
        assert_eq!(status(2, &s), "Feed in 0.08 s");
        s.inputs[1].as_mut().unwrap().holds_full_until = Some(60);
        assert_eq!(status(1, &s), "Holds full");
        s.inputs[1].as_mut().unwrap().holds_full_until = None;
        let ticket = c.interaction;
        assert!(c.select_spot(19, ticket));
        assert!(!c.select_spot(24, ticket));
        assert_eq!(c.spot.as_ref().unwrap().tick, 19);
        assert!(c.shortcut("p", &s).is_some());
        assert!(!c.pending && s.latest_mark.is_none());
        assert!(c.next_spot());
        assert_eq!(c.spot.as_ref().unwrap().tick, 20);
        assert!(c.shortcut("p", &s).is_none());
    }

    #[test]
    fn local_moments_keep_hidden_gap_evidence_and_never_retarget_after_receipt() {
        let (mut c, mut s) = session();
        let inputs = s.inputs.each_ref().map(|i| i.as_ref().unwrap());
        let sources = inputs.map(|i| i.source.clone());
        let flows = inputs.map(|i| i.flow.clone());
        let code = |i| {
            crate::spot::Spot::new(100, 100 + i, &sources, &flows)
                .unwrap()
                .code()
        };
        for i in [6_u64, 17, 18, 19, 20] {
            c.load_spot(&code(i), &s);
        }
        assert_eq!(c.spot.as_ref().unwrap().tick, 19);
        assert_eq!(c.other_spots.len(), 3);
        assert!(c.message.contains("Four local"));
        s.inputs[0].as_mut().unwrap().upcoming_gap = Some([6, 7]);
        c.observe(Some(&s));
        s.inputs[0].as_mut().unwrap().upcoming_gap = None;
        c.load_spot(&code(6), &s);
        assert!(c.spot.as_ref().unwrap().gap(1).is_some());
        assert_eq!(c.other_spots.len(), 3);
        assert!(c.next_spot());
        assert_eq!(c.spot.as_ref().unwrap().tick, 17);
        c.load_spot(&code(19), &s);
        let (mark, g) = c.shortcut("p", &s).unwrap();
        assert!(c.finish(
            100,
            &mark,
            g,
            Ok(br#"{"cameras":2,"start":10,"end":20,"until":3030}"#.to_vec()),
        ));
        c.observe(Some(&s));
        assert!(c.spot.is_none() && c.shortcut("p", &s).is_none());
        assert_eq!(c.other_spots.len(), 3);
        // A change of epoch invalidates even unselected reminders.
        s.inspection.epoch += 1;
        c.observe(Some(&s));
        assert!(c.spot.is_none() && !c.next_spot());
    }

    #[test]
    fn pasted_camera_moment_waits_for_both_feeds_and_does_not_retarget_mark_feed() {
        let (mut c, mut s) = session();
        let inputs = s.inputs.each_ref().map(|i| i.as_ref().unwrap());
        let code = crate::spot::Spot::new(
            100,
            120,
            &inputs.map(|i| i.source.clone()),
            &inputs.map(|i| i.flow.clone()),
        )
        .unwrap()
        .code();
        assert!(crate::spot::Spot::parse(&format!("{code}:roll"), &s).is_none());
        c.spot = crate::spot::Spot::parse(&code, &s);
        assert!(c.shortcut("p", &s).is_none());
        let mut spot = c.spot.clone().unwrap();
        s.inputs[0].as_mut().unwrap().upcoming_gap = Some([9, 11]);
        spot.observe(&s);
        // Both angles also report the earlier fixture gap at tick four.
        assert_eq!(spot.gap(25).as_deref(), Some("A + B gap · Try 0.2 s"));
        assert!(spot.gap(10).is_none());
        s.ingest = Some(crate::engineering::IngestTiming {
            publication_offset: 6,
            capture_lag: 7,
        });
        s.inspection.tick = 22;
        assert_eq!(spot.countdown(&s), "HQ due in 0.08 s   ·   Feed in 0.16 s");
        s.inputs[0].as_mut().unwrap().upcoming_gap = Some([12, 14]);
        spot.observe(&s);
        assert_eq!(
            spot.gap(10).as_deref(),
            Some("A gap · Fewer than 10 frames · Choose another moment")
        );
        assert!(spot.gap(7).is_none());
        s.inputs[1].as_mut().unwrap().upcoming_gap = Some([20, 21]);
        spot.observe(&s);
        s.inputs[1].as_mut().unwrap().upcoming_gap = Some([22, 23]);
        spot.observe(&s);
        assert_eq!(spot.code(), code);
        assert_eq!(
            spot.gap(10).as_deref(),
            Some("B missed this picture · Choose another moment")
        );
        for input in s.inputs.iter_mut().flatten() {
            input.upcoming_gap = None;
        }
        s.inspection.tick = 32;
        s.inputs[0].as_mut().unwrap().feed_range = Some([0, 22]);
        assert!(c.shortcut("p", &s).is_none());
        for input in s.inputs.iter_mut().flatten() {
            input.feed_range = Some([0, 22]);
            input.protectable_feed_frames = Some(12);
        }
        let (moment, g) = c.shortcut("p", &s).unwrap();
        c.recipe.duration = 1;
        assert_eq!(c.spot_shortfall(&s), "Short on history · Try 0.2 s");
        c.recipe.duration = 0;
        assert_eq!(
            moment.command(100, g).unwrap(),
            "@100 before 57 mark-range 11 21 3032"
        );
        s.preview_cue = Some(Parked {
            id: 5,
            source: s.inputs[0].as_ref().unwrap().source.clone(),
            start: 10,
            end: 20,
            until: 3030,
            at: 33,
            finish: 50,
            ready: true,
        });
        c.observe(Some(&s));
        let (cancel, guard) = c.shortcut("escape", &s).unwrap();
        let before = cancel.command(100, guard);
        c.load_spot(&code, &s);
        c.bind_keys(Some(&s));
        assert!(
            !c.rendered
                .iter()
                .any(|(key, _, _)| matches!(*key, "p" | "m"))
        );
        let (cancel, guard) = c.shortcut("escape", &s).unwrap();
        assert_eq!(before, cancel.command(100, guard));
        s.preview_cue = None;
        c.observe(Some(&s));
        assert!(c.shortcut("p", &s).is_some());
        let (feed, g) = c.shortcut("m", &s).unwrap();
        assert_eq!(
            feed.command(100, g).unwrap(),
            "@100 before 57 mark-range 12 22 3032"
        );
        c.bind_keys(Some(&s));
        assert!(c.rendered.iter().any(|(key, _, _)| *key == "p"));
        s.inputs[0].as_mut().unwrap().upcoming_gap = Some([20, 21]);
        c.observe(Some(&s));
        assert!(c.rendered.is_empty());
        s.inputs[0].as_mut().unwrap().upcoming_gap = None;
        c.load_spot("not a moment", &s);
        assert!(c.message.contains("Previous moment"));
        c.load_spot(&code, &s);
        assert!(c.shortcut("p", &s).is_none());
        assert!(c.shortcut("m", &s).is_some());
        s.inputs.swap(0, 1);
        assert!(crate::spot::Spot::parse(&code, &s).is_none());
        assert!(c.shortcut("p", &s).is_none());
        s.inputs.swap(0, 1);
        s.inspection.epoch += 1;
        c.observe(Some(&s));
        assert!(c.spot.is_none());
        assert!(crate::spot::Spot::parse(&code, &s).is_none());
    }

    #[test]
    fn mark_binds_displayed_interval_then_cue_requires_exact_hold() {
        let (mut c, mut s) = session();
        let (mark, g) = c.shortcut("m", &s).unwrap();
        assert_eq!(
            mark.command(100, g).unwrap(),
            "@100 before 55 mark-range 10 20 3030"
        );
        assert!(
            mark.receipt(br#"{"cameras":2,"start":10,"end":20,"until":3030}"#, g)
                .is_some()
        );
        assert!(
            mark.receipt(br#"{"cameras":2,"start":11,"end":21,"until":3030}"#, g)
                .is_none()
        );
        s.inputs[1].as_mut().unwrap().protectable_feed_frames = Some(9);
        assert!(c.shortcut("m", &s).is_none());
        c.finish(
            s.inspection.epoch,
            &mark,
            g,
            Ok(br#"{"cameras":2,"start":10,"end":20,"until":3030}"#.to_vec()),
        );
        assert!(c.recipe.mode == Mode::Park);
        c.observe(Some(&s));
        assert!(c.shortcut("a", &s).is_none());
        s.latest_mark = Some([10, 20, 3030]);
        let (park, guard) = c.shortcut("b", &s).unwrap();
        let source = s.inputs[1].as_ref().unwrap().source.clone();
        assert_eq!(
            park.command(100, guard).unwrap(),
            format!("@100 before 55 cue-preview {source} 10 20 3030 1500")
        );
        let receipt = json!({"id":3,"source":source,"start":10,"end":20,"until":3030,"at":33,"finish":1533,"ready":false});
        assert!(
            park.receipt(receipt.to_string().as_bytes(), guard)
                .is_some()
        );
        s.latest_mark = Some([11, 21, 3031]);
        assert!(!park.available(&s));
        assert!(c.shortcut("b", &s).is_none());
        s.shared_marks = Some(vec![[10, 20, 3030], [11, 21, 3031]]);
        assert_eq!(c.shortcut("b", &s).unwrap().0, park);
        c.pinned = None;
        assert_ne!(c.shortcut("b", &s).unwrap().0, park);
        s.cue_limit = None;
        assert!(c.shortcut("b", &s).is_none());
    }

    #[test]
    fn review_never_follows_an_unseen_peer_mark_or_loses_a_still_protected_draft() {
        let (mut c, mut s) = session();
        c.recipe.mode = Mode::Park;
        let shown = [10, 20, 3030];
        let newer = [11, 21, 3031];
        let latest = [12, 22, 3032];
        s.latest_mark = Some(shown);
        c.bind_keys(Some(&s));
        assert_eq!(c.displayed_mark(&s), Some(shown));
        s.latest_mark = Some(newer);
        s.shared_marks = Some(vec![shown, newer]);
        assert!(c.displayed_mark(&s).is_none());
        c.bind_keys(Some(&s));
        c.begin_review(c.displayed_mark(&s).unwrap());
        assert!(c.rendered.is_empty());
        s.latest_mark = Some(latest);
        s.shared_marks = Some(vec![shown, newer, latest]);
        assert_eq!(c.review_mark(&s), Some(newer));
        c.bind_keys(Some(&s));
        assert_eq!(c.displayed_mark(&s), Some(newer));
        s.shared_marks = Some(vec![latest]);
        assert!(c.review_mark(&s).is_none());
        assert!(c.shortcut("a", &s).is_none());
    }

    #[test]
    fn reverse_trim_is_local_to_the_confirmed_parent_and_reset_invalidates_keys() {
        let (mut c, mut s) = session();
        s.cue_range = true;
        let parent = [10, 20, 3030];
        s.latest_mark = Some(parent);
        c.recipe.mode = Mode::Park;
        let (mut park, guard) = c.shortcut("b", &s).unwrap();
        let Action::Transport(Transport::Park { selection, .. }) = &mut park else {
            panic!()
        };
        *selection = Some([12, 18]);
        let reply = json!({"id":1,"source":s.inputs[1].as_ref().unwrap().source,
            "start":12,"end":18,"until":3030,"at":33,"finish":1533,"ready":false});
        c.begin(&park, &s);
        c.finish(
            s.inspection.epoch,
            &park,
            guard,
            Ok(b"output overlap".to_vec()),
        );
        c.observe(Some(&s));
        assert!(c.trim(&s).is_none());
        c.begin(&park, &s);
        c.finish(
            s.inspection.epoch,
            &park,
            guard,
            Ok(reply.to_string().into_bytes()),
        );
        let other = [15, 25, 3035];
        s.latest_mark = Some(other);
        s.shared_marks = Some(vec![parent, other]);
        c.observe(Some(&s));
        c.bind_keys(Some(&s));
        let (reverse, guard) = c.shortcut("a", &s).unwrap();
        assert!(
            reverse
                .command(s.inspection.epoch, guard)
                .unwrap()
                .ends_with("10 20 3030 1500 12 18")
        );
        assert!(c.reset_trim(&s));
        assert!(c.rendered.is_empty());
        assert_eq!(c.pinned_mark(&s), Some(parent));
        let (full, guard) = c.shortcut("a", &s).unwrap();
        assert!(
            full.command(s.inspection.epoch, guard)
                .unwrap()
                .ends_with("10 20 3030 1500")
        );
        s.shared_marks = Some(vec![other]);
        assert!(c.shortcut("b", &s).is_none());
    }

    #[test]
    fn parked_comparison_requires_visible_published_cue_and_exact_protected_trim() {
        let (mut c, mut s) = session();
        let parent = [10, 20, 3030];
        s.latest_mark = Some(parent);
        c.recipe.mode = Mode::Park;
        c.pinned = Some(parent);
        c.confirmed_trim = Some([12, 18]);
        s.inspection.tick = 36;
        let mut cue = Parked {
            id: 7,
            source: s.inputs[1].as_ref().unwrap().source.clone(),
            start: 12,
            end: 18,
            until: 3030,
            at: 33,
            finish: 80,
            ready: true,
        };
        s.preview_cue = Some(cue.clone());
        c.bind_keys(Some(&s));
        assert!(c.displayed_park(&s).is_none());
        s.preview_output = Some(
            serde_json::from_value(json!({
                "latest":{"tick":35,"kind":"present","camera":1,"source":12,"late":false},
                "misses":0,"consecutive_misses":0,"late":0
            }))
            .unwrap(),
        );
        c.bind_keys(Some(&s));
        assert_eq!(c.displayed_park(&s), Some((parent, 7)));
        cue.id = 8;
        s.preview_cue = Some(cue.clone());
        assert!(c.displayed_park(&s).is_none());
        c.bind_keys(Some(&s));
        assert_eq!(c.displayed_park(&s), Some((parent, 8)));
        c.close_menu();
        assert!(c.displayed_park(&s).is_none());
        assert_eq!(c.parked_review(&s), Some((parent, 8)));
        s.preview_output.as_mut().unwrap().proxy_missing = true;
        assert!(c.parked_review(&s).is_none());
        s.preview_output.as_mut().unwrap().proxy_missing = false;
        cue.end = 19;
        s.preview_cue = Some(cue);
        assert!(c.parked_review(&s).is_none());
        s.preview_cue = None;
        assert!(c.parked_review(&s).is_none());
        assert_eq!(c.trim(&s), Some([12, 18]));
    }

    #[test]
    fn next_mark_duration_does_not_resize_or_displace_the_reverse_angle() {
        let (mut c, mut s) = session();
        let parent = [10, 20, 3030];
        s.latest_mark = Some(parent);
        s.cue_range = true;
        c.recipe.mode = Mode::Park;
        c.pinned = Some(parent);
        c.confirmed_trim = Some([12, 18]);
        let previous = c.shortcut("b", &s).unwrap().0;
        c.recipe.duration = 1;
        s.inspection.tick = 40;
        for input in s.inputs.iter_mut().flatten() {
            input.feed_range = Some([0, 30]);
        }
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(25);
        assert_eq!(
            c.recipe.mark_shortfall(&s).unwrap(),
            "M unavailable · B 10/25 frames"
        );
        assert!(c.shortcut("m", &s).is_none());
        assert_eq!(c.shortcut("b", &s).unwrap().0, previous);
        s.inputs[1].as_mut().unwrap().protectable_feed_frames = Some(25);
        assert!(c.recipe.mark_shortfall(&s).is_none());
        let (mark, guard) = c.shortcut("m", &s).unwrap();
        assert_eq!(
            mark.command(100, guard).unwrap(),
            "@100 before 65 mark-range 5 30 3040"
        );
        assert_eq!(c.shortcut("b", &s).unwrap().0, previous);
    }

    #[test]
    fn shorter_standby_fits_before_an_existing_booking_without_moving_the_mark() {
        let (mut c, mut s) = session();
        c.recipe.mode = Mode::Park;
        let parent = [10, 20, 3030];
        s.latest_mark = Some(parent);
        c.pinned = Some(parent);
        c.confirmed_trim = Some([12, 18]);
        s.next_preview = Some(
            serde_json::from_value(json!({
                "source":s.inputs[1].as_ref().unwrap().source,"start":0,"end":1,
                "at":307,"finish":308,"speed":"normal"
            }))
            .unwrap(),
        );
        c.bind_keys(Some(&s));
        let (action, guard) = c.shortcut("b", &s).unwrap();
        assert_eq!(guard.expiry, 55);
        assert!(
            action
                .command(100, guard)
                .unwrap()
                .ends_with("10 20 3030 250 12 18")
        );
        assert!(c.review_label([12, 18]).contains("Hold ≤ 5.00 s"));
        let mut reply = json!({"source":s.inputs[1].as_ref().unwrap().source,
            "id":4,"start":12,"end":18,"until":3030,"at":57,"finish":307,"ready":false});
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_some()
        );
        reply["finish"] = 308.into();
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_none()
        );
        s.next_preview.as_mut().unwrap().at = 106;
        assert!(c.shortcut("a", &s).is_none());
        assert!(Guard::for_action(&s, &action).is_none());
        s.next_preview.as_mut().unwrap().at = 107;
        assert!(c.shortcut("a", &s).is_some());
        s.next_preview.as_mut().unwrap().at = 3030;
        c.bind_keys(Some(&s));
        assert!(c.park_hint().is_none());
        assert_eq!(c.trim(&s), Some([12, 18]));
    }

    #[test]
    fn review_distinguishes_projected_run_from_available_keys() {
        let (mut c, mut s) = session();
        s.latest_mark = Some([10, 20, 3030]);
        c.recipe.mode = Mode::Park;
        c.bind_keys(Some(&s));
        assert_eq!(
            c.review_label([12, 18]),
            "A / B · Cue selection   ·   0.24 s at ½×"
        );
        c.recipe.quarter = true;
        assert!(c.review_label([12, 18]).ends_with("0.48 s at ¼×"));
        s.latest_mark = Some([10, 20, 35]);
        c.bind_keys(Some(&s));
        assert!(c.review_label([12, 18]).starts_with("Cue unavailable"));
    }

    #[test]
    fn roll_window_respects_the_next_booking_without_mistaking_the_cue_for_it() {
        let (mut c, mut s) = session();
        let cue = Parked {
            id: 7,
            source: s.inputs[0].as_ref().unwrap().source.clone(),
            start: 10,
            end: 20,
            until: 3030,
            at: 33,
            finish: 50,
            ready: true,
        };
        s.preview_cue = Some(cue.clone());
        s.next_preview = Some(
            serde_json::from_value(json!({
                "source":cue.source,"start":10,"end":11,"at":33,"finish":50,"speed":"freeze"
            }))
            .unwrap(),
        );
        c.bind_keys(Some(&s));
        assert!(c.change_parked_speed(&s));
        s.inspection.tick = 35;
        s.preview_output = Some(
            serde_json::from_value(json!({
                "latest":{"tick":34,"late":false,"kind":"present","camera":0,"source":10},
                "misses":0,"consecutive_misses":0,"late":0
            }))
            .unwrap(),
        );
        s.next_preview = None;
        assert_eq!(cue.roll_window(&s), ("Roll window 0.24 s".into(), true));
        let (quarter, mut original) = c.shortcut("space", &s).unwrap();
        let following =
            |at: u64| {
                Some(serde_json::from_value(json!({
            "source":cue.source,"start":12,"end":13,"at":at,"finish":at+1,"speed":"normal"
        })).unwrap())
            };
        s.next_preview = following(78);
        assert_eq!(
            cue.roll_window(&s),
            ("Windows ¼× 0.02 s · ½× 0.24 s".into(), true)
        );
        assert!(original.revalidate(Guard::for_action(&s, &quarter).unwrap()));
        assert_eq!(original.expiry, 36);
        s.next_preview = following(58);
        assert_eq!(
            cue.roll_window(&s),
            ("Only ½× · window 0.02 s".into(), true)
        );
        c.bind_keys(Some(&s));
        assert!(!c.has_key("space") && c.recipe.quarter);
        assert!(c.change_parked_speed(&s));
        c.bind_keys(Some(&s));
        assert_eq!(c.shortcut("space", &s).unwrap().1.expiry, 36);
        assert!(!c.change_parked_speed(&s));
        s.next_preview = following(57);
        assert_eq!(cue.roll_window(&s), ("Next shot blocks Roll".into(), true));
        c.bind_keys(Some(&s));
        assert!(!c.has_key("space") && c.has_key("escape"));
    }

    #[test]
    fn parked_speed_is_local_until_a_newly_rendered_roll() {
        let (mut c, mut s) = session();
        let mut cue = Parked {
            id: 7,
            source: s.inputs[0].as_ref().unwrap().source.clone(),
            start: 10,
            end: 20,
            until: 3030,
            at: 33,
            finish: 50,
            ready: false,
        };
        s.preview_cue = Some(cue.clone());
        c.bind_keys(Some(&s));
        assert!(!c.has_key("space"));
        assert!(c.change_parked_speed(&s));
        assert!(c.recipe.quarter && c.rendered.is_empty() && !c.pending);
        assert!(!c.change_parked_speed(&s));
        cue.ready = true;
        s.preview_cue = Some(cue.clone());
        s.inspection.tick = 35;
        s.preview_output = Some(
            serde_json::from_value(json!({
                "latest":{"tick":34,"late":false,"kind":"present","camera":0,"source":10},
                "misses":0,"consecutive_misses":0,"late":0
            }))
            .unwrap(),
        );
        c.bind_keys(Some(&s));
        let (_, play, guard) = c.rendered.iter().find(|(k, _, _)| *k == "space").unwrap();
        assert_eq!(play.running_ticks(), Some(40));
        assert!(
            play.command(100, *guard)
                .unwrap()
                .ends_with("play-cue 7 --quarter")
        );
        assert!(c.change_parked_speed(&s));
        assert!(c.rendered.is_empty() && !c.recipe.quarter);
        c.bind_keys(Some(&s));
        cue.id = 8;
        s.preview_cue = Some(cue);
        assert!(!c.change_parked_speed(&s));
        s.inspection.tick = 47;
        c.bind_keys(Some(&s));
        assert!(!c.change_parked_speed(&s));
    }

    #[test]
    fn roll_requires_published_first_picture_and_matching_non_expired_cue() {
        let (mut c, mut s) = session();
        let source = s.inputs[0].as_ref().unwrap().source.clone();
        let mut parked = Parked {
            id: 5,
            source: source.clone(),
            start: 10,
            end: 20,
            until: 3030,
            at: 33,
            finish: 50,
            ready: true,
        };
        c.menu = Some(Field::Speed);
        s.preview_cue = Some(parked.clone());
        c.observe(Some(&s));
        assert!(
            c.menu.is_none(),
            "a scheduled cue must displace the open recipe menu"
        );
        assert!(c.shortcut("a", &s).is_none());
        assert!(c.shortcut("space", &s).is_none());
        let (cancel, g) = c.shortcut("escape", &s).unwrap();
        assert_eq!(
            cancel.command(100, g).unwrap(),
            "@100 before 50 cancel-cue 5"
        );
        s.inspection.tick = 35;
        assert!(c.shortcut("space", &s).is_none());
        s.preview_output = Some(
            serde_json::from_value(json!({
                "latest":{"tick":34,"late":false,"kind":"present","camera":0,"source":10},
                "misses":0,"consecutive_misses":0,"late":0
            }))
            .unwrap(),
        );
        c.menu = Some(Field::Speed);
        assert!(c.shortcut("space", &s).is_none());
        c.menu = None;
        c.pending = true;
        assert!(c.shortcut("space", &s).is_none());
        c.pending = false;
        let (play, guard) = c.shortcut("space", &s).unwrap();
        assert_eq!(
            play.command(100, guard).unwrap(),
            "@100 before 47 play-cue 5 --half"
        );
        let reply = json!({"source":source,"start":10,"end":20,"at":38,"finish":58,"speed":"half"});
        assert_eq!(
            play.receipt(reply.to_string().as_bytes(), guard).as_deref(),
            Some("Cue 5 · Booked A · ½× · 10–19 at 38 → 58")
        );
        c.bind_keys(Some(&s));
        // The recorder still reports publication, but this remote sample
        // lost its Preview image. Even the previous Roll must fail closed.
        s.preview_output.as_mut().unwrap().proxy_missing = true;
        assert!(!play.available(&s));
        assert!(parked.label(&s).starts_with("Awaiting proxy"));
        c.bind_keys(Some(&s));
        assert!(!c.has_key("space") && c.has_key("escape"));
        s.preview_output.as_mut().unwrap().proxy_missing = false;
        s.programme_output.as_mut().unwrap().proxy_missing = true;
        c.bind_keys(Some(&s));
        assert!(c.has_key("space"));
        parked.id = 6;
        s.preview_cue = Some(parked.clone());
        c.observe(Some(&s));
        assert_eq!(c.rendered.len(), 2);
        assert!(c.rendered.iter().all(|(_, a, _)| !a.available(&s)));
        c.close_menu();
        assert!(c.rendered.is_empty());
        assert!(!play.available(&s) && !cancel.available(&s));
        parked.ready = false;
        s.preview_cue = Some(parked.clone());
        assert!(c.shortcut("space", &s).is_none());
        parked.ready = true;
        s.preview_cue = Some(parked);
        s.inspection.tick = 47;
        assert!(c.shortcut("space", &s).is_none());
        assert!(c.shortcut("escape", &s).is_some());
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct Parked {
    id: u64,
    pub(super) source: String,
    start: u64,
    end: u64,
    until: u64,
    at: u64,
    finish: u64,
    ready: bool,
}

impl Parked {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn identity(&self, s: &Snapshot) -> String {
        format!(
            "cue {} · {} {}",
            self.id,
            s.camera(&self.source),
            crate::operator::pictures(self.start, self.end)
        )
    }

    pub(super) fn roll(&self, quarter: bool) -> Action {
        Action::Transport(Transport::Play {
            cue: self.clone(),
            quarter,
        })
    }

    pub(super) fn mark(&self) -> [u64; 3] {
        [self.start, self.end, self.until]
    }
    pub(crate) fn validate(&self, s: &Snapshot) -> Result<()> {
        ensure!(
            s.inputs[1].is_some()
                && s.camera(&self.source) != "?"
                && self.id > 0
                && self.start < self.end
                && self.end <= s.inspection.tick
                && self.at < self.finish
                && self.finish <= self.until
                && self.finish > s.inspection.tick
                && s.cue_limit
                    .is_some_and(|limit| self.finish - self.at <= limit),
            "invalid parked preview"
        );
        // A matching last publication alone cannot establish that the
        // inspected Preview schedule still owns this exact freeze.
        if self.at <= s.inspection.tick {
            ensure!(
                s.inspection.preview.as_ref().is_some_and(|p| {
                    p.grain.source == self.source
                        && p.grain.source_tick == self.start
                        && (p.grain.delivery == "ready") == self.ready
                        && p.insert.as_ref().is_some_and(|i| {
                            i.speed == "freeze"
                                && i.start == Some(self.start)
                                && i.end == Some(self.start + 1)
                                && i.at == Some(self.at)
                                && i.finish == Some(self.finish)
                        })
                        && p.return_point.as_ref().is_some_and(|r| r.at >= self.finish)
                }) && s.next_preview.as_ref().is_none_or(|q| q.at >= self.finish),
                "parked cue disagrees with active Preview"
            );
        } else {
            // Only the first future insert is visible. A separate shot
            // may finish before the cue during its retrieval lead.
            ensure!(
                s.next_preview.as_ref().is_some_and(|q| {
                    q.finish <= self.at
                        || (q.at == self.at
                            && q.finish == self.finish
                            && q.speed == "freeze"
                            && q.source == self.source
                            && q.start == self.start
                            && q.end == self.start + 1)
                }),
                "parked cue disagrees with queued Preview"
            );
        }
        Ok(())
    }
    fn published(&self, s: &Snapshot) -> bool {
        s.inspection.tick > self.at
            && s.preview_output
                .as_ref()
                .and_then(|r| r.published_input())
                .is_some_and(|(camera, tick)| {
                    tick == self.start
                        && s.inputs
                            .get(camera)
                            .and_then(Option::as_ref)
                            .is_some_and(|input| input.source == self.source)
                })
    }
    pub(super) fn waiting(&self, s: &Snapshot) -> Option<&'static str> {
        if s.inspection.tick < self.at {
            Some("Scheduled")
        } else if !self.ready {
            Some("Not buffered")
        } else if !self.published(s) {
            Some("Awaiting publication")
        } else if s.preview_proxy_missing() {
            // Local metadata-only desks do not request proxy images.
            Some("Awaiting proxy")
        } else {
            None
        }
    }
    pub(super) fn expiring(&self, s: &Snapshot) -> bool {
        s.inspection
            .tick
            .saturating_add(s.instant_lead.unwrap_or_default())
            >= self.finish
    }
    fn roll_deadline(&self, s: &Snapshot, quarter: bool) -> Option<u64> {
        let lead = s.instant_lead?;
        let mut expiry = self.finish.checked_sub(lead)?;
        // While scheduled the cue itself is the next insert. Once active,
        // the moving replacement can outlast the still but must finish no
        // later than the following booking.
        if let Some(q) = &s.next_preview
            && q.at != self.at
        {
            let length = self
                .source_frames()
                .checked_mul(if quarter { 4 } else { 2 })?;
            let span = lead.checked_add(length)?;
            expiry = expiry.min(q.at.checked_sub(span)?.checked_add(1)?);
        }
        Some(expiry)
    }

    /// Remaining recorder admission time, not a promise that a picture or
    /// the link is ready. Both desks can derive it without a proposed speed.
    pub(crate) fn roll_window(&self, s: &Snapshot) -> (String, bool) {
        use crate::operator::seconds;
        let left = |quarter| {
            self.roll_deadline(s, quarter)
                .unwrap_or_default()
                .saturating_sub(s.inspection.tick)
        };
        if s.instant_lead.is_none() || self.expiring(s) {
            return ("Roll unavailable".into(), true);
        }
        if s.inspection.tick < self.at {
            // The queued still can hide a later booking until it starts.
            return ("Roll not booked".into(), false);
        }
        let (half, quarter) = (left(false), left(true));
        match (half, quarter) {
            (0, _) => ("Next shot blocks Roll".into(), true),
            (_, 0) => (format!("Only ½× · window {}", seconds(half)), true),
            _ if quarter < half => (
                format!("Windows ¼× {} · ½× {}", seconds(quarter), seconds(half)),
                quarter <= 100,
            ),
            _ if half <= 100 => (format!("Roll window {}", seconds(half)), true),
            _ => ("Roll not booked".into(), false),
        }
    }
    pub(crate) fn status(&self, s: &Snapshot) -> String {
        let state = if self.expiring(s) {
            "Expiring"
        } else {
            self.waiting(s).unwrap_or("Parked")
        };
        format!("{state} {}", s.camera(&self.source))
    }

    pub(crate) fn range_label(&self) -> String {
        format!("{}–{}", self.start, self.end - 1)
    }

    pub(crate) fn countdown(&self, s: &Snapshot) -> String {
        if s.inspection.tick < self.at {
            return format!(
                "Cue {} in {} · {} hold",
                s.camera(&self.source),
                crate::operator::seconds(self.at - s.inspection.tick),
                crate::operator::seconds(self.finish - self.at)
            );
        }
        format!(
            "{} · {} hold left",
            self.status(s),
            crate::operator::seconds(self.finish - s.inspection.tick)
        )
    }

    pub(crate) fn label(&self, s: &Snapshot) -> String {
        format!("{} · {}", self.countdown(s), self.range_label())
    }

    pub(crate) fn source_frames(&self) -> u64 {
        self.end - self.start
    }

    pub(crate) fn finish(&self) -> u64 {
        self.finish
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Transport {
    Mark([u64; 3]),
    Park {
        source: String,
        mark: [u64; 3],
        selection: Option<[u64; 2]>,
        ticks: u64,
    },
    Play {
        cue: Parked,
        quarter: bool,
    },
    Cancel(Parked),
}

impl Transport {
    pub(super) fn mark(s: &Snapshot, frames: u64) -> Option<Self> {
        s.cue_limit?;
        let tick = s.inspection.tick;
        let end = tick.checked_sub(s.delay)?;
        let t = Self::Mark([end.checked_sub(frames)?, end, tick.checked_add(3000)?]);
        t.available(s).then_some(t)
    }
    pub(super) fn available(&self, s: &Snapshot) -> bool {
        let Some(limit) = s.cue_limit else {
            return false;
        };
        if s.delay == 0 || s.inputs[1].is_none() {
            return false;
        }
        match self {
            Self::Mark([a, b, until]) => {
                !s.preview_occupied()
                    && *a < *b
                    && b - a <= 100
                    && *until > s.inspection.tick
                    && s.inputs.iter().all(|input| {
                        input.as_ref().is_some_and(|i| {
                            i.holds_full_until.is_none()
                                && i.feed_range.is_some_and(|[_, end]| {
                                    end >= *b && end.saturating_sub(i.cue_frames()) <= *a
                                })
                        })
                    })
            }
            Self::Park {
                source,
                mark,
                selection,
                ticks,
            } => {
                s.preview_cue.is_none()
                    && s.has_mark(*mark)
                    && selection
                        .is_none_or(|[a, b]| s.cue_range && mark[0] <= a && a < b && b <= mark[1])
                    && s.camera(source) != "?"
                    && *ticks <= limit
                    && *ticks >= 5
                    && s.inspection
                        .preview
                        .as_ref()
                        .is_none_or(|p| p.return_point.is_none())
            }
            Self::Play { cue, .. } => {
                s.preview_cue.as_ref() == Some(cue) && cue.waiting(s).is_none()
            }
            Self::Cancel(cue) => s
                .preview_cue
                .as_ref()
                .is_some_and(|active| active.id == cue.id),
        }
    }
    pub(super) fn deadline(&self, s: &Snapshot) -> Option<u64> {
        let lead = s.instant_lead?;
        match self {
            // The delayed feed controls leave the desk at the start of
            // the next insert. Bound the in-flight request there too.
            Self::Mark([_, _, until]) => {
                Some(s.next_preview.as_ref().map_or(*until, |q| q.at.min(*until)))
            }
            Self::Park {
                mark: [_, _, until],
                ticks,
                ..
            } => {
                let mut expiry = until.checked_sub(lead.checked_mul(2)?.checked_add(1)?)?;
                if let Some(q) = &s.next_preview
                    && q.at < *until
                {
                    expiry = expiry.min(
                        q.at.checked_sub(*ticks)?
                            .checked_sub(lead)?
                            .checked_add(1)?,
                    );
                }
                Some(expiry)
            }
            Self::Play { cue, quarter } => cue.roll_deadline(s, *quarter),
            Self::Cancel(cue) => Some(cue.finish),
        }
    }
    pub(super) fn running_ticks(&self) -> Option<u64> {
        match self {
            Self::Play { cue, quarter } => cue
                .end
                .checked_sub(cue.start)?
                .checked_mul(if *quarter { 4 } else { 2 }),
            _ => None,
        }
    }
    pub(super) fn body(&self) -> String {
        match self {
            Self::Mark([a, b, u]) => format!("mark-range {a} {b} {u}"),
            Self::Park {
                source,
                mark: [a, b, u],
                selection,
                ticks,
            } => {
                let mut body = format!("cue-preview {source} {a} {b} {u} {ticks}");
                if let Some([start, end]) = selection {
                    body.push_str(&format!(" {start} {end}"));
                }
                body
            }
            Self::Play { cue, quarter } => format!(
                "play-cue {} {}",
                cue.id,
                if *quarter { "--quarter" } else { "--half" }
            ),
            Self::Cancel(cue) => format!("cancel-cue {}", cue.id),
        }
    }
    pub(super) fn receipt(&self, reply: &[u8], guard: Guard) -> Option<String> {
        match self {
            Self::Mark(mark) => {
                #[derive(Deserialize)]
                struct Receipt {
                    cameras: usize,
                    start: u64,
                    end: u64,
                    until: u64,
                }
                let r: Receipt = serde_json::from_slice(reply).ok()?;
                (r.cameras == 2 && r.start < r.end && [r.start, r.end, r.until] == *mark)
                    .then(|| format!("Marked both angles   ·   {} through {}", r.start, r.end - 1))
            }
            Self::Park {
                source,
                mark,
                selection,
                ticks,
            } => {
                let r: Parked = serde_json::from_slice(reply).ok()?;
                let accepted = r.at.checked_sub(guard.lead)?;
                let [a, b] = selection.unwrap_or([mark[0], mark[1]]);
                (r.id > 0
                    && r.source == *source
                    && r.mark() == [a, b, mark[2]]
                    && (guard.tick..guard.expiry).contains(&accepted)
                    && r.finish == r.at.saturating_add(*ticks).min(r.until)
                    && r.finish > r.at)
                    .then(|| {
                        format!(
                            "Cue {} · {} {} scheduled at {}",
                            r.id,
                            guard.camera,
                            crate::operator::pictures(a, b),
                            r.at
                        )
                    })
            }
            Self::Play { cue, quarter } => Action::Cue {
                source: cue.source.clone(),
                range: Range::Mark(cue.mark()),
                playback: if *quarter {
                    Playback::Quarter
                } else {
                    Playback::Half
                },
            }
            .receipt(reply, guard)
            .map(|booking| format!("Cue {} · {booking}", cue.id)),
            Self::Cancel(cue) => {
                let r: Parked = serde_json::from_slice(reply).ok()?;
                (r.id == cue.id
                    && r.source == cue.source
                    && r.mark() == cue.mark()
                    && r.at == cue.at
                    && r.finish == cue.finish)
                    .then(|| format!("Cancelled cue {} · {}", cue.id, guard.camera))
            }
        }
    }
}
