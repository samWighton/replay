//! Headless rehearsal check. The only requests here are pictures and monitor.
use super::{CONNECT, EXCHANGE, Remote, Snapshot, Transaction, decode, pictures};
use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::Stdio,
    time::Instant,
};

fn picture_evidence(s: &Snapshot) -> Vec<String> {
    let mut lines = Vec::new();
    for (bus, report) in [
        ("Programme", &s.programme_output),
        ("Preview", &s.preview_output),
    ] {
        if let Some(report) = report {
            let prefix = if report.on_time_picture() {
                ""
            } else {
                "WARN "
            };
            lines.push(format!("{prefix}{bus}: {}", report.label()));
        }
    }
    if s.inputs[1].is_some() && s.delay > 0 {
        lines.push(match s.matched_source_tick() {
            Some(tick) => format!("Review: matched A/B at source tick {tick}"),
            None => "WARN review: no matched A/B pair in this sample; check delayed feed routing and inserts".into(),
        });
    }
    if let Some(cue) = &s.preview_cue {
        lines.push(format!(
            "Picture sample: cue {} · {} · {}",
            cue.id(),
            cue.label(s),
            cue.roll_window(s).0
        ));
    }
    lines
}

// The control sample is later than the pictures and carries no images.
// Describe its schedule without implying a proxy was decoded for it.
fn handoff(picture: Option<&Snapshot>, control: &Snapshot) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(picture) = picture {
        let before = picture.preview_cue.as_ref().map(|c| c.id());
        let after = control.preview_cue.as_ref().map(|c| c.id());
        if before != after {
            let label =
                |id: Option<u64>| id.map_or_else(|| "no cue".to_owned(), |id| format!("cue {id}"));
            lines.push(format!(
                "WARN Preview changed between samples: {} → {}. Check fresh pictures.",
                label(before),
                label(after)
            ));
        }
    }
    if let Some([a, b, until]) = control.latest_mark {
        let count = control.shared_marks.as_ref().map_or_else(
            || "full list unavailable".into(),
            |m| format!("{} confirmed", m.len()),
        );
        lines.push(format!(
            "Shared marks: {count} · latest [{a}, {b}) protected until tick {until}"
        ));
    }
    if let Some(q) = &control.next_preview {
        lines.push(format!(
            "Next Preview booking: {} {} · ticks [{}, {})",
            control.camera(&q.source),
            q.speed,
            q.at,
            q.finish
        ));
    }
    lines
}

fn mark_evidence(s: &Snapshot) -> String {
    if let Some(cue) = &s.preview_cue {
        return format!(
            "Preview occupied: {} · hold ends at tick {}",
            cue.identity(s),
            cue.finish()
        );
    }
    if let Some(ret) = s
        .inspection
        .preview
        .as_ref()
        .and_then(|p| p.return_point.as_ref())
    {
        let destination = ret
            .source
            .as_ref()
            .map_or("black", |source| s.camera(source));
        return format!(
            "Preview occupied: OUT at tick {} → {destination}. Wait for return before marking.",
            ret.at
        );
    }
    if let Some(reason) = s.hold_shortfall() {
        return format!("WARN Mark unavailable: {reason}");
    }
    let lengths = s.mark_lengths();
    if lengths.is_empty() {
        return "WARN Mark unavailable: check delayed history and protection on both cameras"
            .into();
    }
    format!(
        "Mark lengths at tick {} (frames): {}",
        s.inspection.tick,
        lengths
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn advice(stderr: &str) -> &'static str {
    let text = stderr.to_ascii_lowercase();
    if text.contains("host key verification") || text.contains("host identification has changed") {
        "SSH host key: verify the recorder identity with the venue engineer"
    } else if (text.contains("permission denied (") && !text.contains("(os error"))
        || text.contains("authentication failed")
    {
        "SSH authentication: check the login name and BatchMode identity"
    } else if text.contains("could not resolve hostname") || text.contains("connect to host") {
        "SSH connection: check the host alias, network and port"
    } else if text.contains("command not found")
        || text.contains("not found")
        || text.contains("bash:") && text.contains("no such file")
    {
        "Remote executable: check REPLAY_REMOTE_BIN on the desk"
    } else if text.contains("usage:") || text.contains("unknown command") {
        "Bridge unavailable: check the server version and build with --features bridge"
    } else if text.contains("session epoch mismatch") {
        "Recorder session changed: verify the intended epoch and the remote account's REPLAY_EXPECT_EPOCH"
    } else if text.contains("no such file or directory (os error 2)") {
        "Session unavailable: check the recorder is running and copy the current session path"
    } else if text.contains("no such file")
        || text.contains("permission denied")
        || text.contains("connection refused")
    {
        "Recorder access: check the session path, socket and account permissions"
    } else {
        "Bridge exchange: check SSH, clean shell stdout and matching protocol versions"
    }
}

impl Remote {
    fn probe(&self, preview: bool, expected: Option<u64>) -> Result<Snapshot> {
        let mode = if preview { "preview" } else { "pictures" };
        let (mut errors, peer) = UnixStream::pair()?;
        errors.set_nonblocking(true)?;
        let mut start = Instant::now();
        let mut end = start + CONNECT;
        let link = self.open_with_stderr(mode, Stdio::from(OwnedFd::from(peer)))?;
        let result = (|| -> Result<Snapshot> {
            let mut first: Option<Snapshot> = None;
            let mut progress = super::Progress::new(true, super::PICTURE_INTERVAL);
            for attempt in 0..4 {
                if attempt > 0 {
                    std::thread::sleep(super::PICTURE_INTERVAL.saturating_sub(start.elapsed()));
                    start = Instant::now();
                    end = start + EXCHANGE;
                }
                let mut tx = Transaction {
                    stream: &link.stream,
                    end,
                    now: &Instant::now,
                };
                tx.write_all(if preview { b"monitor\n" } else { b"pictures\n" })?;
                let packet = tx.reply()?;
                if preview {
                    ensure!(
                        packet.images.iter().all(Vec::is_empty),
                        "unexpected preview payload"
                    );
                    let s = decode(&packet.report).context("invalid preview monitor")?;
                    s.check_epoch(expected)?;
                    return Ok(s);
                }
                let s = pictures(packet).context("invalid picture packet")?;
                s.check_epoch(expected)?;
                ensure!(
                    progress.observe_sample(&s, start),
                    "{}",
                    progress.diagnostic()
                );
                let i = &s.inspection;
                let Some(baseline) = first.as_ref() else {
                    first = Some(s);
                    continue;
                };
                baseline.check_run(&s)?;
                let epoch = baseline.inspection.epoch;
                let tick = baseline.inspection.tick;
                if !progress.stale() {
                    println!("Clock: epoch {epoch}, tick {tick} → {}", i.tick);
                    ensure!(
                        s.programme_output
                            .as_ref()
                            .is_some_and(|r| r.proxy.is_some()),
                        "programme proxy unavailable at tick {}",
                        i.tick - 1
                    );
                    if s.inputs[1].is_some() {
                        ensure!(
                            s.preview_output.as_ref().is_some_and(|r| r.proxy.is_some()),
                            "preview proxy unavailable at tick {}",
                            i.tick - 1
                        );
                    }
                    return Ok(s);
                }
            }
            if progress.expired() {
                anyhow::bail!("{}", progress.diagnostic());
            }
            let first = first.map(|s| (s.inspection.epoch, s.inspection.tick));
            anyhow::bail!(
                "no confirmed fresh clock advance in four samples ({first:?}); verify the recorder clock"
            )
        })();
        if result.is_err() {
            let mut buf = [0; 4096];
            let n = errors.read(&mut buf).unwrap_or(0);
            if n > 0 {
                let stderr = String::from_utf8_lossy(&buf[..n]);
                let detail: String = stderr
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(200)
                    .collect();
                return result.context(format!("{}: {detail}", advice(&stderr)));
            }
        }
        result
    }

    pub(crate) fn check(&self, preview: bool, expected: Option<u64>) -> Result<()> {
        println!(
            "Host: {}\nExecutable: {}\nSession: {}",
            self.host, self.binary, self.session
        );
        let pictures = self.probe(false, expected);
        match &pictures {
            Ok(s) => {
                println!(
                    "PASS pictures: {} camera(s), decoded returns",
                    s.inputs.iter().flatten().count()
                );
                for line in picture_evidence(s) {
                    println!("{line}");
                }
            }
            Err(e) => println!("FAIL pictures: {e:#}"),
        }
        if preview {
            let control = self.probe(true, expected).and_then(|s| {
                if let Ok(p) = &pictures {
                    p.check_control(&s, p.inspection.tick)?;
                }
                ensure!(
                    s.inputs[1].is_some() && s.delay > 0 && s.instant_lead.is_some(),
                    "preview editing requires a delayed dual session"
                );
                println!(
                    "PASS preview monitor: epoch {}, tick {} (read only)",
                    s.inspection.epoch, s.inspection.tick
                );
                if s.cue_limit.is_none() || s.preview_revision.is_none() || !s.cue_range {
                    println!("WARN reduced preview controls: check server version");
                }
                if s.cue_limit.is_some() {
                    for line in handoff(pictures.as_ref().ok(), &s) {
                        println!("{line}");
                    }
                    println!("{}", mark_evidence(&s));
                }
                Ok(())
            });
            if let Err(e) = control {
                println!("FAIL preview monitor: {e:#}");
                anyhow::bail!("remote check failed");
            }
        }
        ensure!(pictures.is_ok(), "remote check failed");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handoff_reports_replaced_cues_without_assuming_why_they_changed() {
        let sample = || decode(include_bytes!("../../monitor-example.json")).unwrap();
        let cue = |id| {
            serde_json::from_value(serde_json::json!({
                "id":id,"source":sample().inputs[0].as_ref().unwrap().source,"start":2,"end":4,
                "at":10,"finish":14,"ready":false,"until":100
            }))
            .unwrap()
        };
        let mut picture = sample();
        let mut control = sample();
        assert!(mark_evidence(&control).contains("OUT at tick 14 → B"));
        picture.preview_cue = Some(cue(5));
        control.preview_cue = Some(cue(6));
        control.latest_mark = Some([2, 4, 100]);
        control.shared_marks = None;
        let lines = handoff(Some(&picture), &control);
        assert!(lines[0].contains("cue 5 → cue 6"));
        assert!(lines[1].contains("full list unavailable"));
        assert!(mark_evidence(&control).contains("hold ends at tick 14"));
        control.preview_cue = None;
        assert!(handoff(Some(&picture), &control)[0].contains("cue 5 → no cue"));
        assert_eq!(handoff(None, &control).len(), 1);
    }
    #[test]
    fn a_decoded_black_substitution_is_not_a_review_pair() {
        let s = decode(include_bytes!("../../monitor-example.json")).unwrap();
        let lines = picture_evidence(&s);
        assert!(lines[0].contains("A source tick 3"));
        assert!(lines[1].starts_with("WARN Preview:") && lines[1].contains("black substitution"));
        assert!(lines[2].contains("no matched A/B"));
    }

    #[test]
    fn rehearsal_lengths_follow_the_weaker_camera_and_current_insert() {
        let mut s = decode(include_bytes!("../../monitor-example.json")).unwrap();
        s.inspection.tick = 120;
        s.delay = 20;
        s.cue_limit = Some(1500);
        for input in s.inputs.iter_mut().flatten() {
            input.feed_range = Some([0, 100]);
            input.protectable_feed_frames = Some(100);
        }
        assert!(mark_evidence(&s).contains("occupied"));
        s.inspection.preview = None;
        assert_eq!(s.mark_lengths(), [10, 25, 50, 100]);
        s.inputs[1].as_mut().unwrap().protectable_feed_frames = Some(49);
        assert_eq!(s.mark_lengths(), [10, 25]);
        s.inputs[0].as_mut().unwrap().holds_full_until = Some(145);
        assert!(mark_evidence(&s).contains("A holds full · expiry in 0.50 s"));
        s.inputs[0].as_mut().unwrap().holds_full_until = None;
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(9);
        assert!(mark_evidence(&s).contains("unavailable"));
    }
    #[test]
    fn same_path_new_epoch_requires_an_explicit_pin_change() {
        let mut s = decode(include_bytes!("../../monitor-example.json")).unwrap();
        let pin = Some(s.inspection.epoch);
        s.check_epoch(pin).unwrap();
        s.inspection.epoch += 1;
        assert!(
            s.check_epoch(pin)
                .unwrap_err()
                .to_string()
                .contains("restart the desk")
        );
        s.check_epoch(None).unwrap();
    }
    #[test]
    fn auth_and_session_failures_have_different_recovery_paths() {
        assert!(advice("user@host: Permission denied (publickey).").contains("authentication"));
        assert!(advice("Error: Permission denied (os error 13)").contains("Recorder access"));
        assert!(advice("Host key verification failed.").contains("host key"));
        assert!(
            advice("bash: line 1: bin/replay: No such file or directory").contains("executable")
        );
        assert!(advice("Error: usage: replay run").contains("--features bridge"));
    }
}
