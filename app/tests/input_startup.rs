//! Rejected external inputs must release the replay session without taking ownership of the source.
use anyhow::{Result, ensure};
use replay_mxl::{BYTES, Reader, Writer};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const A: &str = "bcb14d25-01ed-4522-bb9a-e3b3f4367501";
const B: &str = "53b880cf-0380-4772-8fb7-ba3e8b1c09a4";
const OPTIONS: &str = r#"{"urn:x-mxl:option:history_duration/v1.0":40000000}"#;

#[test]
#[ignore = "requires MXL, io_uring, 512 MiB free in /dev/shm and 56 MB plus 20 GB reserve on the checkout filesystem"]
fn refuses_external_inputs_before_capture() -> Result<()> {
    let mut private = tempfile::Builder::new();
    private.permissions(fs::Permissions::from_mode(0o700));
    let producer = private.tempdir_in("/dev/shm")?;
    let session = private.tempdir_in("/dev/shm")?;
    let root = private.tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))?;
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
    assert_eq!(Reader::new(domain, A)?.history(), 2);

    // The default one-tick lag fits A, so startup reaches the missing B after
    // creating the programme output. At the history boundary it must stop at A.
    for (lag, expected) in [
        (
            &[][..],
            format!("open MXL flow {B} in {}", domain.display()),
        ),
        (
            &["--lag", "2"][..],
            format!("capture lag must be less than the 2-Grain history of {A}"),
        ),
    ] {
        let output = Command::new("timeout")
            .args(["--signal=KILL", "10s", env!("CARGO_BIN_EXE_replay"), "run"])
            .arg(session.path())
            .arg(root.path())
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
        assert_eq!(Reader::new(domain, A)?.history(), 2);
        assert!(!domain.join(format!("{B}.mxl-flow")).try_exists()?);
        assert_eq!(fs::metadata(&marker)?.len(), 0);
        for (i, path) in logs.iter().enumerate() {
            assert_eq!(fs::read_to_string(path)?, format!("prior segment {i}"));
        }
        assert_eq!(fs::read_dir(session.path())?.count(), 3);
        assert!(fs::read_dir(root.path())?.next().is_none());
        fs::File::open(session.path())?.try_lock()?;
        fs::File::open(root.path())?.try_lock()?;
    }
    Ok(())
}
