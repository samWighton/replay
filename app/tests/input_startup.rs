//! Rejected external inputs must release the replay session without taking ownership of the source.
use anyhow::{Result, ensure};
use replay_mxl::{BYTES, FlowId, Reader, Writer};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

const A: &str = "bcb14d25-01ed-4522-bb9a-e3b3f4367501";
const B: &str = "53b880cf-0380-4772-8fb7-ba3e8b1c09a4";
const OPTIONS: &str = r#"{"urn:x-mxl:option:history_duration/v1.0":60000000}"#;

#[test]
fn probe_grade_reports_parent_and_process_without_reading_media() -> Result<()> {
    let dir = tempfile::tempdir_in("/dev/shm")?;
    fs::write(dir.path().join("options.json"), OPTIONS)?;
    let parent = FlowId::parse(A)?;
    assert!(Writer::graded(dir.path(), parent, parent, "demo").is_err());
    let _writer = Writer::graded(dir.path(), FlowId::parse(B)?, parent, "demo")?;
    let c = "53b880cf-0380-4772-8fb7-ba3e8b1c09a5";
    let profile = replay_processing::clf::PROFILE65;
    let _graded = Writer::graded_with_tags(
        dir.path(),
        FlowId::parse(c)?,
        FlowId::parse(B)?,
        "highlight",
        Some(profile),
        Some("sdiClip"),
    )?;
    let probe = Command::new(env!("CARGO_BIN_EXE_replay"))
        .arg("inputs")
        .arg(dir.path())
        .arg(B)
        .arg(c)
        .output()?;
    ensure!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let data: serde_json::Value = serde_json::from_slice(&probe.stdout)?;
    assert_eq!(
        data["grades"],
        serde_json::json!([{"flow":B,"parents":[A],"process_list":"demo"},
            {"flow":c,"parents":[B],"process_list":"highlight","profile":profile,"clipping":"sdiClip"}])
    );
    Ok(())
}

#[test]
fn offset_requires_every_producer_and_preserves_history_limit() -> Result<()> {
    let dir = tempfile::tempdir_in("/dev/shm")?;
    let domain = dir.path();
    fs::write(domain.join("options.json"), OPTIONS)?;
    let _a = replay_mxl::ProxyPair::new(
        replay_app::SOURCE,
        A,
        "dc046630-66f1-4c73-bf81-ab345a5bb740",
    )?
    .delayed_writer(domain, 450)?;
    let _b = Writer::new(domain, B)?;
    let probe = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_replay"))
            .arg("inputs")
            .arg(domain)
            .args(args)
            .output()
    };
    let ok = probe(&[A, "--offset", "450", "--lag", "451"])?;
    ensure!(ok.status.success());
    let result: serde_json::Value = serde_json::from_slice(&ok.stdout)?;
    assert_eq!(result["maximum_lag"], 451);
    assert_eq!(
        result["input_sources"],
        serde_json::json!([replay_app::SOURCE])
    );
    assert_eq!(result["sampling_slack"], 1);
    for args in [
        &[A, "--lag", "1"][..],
        &[A, "--offset", "450", "--lag", "452"],
        &[A, B, "--offset", "450", "--lag", "451"],
    ] {
        let rejected = probe(args)?;
        ensure!(!rejected.status.success() && rejected.stdout.is_empty());
    }
    Ok(())
}

#[test]
fn paired_probe_rejects_swaps_and_reports_both_idle_windows() -> Result<()> {
    let dir = tempfile::tempdir_in("/dev/shm")?;
    let domain = dir.path();
    fs::write(domain.join("options.json"), OPTIONS)?;
    let pa = "dc046630-66f1-4c73-bf81-ab345a5bb740";
    let pb = "dc046630-66f1-4c73-bf81-ab345a5bb741";
    let a = replay_mxl::ProxyPair::new(replay_app::SOURCE, A, pa)?;
    let b = replay_mxl::ProxyPair::new("dc046630-66f1-4c73-bf81-ab345a5bb742", B, pb)?;
    let _production = [a.delayed_writer(domain, 4)?, b.delayed_writer(domain, 4)?];
    let _small = [
        replay_mxl::ProxyWriter::new(domain, a)?,
        replay_mxl::ProxyWriter::new(domain, b)?,
    ];
    let probe = |ids: [&str; 2]| {
        Command::new(env!("CARGO_BIN_EXE_replay"))
            .arg("inputs")
            .arg(domain)
            .args([A, B, "--offset", "4", "--lag", "5", "--proxies"])
            .args(ids)
            .args(["--sample", "2"])
            .output()
    };
    let swapped = probe([pb, pa])?;
    ensure!(!swapped.status.success() && swapped.stdout.is_empty());
    let idle = probe([pa, pb])?;
    ensure!(!idle.status.success());
    let data: serde_json::Value = serde_json::from_slice(&idle.stdout)?;
    assert_eq!(data["proxy_flows"], serde_json::json!([pa, pb]));
    let sample = &data["sample"];
    assert_eq!(
        sample["first_probe_tick"],
        sample["first_grain"].as_u64().unwrap() + 1
    );
    for group in ["angles", "proxies"] {
        for i in 0..2 {
            assert_eq!(sample[group][i]["unavailable"], serde_json::json!([0, 1]));
        }
    }
    Ok(())
}

#[test]
fn probe_idle_external_flows_without_starting_a_session() -> Result<()> {
    let dir = tempfile::tempdir_in("/dev/shm")?;
    let domain = dir.path();
    fs::write(domain.join("options.json"), OPTIONS)?;
    let _a = Writer::new(domain, A)?;
    let probe = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_replay"))
            .arg("inputs")
            .arg(domain)
            .args(args)
            .output()
    };
    let single = probe(&[A])?;
    ensure!(single.status.success());
    let data: serde_json::Value = serde_json::from_slice(&single.stdout)?;
    assert_eq!(data["history"], serde_json::json!([3]));
    assert!(data["minimum_delay"].is_null());
    for args in [
        &[A, B][..],
        &[A, A],
        &[A, "--lag", "2"],
        &[A, "--lag", "0"],
        &[A, "--sample", "0"],
        &[A, "--sample", "1501"],
    ] {
        let result = probe(args)?;
        ensure!(!result.status.success() && result.stdout.is_empty());
    }
    assert!(!domain.join(format!("{B}.mxl-flow")).try_exists()?);
    let _b = Writer::new(domain, B)?;
    let pair = probe(&[B, A, "--lag", "1"])?;
    ensure!(pair.status.success());
    let data: serde_json::Value = serde_json::from_slice(&pair.stdout)?;
    assert_eq!(
        data,
        serde_json::json!({
            "input_flows":[B,A], "history":[3,3], "capture_lag":1,
            "maximum_lag":1, "minimum_delay":3
        })
    );
    let sampled = probe(&[B, A, "--lag", "1", "--sample", "3"])?;
    ensure!(!sampled.status.success());
    let data: serde_json::Value = serde_json::from_slice(&sampled.stdout)?;
    assert_eq!(data["sample"]["clean"], false);
    for i in 0..2 {
        let angle = &data["sample"]["angles"][i];
        assert_eq!(angle["unavailable"], serde_json::json!([0, 1, 2]));
        assert_eq!(angle["seen_one_tick_later"], serde_json::json!([]));
    }
    assert!(!domain.join(".replay-session-v1").try_exists()?);
    assert!(!domain.join("control").try_exists()?);
    Ok(())
}

#[test]
fn refuses_external_inputs_before_capture() -> Result<()> {
    let mut private = tempfile::Builder::new();
    private.permissions(fs::Permissions::from_mode(0o700));
    let producer = private.tempdir_in("/dev/shm")?;
    let session = private.tempdir_in("/dev/shm")?;
    let parent = private.tempdir()?;
    let root = parent.path().join("must-not-be-created");
    let previous = session.path().join("domain");
    fs::create_dir(&previous)?;
    let sentinel = previous.join("previous-grain");
    fs::write(&sentinel, b"untouched")?;
    let marker = session.path().join(".replay-session-v1");
    fs::File::create_new(&marker)?;
    let logs = ["events.jsonl", "events.jsonl.1"].map(|name| session.path().join(name));
    for (i, path) in logs.iter().enumerate() {
        fs::write(path, format!("prior segment {i}"))?;
    }

    let domain = producer.path();
    let options = domain.join("options.json");
    fs::write(&options, OPTIONS)?;
    let _idle_writer = Writer::new(domain, A)?;
    let definition = domain.join(format!("{A}.mxl-flow/flow_def.json"));
    let original = fs::read(&definition)?;
    assert_eq!(Reader::new(domain, A)?.history(), 3);

    // The default one-tick lag fits A, so startup reaches the missing B.
    // At the history boundary it must stop at A.
    for (lag, expected) in [
        (
            &[][..],
            format!("open MXL flow {B} in {}", domain.display()),
        ),
        (
            &["--lag", "2"][..],
            format!("capture lag must leave two slots in the 3-Grain history of {A}"),
        ),
    ] {
        let output = Command::new("timeout")
            .args(["--signal=KILL", "10s", env!("CARGO_BIN_EXE_replay"), "run"])
            .arg(session.path())
            .arg(&root)
            .args(["--dual", "--input"])
            .arg(domain)
            .args([A, B])
            .args(lag)
            .env("REPLAY_FRAMES", "10")
            .env("REPLAY_CAP_BYTES", (10 * BYTES).to_string())
            .env("REPLAY_RESERVE_BYTES", "20000000000")
            // Parsed after input validation but before capture. Fail closed
            // even if both input checks regress, independently of the watchdog.
            .env("REPLAY_WITHHOLD", "invalid")
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(
            output.status.code() == Some(1) && stderr.contains(&expected),
            "expected {expected}, got {}: {stderr}",
            output.status
        );

        assert_eq!(fs::read_to_string(&options)?, OPTIONS);
        assert_eq!(fs::read(&definition)?, original);
        assert_eq!(Reader::new(domain, A)?.history(), 3);
        assert!(!domain.join(format!("{B}.mxl-flow")).try_exists()?);
        assert_eq!(fs::metadata(&marker)?.len(), 0);
        for (i, path) in logs.iter().enumerate() {
            assert_eq!(fs::read_to_string(path)?, format!("prior segment {i}"));
        }
        assert_eq!(fs::read_dir(session.path())?.count(), 4);
        assert_eq!(fs::read(&sentinel)?, b"untouched");
        assert!(!root.try_exists()?);
        fs::File::open(session.path())?.try_lock()?;
    }
    Ok(())
}
