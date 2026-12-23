use anyhow::{Result, ensure};
use std::{fs, path::Path, process::Command};

fn plan(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_replay"));
    cmd.arg("plan")
        .arg(root)
        .env("REPLAY_FRAMES", "160")
        .env("REPLAY_CAP_BYTES", "884736000")
        .env("REPLAY_RESERVE_BYTES", "20000000000");
    cmd
}

#[test]
fn preview_budget_without_creating_or_locking_recording_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let lock = fs::File::open(root)?;
    lock.try_lock()?;
    let result = plan(root).args(["--dual", "--delay", "25"]).output()?;
    let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    let layout = &report["layout"];
    let available = report["available_bytes"].as_u64().unwrap();
    let limit = layout["file_size_soft_bytes"].as_u64().unwrap_or(u64::MAX);
    let pairs = (available.saturating_sub(20_000_000_000).min(limit) / 11_059_200).min(80);
    assert_eq!(
        report["frame_range"],
        serde_json::json!((pairs >= 29).then_some([58, pairs * 2]))
    );
    let shm = &report["shared_memory"];
    let required = 512 * 1024 * 1024u64;
    assert_eq!(shm["required_bytes"], required);
    assert_eq!(
        shm["shortfall_bytes"],
        required.saturating_sub(shm["available_bytes"].as_u64().unwrap())
    );
    ensure!(
        layout["recording_bytes"] == 884_736_000u64
            && layout["required_bytes"] == 20_884_736_000u64
    );
    ensure!(layout["frames_per_camera"] == 80 && layout["protection_per_camera"] == 51);
    let available = report["available_bytes"].as_u64().unwrap();
    ensure!(report["shortfall_bytes"] == 20_884_736_000u64.saturating_sub(available));
    ensure!(result.status.success() == (available >= 20_884_736_000 && limit >= 884_736_000));
    let missing = root.join("not-created");
    ensure!(!plan(&missing).output()?.status.success());
    ensure!(fs::read_dir(root)?.next().is_none());
    Ok(())
}

#[test]
fn publication_offset_reduces_disk_reservation_not_output_delay() -> Result<()> {
    let root = tempfile::tempdir()?;
    let probe = |delay: &str| {
        plan(root.path())
            .env("REPLAY_WRITE_BUFFERS", "12")
            .env("REPLAY_FEED_TICKS", "6")
            .args([
                "--dual", "--delay", delay, "--offset", "1450", "--lag", "1451",
            ])
            .output()
    };
    let output = probe("1500")?;
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["layout"]["delay"], 1500);
    assert_eq!(report["layout"]["protection_per_camera"], 18);
    assert_eq!(report["timing"]["feed_reservation_per_camera"], 50);
    assert_eq!(
        report["timing"]["delay_range"],
        serde_json::json!([1456, 1518])
    );
    if report["shortfall_bytes"] == 0 && report["file_size_shortfall_bytes"] == 0 {
        assert_eq!(report["frame_range"], serde_json::json!([124, 160]));
    }
    for delay in ["1455", "1519"] {
        let result = probe(delay)?;
        assert!(!result.status.success() && result.stdout.is_empty());
    }
    Ok(())
}

#[test]
fn plans_external_history_and_inclusive_delay_bounds_without_a_producer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let timing = |args: &[&str]| -> Result<serde_json::Value> {
        let result = plan(dir.path()).args(args).output()?;
        let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        Ok(report["timing"].clone())
    };
    for delay in ["5", "76"] {
        assert_eq!(
            timing(&["--dual", "--delay", delay, "--lag", "3"])?,
            serde_json::json!({"capture_lag":3,"minimum_history":5,"delay_range":[5,76]})
        );
    }
    assert_eq!(
        timing(&["--dual"])?,
        serde_json::json!({
            "capture_lag":0,"minimum_history":null,"delay_range":[2,76]
        })
    );
    assert_eq!(
        timing(&["--lag", "1"])?,
        serde_json::json!({
            "capture_lag":1,"minimum_history":3,"delay_range":null
        })
    );
    assert!(timing(&["--dual", "--lag", "75"])?["delay_range"].is_null());
    for args in [
        &["--dual", "--delay", "4", "--lag", "3"][..],
        &["--lag", "0"],
        &["--lag", "1801"],
        &["--lag"],
        &["--lag", "1", "--lag", "2"],
    ] {
        let result = plan(dir.path()).args(args).output()?;
        ensure!(
            !result.status.success() && result.stdout.is_empty(),
            "{args:?}"
        );
    }
    ensure!(fs::read_dir(dir.path())?.next().is_none());
    Ok(())
}

#[test]
fn file_limit_is_checked_before_session_creation_and_separate_from_free_space() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let session = tempfile::tempdir_in("/dev/shm")?;
    fs::remove_dir(session.path())?;
    let limited = |bytes: u64| {
        let mut command = Command::new("prlimit");
        command
            .arg(format!("--fsize={bytes}:{bytes}"))
            .arg("--")
            .arg(env!("CARGO_BIN_EXE_replay"))
            .env("REPLAY_FRAMES", "10")
            .env("REPLAY_CAP_BYTES", "55296000")
            .env("REPLAY_RESERVE_BYTES", "20000000000");
        command
    };
    for deficit in [0, 1] {
        let result = limited(55_296_000 - deficit)
            .arg("plan")
            .arg(dir.path())
            .arg("--dual")
            .output()?;
        let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(
            report["layout"]["file_size_soft_bytes"],
            55_296_000 - deficit
        );
        assert_eq!(report["file_size_shortfall_bytes"], deficit);
        assert_eq!(
            result.status.success(),
            deficit == 0 && report["shortfall_bytes"] == 0
        );
        if deficit != 0 {
            assert!(report["frame_range"].is_null());
        }
    }
    let root = dir.path().join("recordings");
    let rejected = limited(55_295_999)
        .arg("run")
        .arg(session.path())
        .arg(&root)
        .arg("--dual")
        .output()?;
    ensure!(rejected.status.code().is_some() && !rejected.status.success());
    ensure!(String::from_utf8_lossy(&rejected.stderr).contains("RLIMIT_FSIZE"));
    ensure!(!root.try_exists()? && !session.path().try_exists()?);
    Ok(())
}

#[test]
fn reports_fixed_pool_independently_of_recording_capacity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let limit = rustix::process::getrlimit(rustix::process::Resource::Memlock).current;
    for (args, slots) in [(&[][..], 12u64), (&["--dual"][..], 24)] {
        let result = plan(dir.path()).args(args).output()?;
        let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        let buffers = &report["fixed_buffers"];
        let bytes = slots * 5_529_600;
        assert_eq!(buffers["slots"], slots);
        assert_eq!(buffers["pool_bytes"], bytes);
        assert_eq!(buffers["memlock_soft_bytes"], serde_json::json!(limit));
        assert_eq!(
            buffers["memlock_shortfall_bytes"],
            bytes.saturating_sub(limit.unwrap_or(u64::MAX))
        );
        assert_eq!(
            result.status.success(),
            report["shortfall_bytes"] == 0 && report["file_size_shortfall_bytes"] == 0
        );
    }
    Ok(())
}

#[test]
fn refuses_invalid_layouts_and_insufficient_reserve_without_allocating() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for (key, value) in [
        ("REPLAY_FRAMES", "159"),
        ("REPLAY_FRAMES", "0"),
        ("REPLAY_CAP_BYTES", "884735999"),
        ("REPLAY_RESERVE_BYTES", "0"),
        ("REPLAY_RESERVE_BYTES", "18446744073709551615"),
    ] {
        let result = plan(root).arg("--dual").env(key, value).output()?;
        ensure!(
            !result.status.success() && result.stdout.is_empty(),
            "{key}={value}"
        );
    }
    ensure!(
        !plan(root)
            .args(["--dual", "--delay", "77"])
            .output()?
            .status
            .success()
    );
    let short = plan(root)
        .env("REPLAY_RESERVE_BYTES", "9000000000000000000")
        .output()?;
    let report: serde_json::Value = serde_json::from_slice(&short.stdout)?;
    ensure!(!short.status.success() && report["shortfall_bytes"].as_u64().unwrap() > 0);
    assert_eq!(report.get("frame_range"), Some(&serde_json::Value::Null));
    ensure!(fs::read_dir(root)?.next().is_none());
    Ok(())
}
