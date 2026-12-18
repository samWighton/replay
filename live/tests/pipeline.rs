use anyhow::{Result, ensure};
use replay_media::session::{Action, Controller, Manifest};
use std::{
    fs,
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

struct Jobs(Vec<Child>);
impl Drop for Jobs {
    fn drop(&mut self) {
        for job in &mut self.0 {
            let _ = job.kill();
            let _ = job.wait();
        }
    }
}
fn wait(mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "pipeline timed out"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
#[test]
fn capture_and_replay() -> Result<()> {
    let dir = tempfile::tempdir_in("/dev/shm")?;
    // Exercise the real reserve on the build volume, not a small /tmp tmpfs.
    let objects = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let control = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut jobs = Jobs(vec![]);
    let command = |bin: &str| {
        let mut c = Command::new(bin);
        c.env("REPLAY_DOMAIN", dir.path())
            .env("REPLAY_WAIT", "1")
            .env("REPLAY_ID", "test")
            .env("REPLAY_CONTROL", control.to_string())
            .env("REPLAY_PORT", port.port().to_string())
            .env("REPLAY_STORE", format!("http://{port}"));
        c
    };
    jobs.0.push(
        command(env!("CARGO_BIN_EXE_blob"))
            .arg(objects.path())
            .spawn()?,
    );
    wait(|| TcpStream::connect(port).is_ok());
    jobs.0.push(command(env!("CARGO_BIN_EXE_playout")).spawn()?);
    let mut connection = None;
    wait(|| {
        connection = Controller::connect(&control.to_string(), "test".into()).ok();
        connection.is_some()
    });
    let mut client = connection.unwrap();
    for track in ["archive", "proxy"] {
        jobs.0
            .push(command(env!("CARGO_BIN_EXE_record")).arg(track).spawn()?);
    }
    jobs.0
        .push(command(env!("CARGO_BIN_EXE_camera")).arg("103").spawn()?);
    let root = objects.path().join("test");
    let old = client.send(Action::Cue(0))?;
    let cue = client.send(Action::Cue(4))?;
    wait(|| client.send(Action::Status).unwrap().ready);
    let rejected = client.send(Action::Take(old.generation))?;
    assert!(rejected.program.is_none());
    assert!(rejected.error.is_some());
    let started = client.send(Action::Take(cue.generation))?;
    assert_eq!(started.program, Some(4));
    wait(|| client.send(Action::Status).unwrap().program.unwrap() >= 10);
    let held = client.send(Action::Hold)?.program.unwrap();
    assert!(!dir.path().join("end").exists());
    let check_output = |n: u32| -> Result<()> {
        let actual = command(env!("CARGO_BIN_EXE_monitor"))
            .arg("--once")
            .output()?;
        ensure!(
            actual.status.success(),
            "monitor: {}",
            String::from_utf8_lossy(&actual.stderr)
        );
        let expected = zstd::bulk::decompress(
            &fs::read(root.join("archive").join(n.to_string()))?,
            replay_live::BYTES,
        )?;
        ensure!(
            expected == actual.stdout,
            "program mismatch for {n}: {} bytes",
            actual.stdout.len()
        );
        Ok(())
    };
    check_output(held)?;
    wait(|| dir.path().join("end").exists());
    for job in &mut jobs.0[2..] {
        wait(|| job.try_wait().unwrap().is_some());
        ensure!(job.wait()?.success(), "capture failed");
    }
    let mut sizes = vec![];
    for name in ["archive", "proxy"] {
        let track = root.join(name);
        let m: Manifest = serde_json::from_slice(&fs::read(track.join("manifest"))?)?;
        assert!(m.complete);
        assert_eq!(m.frames, 103);
        let size = (0..m.frames)
            .map(|i| fs::metadata(track.join(i.to_string())).unwrap().len())
            .sum::<u64>();
        eprintln!("{name}: {size} bytes");
        sizes.push(size);
    }
    assert!(sizes[0] > sizes[1]);
    let tail = client.send(Action::Cue(102))?;
    wait(|| client.send(Action::Status).unwrap().ready);
    assert_eq!(
        client.send(Action::Take(tail.generation))?.program,
        Some(102)
    );
    check_output(102)?;
    Ok(())
}
