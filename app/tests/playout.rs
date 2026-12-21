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
    cmd.arg(op).arg(session);
    cmd
}
fn status(session: &Path) -> Result<Value> {
    let output = command("status", session).output()?;
    ensure!(output.status.success(), "no status");
    Ok(serde_json::from_slice(&output.stdout)?)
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
    wait_until(path, 5)?;
    crashed.0.kill()?;
    crashed.0.wait()?;
    ensure!(fs::read_dir(root.path())?.count() == 1);
    for (missing, half) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut engine = start(path, root.path(), missing)?;
        let mut cmd = command("verify", path);
        cmd.args(["0", if half { "185" } else { "155" }, "0", "30", "110"]);
        if missing {
            cmd.arg("11");
        }
        let mut play = command("play", path);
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
        let log = fs::read_to_string(path.join("events.jsonl"))?;
        let rows = log
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()?;
        let misses: Vec<_> = rows.iter().filter(|r| r["kind"] == "miss").collect();
        ensure!(misses.len() == expected_misses);
        for (i, miss) in misses.iter().enumerate() {
            ensure!(miss["source"] == 11 && miss["tick"] == 110 + 11 * copies + i);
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
        ensure!(!path.join("domain").exists() && !path.join("control").exists());
        ensure!(fs::read(&sentinel)? == b"keep" && fs::read_dir(root.path())?.count() == 1);
    }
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
