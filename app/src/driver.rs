use crate::{
    control::{self, CAMERA, PROGRAM, Status},
    fixture,
    telemetry::{Event, Log},
};
use anyhow::{Context, Result, ensure};
use replay_app::schedule::{Output, Schedule, Speed};
use replay_engine::{
    residency::{MAX_FRAMES, READS, SLOTS, WRITES},
    ring::Ring,
    store::Store,
};
use replay_mxl::{BYTES, Reader, Writer, now};
use std::{
    fs, io,
    os::unix::{fs::DirBuilderExt, net::UnixDatagram},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

static STOP: AtomicBool = AtomicBool::new(false);
const _: () = assert!(BYTES == 5_529_600 && BYTES.is_multiple_of(4096));

struct Session(PathBuf, fs::File);
impl Session {
    fn create(path: &Path) -> Result<Self> {
        ensure!(
            path.parent() == Some(Path::new("/dev/shm")) && path.file_name().is_some(),
            "use a fresh /dev/shm/NAME directory"
        );
        let stats = rustix::fs::statvfs("/dev/shm")?;
        ensure!(
            stats.f_bavail as u128 * stats.f_frsize as u128 >= 512 * 1024 * 1024,
            "need 512 MiB free in /dev/shm"
        );
        use std::os::unix::fs::MetadataExt;
        let new = match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e.into()),
        };
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_dir()
                && meta.mode() & 0o077 == 0
                && meta.uid() == rustix::process::geteuid().as_raw(),
            "not a private session"
        );
        let lock = fs::File::open(path)?;
        lock.try_lock().context("session in use")?;
        let marker = path.join(".replay-session-v1");
        if new {
            fs::File::create_new(marker)?;
        } else {
            ensure!(
                marker
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() == 0),
                "not a replay session"
            );
            // The anonymous NVMe file vanished at process exit. Reclaim only
            // the test domain, socket and two log segments owned by this session.
            if path.join("domain").try_exists()? {
                fs::remove_dir_all(path.join("domain"))?
            }
            for name in ["control", "events.jsonl", "events.jsonl.1"] {
                if let Err(e) = fs::remove_file(path.join(name))
                    && e.kind() != io::ErrorKind::NotFound
                {
                    return Err(e.into());
                }
            }
        }
        fs::create_dir(path.join("domain"))?;
        Ok(Self(path.to_owned(), lock))
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("control"));
        if let Err(e) = fs::remove_dir_all(self.0.join("domain")) {
            eprintln!("MXL domain cleanup: {e}");
        }
        let _ = self.1.unlock();
    }
}

struct Driver {
    schedule: Schedule,
    ring: Ring,
    store: Store,
    reader: Reader,
    camera: Writer,
    output: Writer,
    image: Vec<u8>,
    black: Vec<u8>,
    epoch: u64,
    misses: u64,
    gaps: u64,
    late_outputs: u64,
    withhold: Option<u64>,
    log: Log,
    control: UnixDatagram,
}

fn setting(name: &str, default: u64) -> Result<u64> {
    match std::env::var(name) {
        Ok(s) => s.parse().with_context(|| format!("invalid {name}")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(e) => Err(e.into()),
    }
}

pub fn run(session: &Path, root: &Path) -> Result<()> {
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let frames = usize::try_from(setting("REPLAY_FRAMES", 100)?)?;
    ensure!(
        (WRITES + 1..=MAX_FRAMES).contains(&frames),
        "invalid REPLAY_FRAMES"
    );
    let store = Store::open(
        root,
        frames,
        BYTES,
        setting("REPLAY_CAP_BYTES", 1_000_000_000)?,
        setting("REPLAY_RESERVE_BYTES", 20_000_000_000)?,
    )?;
    let ring = Ring::new(store.file()?, SLOTS, BYTES)?;
    let _session = Session::create(session)?;
    let domain = session.join("domain");
    let camera = Writer::new(&domain, CAMERA)?;
    let reader = Reader::new(&domain, CAMERA)?;
    let output = Writer::new(&domain, PROGRAM)?;
    let mut black = vec![0; BYTES];
    fixture::black(&mut black);
    let fault = setting("REPLAY_WITHHOLD", u64::MAX)?;
    let mut d = Driver {
        schedule: Schedule::new(frames),
        ring,
        store,
        reader,
        camera,
        output,
        image: vec![0; BYTES],
        black,
        epoch: 0,
        misses: 0,
        gaps: 0,
        late_outputs: 0,
        withhold: (fault != u64::MAX).then_some(fault),
        log: Log::new(&session.join("events.jsonl"))?,
        control: control::listen(session)?,
    };
    // Allow an independent reader to attach before the first programme frame.
    d.epoch = now() + 50;
    println!(
        "session={} epoch={} source={} programme={}",
        session.display(),
        d.epoch,
        control::SOURCE,
        PROGRAM
    );
    let result = d.drive();
    eprintln!("stopped: {:?}", d.status());
    result
}

fn event(s: &Schedule, kind: &'static str, source: u64, due: u64, detail: i64) -> Event {
    Event {
        kind,
        tick: s.next(),
        source,
        due,
        stored: s.storage.stored(),
        inflight: s.storage.inflight(),
        detail,
    }
}

impl Driver {
    fn status(&self) -> Status {
        Status {
            epoch: self.epoch,
            next: self.schedule.next(),
            stored: self.schedule.storage.stored(),
            evicted: self.schedule.storage.evicted(),
            misses: self.misses,
            capture_gaps: self.gaps,
            late_outputs: self.late_outputs,
            dropped: self.log.dropped(),
        }
    }
    fn drive(&mut self) -> Result<()> {
        self.log
            .record(event(&self.schedule, "start", 0, 0, self.epoch as i64));
        while !STOP.load(Ordering::Relaxed) {
            self.poll()?;
            let tick = self.schedule.next();
            let status = self.status();
            let inflight = self.schedule.storage.inflight();
            if control::service(&self.control, &mut self.schedule, &status, |c| {
                self.log.record(Event {
                    kind: match c.speed {
                        Speed::Normal => "accepted",
                        Speed::Half => "accepted_half",
                    },
                    tick,
                    source: c.start,
                    due: c.at,
                    detail: c.end as i64,
                    stored: status.stored,
                    inflight,
                });
            })? {
                break;
            }
            self.prefetch()?;
            let target = self.epoch + tick;
            let clock = now();
            if clock < target {
                thread::sleep(Duration::from_micros(500));
                continue;
            }
            self.publish(target)?;
            self.schedule.advance();
            self.capture(tick, target)?;
        }
        Ok(())
    }
    fn poll(&mut self) -> Result<()> {
        let mut fatal = None;
        self.ring.poll(&mut |slot, result| {
            let r = self.schedule.storage.complete(slot, result.is_ok());
            let detail = result
                .as_ref()
                .err()
                .map(|e| e.raw_os_error().unwrap_or(-1) as i64)
                .unwrap_or(0);
            let kind = match (r.window, result) {
                (None, Ok(())) => "recorded",
                (None, Err(e)) => {
                    fatal = Some(e);
                    "write_error"
                }
                (Some(_), Ok(())) if self.schedule.storage.ready(r.source) == Some(slot) => "ready",
                (Some(_), Ok(())) => "discarded",
                (Some(_), Err(_)) => "read_error",
            };
            self.log.record(event(
                &self.schedule,
                kind,
                r.source,
                r.window.and_then(|w| w.deadline).unwrap_or_default(),
                detail,
            ));
        })?;
        if let Some(e) = fatal {
            return Err(e).context("recording failed");
        }
        Ok(())
    }
    fn prefetch(&mut self) -> io::Result<()> {
        for _ in 0..READS {
            let Some(req) = self.schedule.storage.prefetch() else {
                break;
            };
            let due = req.window.unwrap().deadline.unwrap_or_default();
            if self.withhold == Some(req.source) {
                self.schedule.storage.complete(req.buffer, false);
                self.log
                    .record(event(&self.schedule, "withheld", req.source, due, 0));
            } else {
                self.ring
                    .start(req.buffer, (req.disk * BYTES) as u64, false)?;
                self.log
                    .record(event(&self.schedule, "read", req.source, due, 0));
            }
        }
        Ok(())
    }
    fn publish(&mut self, target: u64) -> Result<()> {
        let (kind, source, frame) = match self.schedule.output() {
            Output::Black => ("black", 0, self.black.as_slice()),
            Output::Miss { source } => {
                self.misses += 1;
                ("miss", source, self.black.as_slice())
            }
            Output::Frame { buffer, source } => ("present", source, self.ring.buffer(buffer)),
        };
        self.output.publish(target, frame)?;
        let lag = now().saturating_sub(target);
        self.late_outputs += u64::from(lag > 0);
        self.log.record(event(
            &self.schedule,
            kind,
            source,
            self.schedule.next(),
            lag as i64,
        ));
        Ok(())
    }
    fn capture(&mut self, tick: u64, target: u64) -> Result<()> {
        fixture::generate(&mut self.image, target);
        self.camera.publish(target, &self.image)?;
        self.store
            .check_reserve()
            .context("recording free-space reserve breached")?;
        if let Some(req) = self.schedule.storage.capture(tick) {
            self.reader
                .read(target, self.ring.buffer_mut(req.buffer), 5)?;
            self.ring
                .start(req.buffer, (req.disk * BYTES) as u64, true)?;
            self.log
                .record(event(&self.schedule, "write", tick, 0, req.disk as i64));
        } else {
            self.gaps += 1;
            self.log
                .record(event(&self.schedule, "capture_gap", tick, 0, 0));
        }
        Ok(())
    }
}
