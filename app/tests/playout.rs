//! Real Linux acceptance test. Run with --release -- --ignored --exact playout.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_replay");
const SOURCE: &str = "ed180445-195c-4205-a442-f69c93ab277e";

struct Process(Child);
impl Process {
    fn finish(&mut self, seconds: u64) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < deadline {
            if let Some(exit) = self.0.try_wait()? {
                ensure!(exit.success(), "child failed: {exit}");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(5));
        }
        anyhow::bail!("child timed out")
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(op: &str, session: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.arg(op).arg(session).env_remove("REPLAY_EXPECT_EPOCH");
    cmd
}
fn status(session: &Path) -> Result<Value> {
    let output = command("status", session).output()?;
    ensure!(output.status.success(), "no status");
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn check_metrics(path: &Path, slots: u64) -> Result<()> {
    let output = command("metrics", path).output()?;
    ensure!(output.status.success());
    let m: Value = serde_json::from_slice(&output.stdout)?;
    println!("driver timings {m}");
    ensure!(
        m["errors"] == 0
            && m["peak_inflight"]
                .as_u64()
                .is_some_and(|n| (2..=slots).contains(&n))
    );
    for key in [
        "reads",
        "writes",
        "capture",
        "publish",
        "programme_offset",
        "preview_offset",
    ] {
        let row = &m[key];
        ensure!(row["samples"].as_u64().is_some_and(|n| n >= 100));
        let p50 = row["p50_le_us"].as_u64().context("no median")?;
        let p99 = row["p99_le_us"].as_u64().context("no p99")?;
        let max = row["max_us"].as_u64().context("no maximum")?;
        ensure!(p50 <= p99 && p99 <= max);
        if key.ends_with("_offset") {
            ensure!(max < 20_000)
        }
    }
    Ok(())
}
fn wait_until(session: &Path, tick: u64) -> Result<Value> {
    for _ in 0..250 {
        if let Ok(s) = status(session)
            && s["next"].as_u64().unwrap() >= tick
        {
            return Ok(s);
        }
        thread::sleep(Duration::from_millis(20));
    }
    anyhow::bail!("no progress at tick {tick}")
}
fn start(session: &Path, root: &Path, missing: bool) -> Result<Process> {
    let mut cmd = command("run", session);
    cmd.arg(root)
        .env("REPLAY_FRAMES", "64")
        .env_remove("REPLAY_WITHHOLD");
    if missing {
        cmd.env("REPLAY_WITHHOLD", "11");
    }
    let process = Process(cmd.spawn()?);
    wait_until(session, 0)?;
    Ok(process)
}

fn check_restart_epoch(path: &Path, previous: u64) -> Result<u64> {
    let stale = command("stop", path)
        .env("REPLAY_EXPECT_EPOCH", previous.to_string())
        .output()?;
    ensure!(
        !stale.status.success()
            && String::from_utf8_lossy(&stale.stderr).contains("session epoch mismatch")
    );
    let current = status(path)?["epoch"].as_u64().context("new epoch")?;
    ensure!(current != previous);
    Ok(current)
}

#[test]
#[ignore = "real-time MXL, io_uring and 354 MB on the recording filesystem"]
fn playout() -> Result<()> {
    let session = tempfile::tempdir_in("/dev/shm")?;
    let path = session.path();
    let root = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))?;
    let sentinel = root.path().join("unrelated");
    fs::write(&sentinel, b"keep")?;
    // An arbitrary existing directory must be refused, even if it's private.
    ensure!(
        !command("run", path)
            .arg(root.path())
            .env("REPLAY_FRAMES", "5")
            .stderr(Stdio::null())
            .status()?
            .success()
    );
    fs::remove_dir(path)?;
    let mut crashed = start(path, root.path(), false)?;
    let previous = wait_until(path, 5)?["epoch"]
        .as_u64()
        .context("initial epoch")?;
    crashed.0.kill()?;
    crashed.0.wait()?;
    ensure!(fs::read_dir(root.path())?.count() == 1);
    for (missing, half) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut engine = start(path, root.path(), missing)?;
        let epoch = check_restart_epoch(path, previous)?;
        let mut cmd = command("verify", path);
        cmd.args(["0", if half { "185" } else { "155" }, "0", "30", "110"]);
        if missing {
            cmd.arg("11");
        }
        let mut play = command("play", path);
        play.env("REPLAY_EXPECT_EPOCH", epoch.to_string());
        play.args([SOURCE, "0", "30", "110"]);
        if half {
            cmd.arg("--half");
            play.arg("--half");
        }
        let mut verifier = Process(cmd.spawn()?);
        wait_until(path, 40)?;
        ensure!(play.status()?.success());
        // These frames would have been evicted long before tick 110 without protection.
        ensure!(
            !command("play", path)
                .args([SOURCE, "0", "1", "120"])
                .stderr(Stdio::null())
                .status()?
                .success()
        );
        verifier.finish(6)?;
        let s = status(path)?;
        ensure!(
            s["evicted"].as_u64().unwrap() > 64 && s["stored"].as_u64().unwrap() <= 64,
            "{s}"
        );
        let copies = if half { 2usize } else { 1 };
        let expected_misses = copies * usize::from(missing);
        ensure!(
            s["capture_gaps"] == 0 && s["dropped"] == 0 && s["misses"] == expected_misses,
            "{s}"
        );
        ensure!(command("stop", path).status()?.success());
        engine.finish(3)?;
        check_log(path, copies, missing)?;
        ensure!(!path.join("domain").exists() && !path.join("control").exists());
        ensure!(fs::read(&sentinel)? == b"keep" && fs::read_dir(root.path())?.count() == 1);
    }
    Ok(())
}

fn check_log(path: &Path, copies: usize, missing: bool) -> Result<()> {
    let expected_misses = copies * usize::from(missing);
    let log = fs::read_to_string(path.join("events.jsonl"))?;
    let rows = log
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let misses: Vec<_> = rows.iter().filter(|r| r["kind"] == "miss").collect();
    ensure!(misses.len() == expected_misses);
    for (i, miss) in misses.iter().enumerate() {
        ensure!(miss["source"] == 11 && miss["tick"] == 110 + 11 * copies + i);
        ensure!(
            miss["reason"] == "withheld"
                && miss["offset_us"].as_u64().is_some_and(|us| us < 20_000)
        );
    }
    let reads = rows.iter().filter(|r| r["kind"] == "read").count();
    ensure!(
        reads == 30 - usize::from(missing),
        "expected one read per available grain, saw {reads}"
    );
    let max_late = rows
        .iter()
        .filter(|r| matches!(r["kind"].as_str(), Some("present" | "black" | "miss")))
        .filter_map(|r| r["detail"].as_i64())
        .max()
        .context("no output")?;
    ensure!(max_late == 0, "output committed {max_late} frames late");
    Ok(())
}

fn instant_preview(path: &Path) -> Result<(u64, u64)> {
    let result = command("instant", path)
        .args(["preview", SECOND, "4", "--quarter"])
        .output()?;
    ensure!(result.status.success());
    let clip: Value = serde_json::from_slice(&result.stdout)?;
    let start = clip["start"].as_u64().context("instant start")?;
    let at = clip["at"].as_u64().context("instant at")?;
    ensure!(clip["source"] == SECOND && clip["speed"] == "quarter" && clip["end"] == start + 4);
    ensure!((52..=57).contains(&at) && (at - 11..=at - 7).contains(&start));
    Ok((start, at))
}

#[test]
#[ignore = "two cameras, two MXL outputs, 531 MB on the recording filesystem"]
fn dual() -> Result<()> {
    use replay_mxl::{BYTES, Reader, now};
    let session = tempfile::tempdir_in("/dev/shm")?;
    let path = session.path();
    fs::remove_dir(path)?;
    let root = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))?;
    let mut engine = Process(
        command("run", path)
            .arg(root.path())
            .arg("--dual")
            .env("REPLAY_FRAMES", "96")
            .env_remove("REPLAY_WITHHOLD")
            .spawn()?,
    );
    let initial = wait_until(path, 0)?;
    ensure!(initial["cameras"] == 2);
    let epoch = initial["epoch"].as_u64().unwrap();
    let domain = path.join("domain");
    let mut programme = Reader::new(&domain, "d9589b79-25b9-4182-8f15-48c090c687b4")?;
    let mut preview = Reader::new(&domain, "11bfdf58-df14-41b3-b5ae-568e187186b9")?;
    let mut frame = vec![0; BYTES];
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut instant = None;
    for tick in 0..120 {
        while now() < epoch + tick {
            ensure!(Instant::now() < deadline, "clock stalled");
            thread::sleep(Duration::from_millis(1));
        }
        if tick == 32 {
            book_cut(path)?;
        }
        if tick == 49 {
            instant = Some(instant_preview(path)?);
        }
        if tick == 84 {
            ensure!(
                command("roll", path)
                    .args(["programme", "92", "95"])
                    .status()?
                    .success()
            );
        }
        let expected = match tick {
            80..95 => Some(epoch + tick - 80),
            95..104 => Some((epoch + tick - 80) ^ (1 << 63)),
            104..110 => Some(epoch + tick - 80),
            _ => None,
        };
        programme.read(epoch + tick, &mut frame, 250)?;
        replay_app::fixture::verify(&frame, expected)
            .with_context(|| format!("programme {tick}"))?;
        preview.read(epoch + tick, &mut frame, 250)?;
        let slow = instant
            .and_then(|(start, at)| {
                (at..at + 16)
                    .contains(&tick)
                    .then(|| (epoch + start + (tick - at) / 4) ^ (1 << 63))
            })
            .or_else(|| (80..110).contains(&tick).then(|| epoch + (tick - 80) / 2));
        replay_app::fixture::verify(&frame, slow).with_context(|| format!("preview {tick}"))?;
    }
    drop((programme, preview));
    finish_dual(path, root.path(), &mut engine)
}

fn finish_dual(path: &Path, root: &Path, engine: &mut Process) -> Result<()> {
    let s = status(path)?;
    println!("verified 120 programme and 120 preview frames: {s}");
    ensure!(
        s["misses"] == 0 && s["capture_gaps"] == 0 && s["late_outputs"] == 0 && s["dropped"] == 0,
        "{s}"
    );
    ensure!(s["stored"].as_u64().unwrap() <= 96 && s["evicted"].as_u64().unwrap() >= 140);
    verify_held_footage(path)?;
    ensure!(command("stop", path).status()?.success());
    engine.finish(3)?;
    check_cut_log(path)?;
    ensure!(!path.join("domain").exists() && fs::read_dir(root)?.count() == 0);
    Ok(())
}

fn check_cut_log(path: &Path) -> Result<()> {
    let log = fs::read_to_string(path.join("events.jsonl"))?;
    let rows = log
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    // A0..4 have touching or overlapping windows. Later preview uses need fresh reads.
    let reads = |camera| {
        rows.iter()
            .filter(|r| r["kind"] == "read" && r["camera"] == camera)
            .count()
    };
    ensure!(reads(0usize) == 31 && reads(1usize) == 13);
    ensure!(rows.iter().any(|r| r["kind"] == "roll"
        && r["bus"] == "programme"
        && r["previous_due"] == 92
        && r["due"] == 95));
    Ok(())
}

const SECOND: &str = "508e5b21-824c-4eda-9601-84be40958302";
const HIGHLIGHT: [&str; 4] = [SECOND, "0", "3", "250"];

fn verify_held_footage(path: &Path) -> Result<()> {
    let view = command("available", path).arg(SECOND).output()?;
    let view: Value = serde_json::from_slice(&view.stdout)?;
    ensure!(view["ranges"][0] == serde_json::json!([0, 3]));
    for expected in [serde_json::json!([[0, 3, 250]]), serde_json::json!([])] {
        let rows = command("holds", path).arg(SECOND).output()?;
        ensure!(serde_json::from_slice::<Value>(&rows.stdout)? == expected);
        if !expected.as_array().unwrap().is_empty() {
            ensure!(command("release", path).args(HIGHLIGHT).status()?.success());
        }
    }
    Ok(())
}

fn protect_and_check(path: &Path) -> Result<()> {
    ensure!(command("hold", path).args(HIGHLIGHT).status()?.success());
    let snapshot = command("available", path).args([SECOND, "12"]).output()?;
    ensure!(snapshot.status.success());
    let view: Value = serde_json::from_slice(&snapshot.stdout)?;
    ensure!(
        view["source"] == SECOND
            && view["ranges"][0][0] == 12
            && view["ranges"][0][1].as_u64().unwrap() >= 27
    );
    Ok(())
}

fn book_cut(path: &Path) -> Result<()> {
    protect_and_check(path)?;
    ensure!(
        command("play", path)
            .args([SECOND, "0", "3", "110"])
            .status()?
            .success()
    );
    ensure!(
        command("cancel", path)
            .args(["programme", SECOND, "110"])
            .status()?
            .success()
    );
    // Reserve six output ticks on B, then substitute A at normal speed.
    ensure!(
        command("play", path)
            .args([SECOND, "24", "27", "104", "--half"])
            .status()?
            .success()
    );
    ensure!(
        command("replace", path)
            .args(["programme", SECOND, SOURCE, "24", "30", "104"])
            .status()?
            .success()
    );
    promote_cut(path)?;
    // Reject a one-tick overlap with the start of the sequence.
    ensure!(
        !command("play", path)
            .args([SECOND, "12", "24", "69"])
            .stderr(Stdio::null())
            .status()?
            .success()
    );
    ensure!(
        command("preview", path)
            .args([SOURCE, "0", "15", "80", "--half"])
            .status()?
            .success()
    );
    let result = command("timeline", path).arg("programme").output()?;
    ensure!(result.status.success());
    let clips: Vec<Value> = serde_json::from_slice(&result.stdout)?;
    ensure!(
        clips.len() == 3
            && clips[0]["at"] == 80
            && clips[1]["at"] == 92
            && clips[2]["at"] == 104
            && clips[2]["source"] == SOURCE
            && clips[2]["speed"] == "normal"
    );
    Ok(())
}

fn promote_cut(path: &Path) -> Result<()> {
    ensure!(
        command("sequence", path)
            .args([
                "preview", "140", SOURCE, "0", "12", "normal", SECOND, "12", "24", "normal"
            ])
            .status()?
            .success()
    );
    ensure!(
        command("promote", path)
            .args(["140", "164", "80"])
            .status()?
            .success()
    );
    for (camera, at) in [(SOURCE, "140"), (SECOND, "152")] {
        ensure!(
            command("cancel", path)
                .args(["preview", camera, at])
                .status()?
                .success()
        );
    }
    Ok(())
}

fn route_cameras(path: &Path) -> Result<()> {
    const B: &str = "508e5b21-824c-4eda-9601-84be40958302";
    for args in [
        ["programme", B, "56"],
        ["programme", SOURCE, "33"],
        ["preview", B, "35"],
        ["preview", SOURCE, "70"],
    ] {
        ensure!(command("cut", path).args(args).status()?.success());
    }
    ensure!(
        command("uncut", path)
            .args(["preview", SOURCE, "70"])
            .status()?
            .success()
    );
    ensure!(
        command("move-cut", path)
            .args(["programme", SOURCE, "33", "30"])
            .status()?
            .success()
    );
    let routes = command("routes", path).arg("programme").output()?;
    let view: Value = serde_json::from_slice(&routes.stdout)?;
    ensure!(view["pending"][0]["at"] == 30 && view["pending"][1]["at"] == 56);
    ensure!(command("take", path).status()?.success());
    Ok(())
}

fn insert_highlight(path: &Path, start: u64) -> Result<()> {
    for (op, source, length, speed) in [
        ("play", SOURCE, 6, "--half"),
        ("preview", SECOND, 3, "--quarter"),
    ] {
        ensure!(
            command(op, path)
                .args([
                    source,
                    &start.to_string(),
                    &(start + length).to_string(),
                    "80",
                    speed
                ])
                .status()?
                .success()
        );
    }
    Ok(())
}

fn mark_highlight(path: &Path) -> Result<u64> {
    let result = command("mark", path).args(["6", "100"]).output()?;
    ensure!(result.status.success());
    let h: Value = serde_json::from_slice(&result.stdout)?;
    let start = h["start"].as_u64().context("missing highlight start")?;
    ensure!(h["cameras"] == 2 && h["end"] == start + 6);
    ensure!(
        command("play", path)
            .args([SOURCE, "4", "10", "50", "--half"])
            .status()?
            .success()
    );
    Ok(start)
}

#[test]
#[ignore = "continuous delayed switching, two inputs and outputs, 354–443 MB recording file"]
fn delayed() -> Result<()> {
    let session = tempfile::tempdir_in("/dev/shm")?;
    let path = session.path();
    fs::remove_dir(path)?;
    let root = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))?;
    // Preserve 16 protected slots per camera for the exact same edits as
    // the default run, even with a larger fixed capture partition.
    let writes = std::env::var("REPLAY_WRITE_BUFFERS")
        .unwrap_or_else(|_| "4".into())
        .parse::<usize>()?;
    ensure!((4..=12).contains(&writes));
    let frames = (2 * (12 + 16 + writes)).to_string();
    let plan = command("plan", root.path())
        .args(["--dual", "--delay", "12"])
        .env("REPLAY_FRAMES", &frames)
        .output()?;
    ensure!(plan.status.success());
    let budget: Value = serde_json::from_slice(&plan.stdout)?;
    ensure!(budget["layout"]["protection_per_camera"] == 16);
    let slots = budget["fixed_buffers"]["slots"]
        .as_u64()
        .context("no pool size")?;
    let mut engine = Process(
        command("run", path)
            .arg(root.path())
            .args(["--dual", "--delay", "12"])
            .env("REPLAY_FRAMES", frames)
            .env_remove("REPLAY_WITHHOLD")
            .spawn()?,
    );
    let initial = wait_until(path, 0)?;
    ensure!(initial["delay"] == 12);
    let epoch = initial["epoch"].as_u64().unwrap();
    delayed_pictures(path, epoch)?;
    check_delayed_session(path, slots)?;
    ensure!(command("stop", path).status()?.success());
    engine.finish(3)?;
    let report = command("events", path).arg("--summary").output()?;
    ensure!(report.status.success());
    let summary: Value = serde_json::from_slice(&report.stdout)?;
    for camera in 0..2 {
        let input = &summary["inputs"][camera];
        ensure!(input["queued"] == input["recorded"] && input["write_errors"] == 0);
        let reads = &summary["reads"][camera];
        ensure!(
            reads["queued"].as_u64().context("missing read count")?
                == reads["ready"].as_u64().context("missing ready count")?
                    + reads["discarded"]
                        .as_u64()
                        .context("missing discarded count")?
        );
    }
    Ok(())
}

fn slow_highlight(path: &Path, highlight: u64) -> Result<()> {
    let reply = command("speed", path)
        .args(["programme", SOURCE, "80", "86", "quarter"])
        .output()?;
    ensure!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
    let suffix: Value = serde_json::from_slice(&reply.stdout)?;
    ensure!(
        suffix["start"] == highlight + 3
            && suffix["end"] == highlight + 6
            && suffix["at"] == 86
            && suffix["speed"] == "quarter",
        "{suffix}"
    );
    Ok(())
}

fn recall_preview(path: &Path, epoch: u64, start: u64) -> Result<u64> {
    let result = command("marks", path).output()?;
    ensure!(result.status.success());
    let snapshot: Value = serde_json::from_slice(&result.stdout)?;
    ensure!(snapshot["epoch"] == epoch && snapshot["cameras"] == 2);
    let [mark] = snapshot["marks"]
        .as_array()
        .context("missing marks")?
        .as_slice()
    else {
        anyhow::bail!("expected one highlight: {snapshot}");
    };
    ensure!(mark[0] == start && mark[1] == start + 6);
    let result = command("recall", path)
        .env("REPLAY_EXPECT_EPOCH", epoch.to_string())
        .args(["preview", SOURCE])
        .args([
            mark[0].to_string(),
            mark[1].to_string(),
            mark[2].to_string(),
        ])
        .arg("--half")
        .output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let clip: Value = serde_json::from_slice(&result.stdout)?;
    let at = clip["at"].as_u64().context("missing recall tick")?;
    ensure!(
        (43..50).contains(&at)
            && clip["source"] == SOURCE
            && clip["start"] == start
            && clip["end"] == start + 6
            && clip["finish"] == at + 12
            && clip["speed"] == "half",
        "{clip}"
    );
    Ok(at)
}

fn delayed_pictures(path: &Path, epoch: u64) -> Result<()> {
    use replay_mxl::{BYTES, Reader, now};
    let domain = path.join("domain");
    let mut programme = Reader::new(&domain, "d9589b79-25b9-4182-8f15-48c090c687b4")?;
    let mut preview = Reader::new(&domain, "11bfdf58-df14-41b3-b5ae-568e187186b9")?;
    route_cameras(path)?;
    let mut highlight = 0;
    let mut recall = None;
    let mut preview_end = 92;
    let mut frame = vec![0; BYTES];
    let deadline = Instant::now() + Duration::from_secs(5);
    for tick in 0..100u64 {
        while now() < epoch + tick {
            ensure!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        if tick == 20 {
            highlight = mark_highlight(path)?;
        }
        if tick == 40 {
            recall = Some(recall_preview(path, epoch, highlight)?);
        }
        if tick == 52 {
            ensure!(
                command("trim", path)
                    .args(["programme", SOURCE, "50", "60"])
                    .status()?
                    .success()
            );
        }
        if tick == 65 {
            insert_highlight(path, highlight)?;
        }
        if tick == 81 {
            slow_highlight(path, highlight)?;
        }
        if tick == 84 {
            let reply = command("clear", path).arg("preview").output()?;
            let cleared: Value = serde_json::from_slice(&reply.stdout)?;
            preview_end = cleared["at"].as_u64().context("clear tick")?;
            ensure!(cleared["removed"] == 1 && (84..92).contains(&preview_end));
        }
        let live = tick.checked_sub(12).map(|t| epoch + t);
        let expected = match tick {
            80..86 => Some(epoch + highlight + (tick - 80) / 2),
            86..98 => Some(epoch + highlight + 3 + (tick - 86) / 4),
            12..30 | 60.. => live.map(|t| t ^ (1 << 63)),
            50..60 => Some(epoch + 4 + (tick - 50) / 2),
            _ => live,
        };
        programme.read(epoch + tick, &mut frame, 250)?;
        replay_app::fixture::verify(&frame, expected)
            .with_context(|| format!("programme {tick}"))?;
        preview.read(epoch + tick, &mut frame, 250)?;
        let expected = if let Some(at) = recall.filter(|&at| (at..at + 12).contains(&tick)) {
            Some(epoch + highlight + (tick - at) / 2)
        } else {
            (80..preview_end)
                .contains(&tick)
                .then(|| epoch + highlight + (tick - 80) / 4)
                .or(live)
                .map(|t| if tick >= 35 { t ^ (1 << 63) } else { t })
        };
        replay_app::fixture::verify(&frame, expected).with_context(|| format!("preview {tick}"))?;
    }
    Ok(())
}

fn check_delayed_session(path: &Path, slots: u64) -> Result<()> {
    let metrics = status(path)?;
    println!("verified 200 delayed output ticks {metrics}");
    check_metrics(path, slots)?;
    ensure!(
        metrics["misses"] == 0
            && metrics["late_outputs"] == 0
            && metrics["capture_gaps"] == 0
            && metrics["dropped"] == 0
    );
    Ok(())
}

const EXTERNAL: [&str; 2] = [
    "4e500996-0aef-4420-8644-32ae249685f0",
    "2c3d250b-d2d6-4942-98de-91c901763bc1",
];

fn inspect_external(path: &Path, epoch: u64) -> Result<()> {
    let coverage = command("common", path).output()?;
    let both: Value = serde_json::from_slice(&coverage.stdout)?;
    ensure!(
        both["flows"] == serde_json::json!(EXTERNAL)
            && both["ranges"][0] == serde_json::json!([0, 14])
            && both["ranges"][1][0] == 17,
        "{both}"
    );
    ensure!(
        command("freeze", path)
            .args(["preview", SOURCE, "7", "64", "10"])
            .status()?
            .success()
    );
    let result = command("inspect", path).arg("55").output()?;
    let snapshot: Value = serde_json::from_slice(&result.stdout)?;
    let p = &snapshot["programme"];
    ensure!(
        p["flow"] == EXTERNAL[1] && p["grain"] == epoch + 6 && p["insert"]["speed"] == "half",
        "{snapshot}"
    );
    ensure!(snapshot["preview"]["grain"] == epoch + 47 && snapshot["output_grain"] == epoch + 55);
    Ok(())
}

fn edit_external(path: &Path, epoch: u64, tick: u64) -> Result<()> {
    match tick {
        32 => {
            inspect_external(path, epoch)?;
            ensure!(
                command("mark-range", path)
                    .args(["7", "10", "64"])
                    .status()?
                    .success()
            );
        }
        40 => {
            ensure!(
                command("angle", path)
                    .args(["preview", SOURCE, "64", "70"])
                    .status()?
                    .success()
            );
            ensure!(
                command("roll", path)
                    .args(["preview", "70", "69"])
                    .status()?
                    .success()
            );
        }
        51 => {
            ensure!(
                command("angle", path)
                    .args(["programme", SECOND, "50", "56"])
                    .status()?
                    .success()
            );
        }
        56 => {
            let result = command("pause", path)
                .args(["programme", SOURCE, "56", "58", "8"])
                .output()?;
            ensure!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let still: Value = serde_json::from_slice(&result.stdout)?;
            ensure!(
                still["source"] == SOURCE
                    && still["start"] == 8
                    && still["end"] == 9
                    && still["at"] == 58
                    && still["finish"] == 66
                    && still["speed"] == "freeze",
                "{still}"
            );
        }
        _ => {}
    }
    Ok(())
}

fn external_pictures(epoch: u64, path: &Path, cameras: &mut [replay_mxl::Writer; 2]) -> Result<()> {
    use replay_mxl::{BYTES, Reader, now};
    let domain = path.join("domain");
    let mut outputs = [
        Reader::new(&domain, "d9589b79-25b9-4182-8f15-48c090c687b4")?,
        Reader::new(&domain, "11bfdf58-df14-41b3-b5ae-568e187186b9")?,
    ];
    let mut bytes = vec![0; BYTES];
    let deadline = Instant::now() + Duration::from_secs(5);
    // Deliberately use different markers from the built-in camera fixtures.
    let markers = [1 << 61, 1 << 62];
    for tick in 0..80 {
        while now() < epoch + tick {
            ensure!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        for (i, camera) in cameras.iter_mut().enumerate() {
            if i == 1 && (14..17).contains(&tick) {
                continue;
            }
            replay_app::fixture::generate(&mut bytes, (epoch + tick) ^ markers[i]);
            camera.publish(epoch + tick, &bytes)?;
        }
        if tick == 24 {
            let view = command("available", path).arg(SECOND).output()?;
            let view: Value = serde_json::from_slice(&view.stdout)?;
            ensure!(
                view["flow"] == EXTERNAL[1]
                    && view["ranges"][0] == serde_json::json!([0, 14])
                    && view["ranges"][1][0] == 17,
                "{view}"
            );
            ensure!(
                command("play", path)
                    .args([SECOND, "4", "10", "50", "--half"])
                    .status()?
                    .success()
            );
        }
        edit_external(path, epoch, tick)?;
        for (i, reader) in outputs.iter_mut().enumerate() {
            reader.read(epoch + tick, &mut bytes, 250)?;
            let expected = match (i, tick) {
                (_, 0..8) | (1, 22..25) => None,
                (0, 50..56) => Some((epoch + 4 + (tick - 50) / 2) ^ markers[1]),
                (0, 56..58) | (1, 64..69) => Some((epoch + 7) ^ markers[0]),
                (0, 58..66) => Some((epoch + 8) ^ markers[0]),
                (0, 66..68) => Some((epoch + 9) ^ markers[0]),
                (1, 69..74) => Some((epoch + 7) ^ markers[1]),
                _ => Some((epoch + tick - 8) ^ markers[i]),
            };
            replay_app::fixture::verify(&bytes, expected)
                .with_context(|| format!("external output {i} tick {tick}"))?;
        }
    }
    Ok(())
}

#[test]
#[ignore = "external MXL domain with two independent writers and a 354 MB recording file"]
fn external() -> Result<()> {
    let source = tempfile::tempdir_in("/dev/shm")?;
    let mut cameras = [
        replay_mxl::Writer::new(source.path(), EXTERNAL[0])?,
        replay_mxl::Writer::new(source.path(), EXTERNAL[1])?,
    ];
    let sentinel = source.path().join("unrelated");
    fs::write(&sentinel, b"producer")?;
    let session = tempfile::tempdir_in("/dev/shm")?;
    let path = session.path();
    fs::remove_dir(path)?;
    let root = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))?;
    let mut engine = Process(
        command("run", path)
            .arg(root.path())
            .args(["--dual", "--delay", "8", "--input"])
            .arg(source.path())
            .args(EXTERNAL)
            .args(["--lag", "5"])
            .env("REPLAY_FRAMES", "64")
            .env_remove("REPLAY_WITHHOLD")
            .spawn()?,
    );
    let initial = wait_until(path, 0)?;
    ensure!(initial["capture_lag"] == 5 && initial["input_flows"] == serde_json::json!(EXTERNAL));
    let epoch = initial["epoch"].as_u64().unwrap();
    external_pictures(epoch, path, &mut cameras)?;
    let state = status(path)?;
    println!("verified 160 external output frames {state}");
    let b = &state["input_health"][1];
    ensure!(state["input_health"][0]["input_gaps"] == 0 && b["input_gaps"] == 3);
    ensure!(b["longest_gap"] == 3 && b["last_gap"] == 16 && b["consecutive_gaps"] == 0);
    ensure!(b["disk_gaps"] == 0 && b["write_buffer_gaps"] == 0);
    let output = command("metrics", path).output()?;
    let m: Value = serde_json::from_slice(&output.stdout)?;
    let p = &m["programme"];
    let v = &m["preview"];
    ensure!(
        p["black"] == 8 && p["pictures"][1] == 6 && p["misses"] == 0,
        "{p}"
    );
    ensure!(
        v["black"] == 8 && v["misses"] == 3 && v["reasons"]["not_recorded"] == 3,
        "{v}"
    );
    ensure!(v["longest_miss"] == 3 && v["consecutive_misses"] == 0 && v["pictures"][0] == 5);
    ensure!(
        v["last_miss"]
            == serde_json::json!({"tick":24,"camera":1,"source":16,"reason":"not_recorded","capture_gap":"input"})
    );
    ensure!(
        state["capture_gaps"] == 3
            && state["misses"] == 3
            && state["late_outputs"] == 0
            && state["dropped"] == 0
    );
    ensure!(command("stop", path).status()?.success());
    engine.finish(3)?;
    ensure!(fs::read(&sentinel)? == b"producer" && !path.join("domain").exists());
    let mut bytes = vec![0; replay_mxl::BYTES];
    replay_mxl::Reader::new(source.path(), EXTERNAL[0])?.read(epoch + 79, &mut bytes, 0)?;
    replay_app::fixture::verify(&bytes, Some((epoch + 79) ^ (1 << 61)))?;
    Ok(())
}

#[test]
#[ignore = "opt-in endurance experiment; writes ~276 MB/s, even with bounded retention"]
fn endurance() -> Result<()> {
    use replay_mxl::{BYTES, Reader, now};
    let seconds = std::env::var("REPLAY_SOAK_SECONDS")
        .context("explicit duration required, e.g. REPLAY_SOAK_SECONDS=3600")?
        .parse::<u64>()?;
    ensure!((3..=86400).contains(&seconds));
    let session = tempfile::tempdir_in("/dev/shm")?;
    let path = session.path();
    fs::remove_dir(path)?;
    let root = tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))?;
    let mut engine = start(path, root.path(), false)?;
    let epoch = status(path)?["epoch"].as_u64().unwrap();
    let mut reader = Reader::new(&path.join("domain"), "d9589b79-25b9-4182-8f15-48c090c687b4")?;
    let mut frame = vec![0; BYTES];
    let deadline = Instant::now() + Duration::from_secs(seconds + 5);
    let mut peak = 0;
    // Each second present [5,35) of the previous second starting at tick 2.
    for tick in 0..seconds * 50 {
        let phase = tick % 50;
        while now() < epoch + tick {
            ensure!(Instant::now() < deadline, "production clock stalled");
            thread::sleep(Duration::from_millis(1));
        }
        reader.read(epoch + tick, &mut frame, 250)?;
        let expected = (tick >= 50 && (2..32).contains(&phase)).then_some(epoch + tick - 47);
        replay_app::fixture::verify(&frame, expected).with_context(|| format!("tick {tick}"))?;
        if phase == 40 && tick + 12 < seconds * 50 {
            let clip = [tick - 35, tick - 5, tick + 12].map(|x| x.to_string());
            ensure!(
                command("play", path)
                    .arg(SOURCE)
                    .args(clip)
                    .stdout(Stdio::null())
                    .status()?
                    .success()
            );
        }
        if phase == 49 && (tick / 50 % 60 == 0 || tick + 1 == seconds * 50) {
            let metrics = status(path)?;
            let proc = fs::read_to_string(format!("/proc/{}/status", engine.0.id()))?;
            let rss = proc
                .lines()
                .find(|s| s.starts_with("VmRSS:"))
                .context("missing RSS")?
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u64>()?;
            peak = peak.max(rss);
            println!(
                "seconds={} rss_kib={rss} peak_sample_kib={peak} {metrics}",
                (tick + 1) / 50
            );
            ensure!(peak < 384 * 1024 && metrics["stored"].as_u64().unwrap() <= 64);
            ensure!(
                metrics["misses"] == 0
                    && metrics["capture_gaps"] == 0
                    && metrics["dropped"] == 0
                    && metrics["late_outputs"] == 0
            );
        }
    }
    ensure!(status(path)?["evicted"].as_u64().unwrap() > 0);
    drop(reader);
    ensure!(command("stop", path).status()?.success());
    engine.finish(3)?;
    Ok(())
}
