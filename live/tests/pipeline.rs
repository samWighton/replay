use anyhow::{Result, ensure};
use replay_media::session::Manifest;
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
    let objects = tempfile::tempdir()?;
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let mut jobs = Jobs(vec![]);
    let command = |bin: &str| {
        let mut c = Command::new(bin);
        c.env("REPLAY_DOMAIN", dir.path())
            .env("REPLAY_WAIT", "1")
            .env("REPLAY_ID", "test")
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
    for track in ["archive", "proxy"] {
        jobs.0
            .push(command(env!("CARGO_BIN_EXE_record")).arg(track).spawn()?);
    }
    jobs.0
        .push(command(env!("CARGO_BIN_EXE_camera")).arg("103").spawn()?);
    let root = objects.path().join("test");
    wait(|| dir.path().join("end").exists());
    for job in &mut jobs.0[1..] {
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
    Ok(())
}
