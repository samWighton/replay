use crate::{
    control::{self, CAMERA, PROGRAM, Status},
    fixture,
    metrics::Metrics,
    telemetry::{Event, Log},
};
use anyhow::{Context, Result, ensure};
use replay_app::schedule::{Bus, Output, Schedule, Switcher};
use replay_engine::{
    residency::{Delivery, MAX_FRAMES, READS, Request, SLOTS, WRITES},
    ring::Ring,
    store::Store,
};
use replay_mxl::{BYTES, Reader, Writer, now};
use std::{
    fs, io,
    os::fd::AsRawFd,
    os::unix::{fs::DirBuilderExt, net::UnixDatagram},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);
const _: () = assert!(BYTES == 5_529_600 && BYTES.is_multiple_of(4096));

struct Session(PathBuf, fs::File);
impl Session {
    fn create(path: &Path) -> Result<Self> {
        let root = Path::new("/dev/shm");
        let name = path.file_name().context("missing session name")?;
        ensure!(
            path.as_os_str() == root.join(name).as_os_str(),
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
        use rustix::fs::{Mode, OFlags, open};
        let lock = fs::File::from(open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let meta = lock.metadata()?;
        ensure!(
            meta.is_dir()
                && meta.mode() & 0o077 == 0
                && meta.uid() == rustix::process::geteuid().as_raw(),
            "not a private session"
        );
        lock.try_lock().context("session in use")?;
        // Anchor cleanup to the locked directory, even if its public name
        // is reused while the engine is running.
        let anchor = PathBuf::from(format!("/proc/self/fd/{}", lock.as_raw_fd()));
        Self::prepare(&anchor, new)?;
        Ok(Self(anchor, lock))
    }

    fn prepare(path: &Path, new: bool) -> Result<()> {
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
        Ok(())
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

struct Input {
    reader: Reader,
    camera: Writer,
}

// Partition one file and one registered buffer pool. The partitions never grow.
struct Partition {
    camera: usize,
    frames: usize,
}
impl Partition {
    fn slot(&self, local: usize) -> usize {
        assert!(local < SLOTS);
        self.camera * SLOTS + local
    }
    fn start(&self, ring: &mut Ring, metrics: &mut Metrics, r: Request) -> io::Result<()> {
        assert!(r.disk < self.frames);
        assert_eq!(r.window.is_none(), r.buffer < WRITES);
        let disk = self.camera * self.frames + r.disk;
        let slot = self.slot(r.buffer);
        ring.start(slot, disk as u64 * BYTES as u64, r.window.is_none())?;
        metrics.start(slot);
        Ok(())
    }
}

struct Driver {
    metrics: Metrics,
    switcher: Switcher,
    schedules: Vec<Schedule>,
    frames: usize,
    ring: Ring,
    store: Store,
    inputs: Vec<Input>,
    outputs: Vec<Writer>,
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

fn storage(root: &Path, count: usize, delay: usize) -> Result<(Store, Ring, usize)> {
    let frames = usize::try_from(setting("REPLAY_FRAMES", 100)?)?;
    ensure!(
        (count * (WRITES + 1)..=MAX_FRAMES).contains(&frames) && frames.is_multiple_of(count),
        "REPLAY_FRAMES must divide evenly with at least five frames per input"
    );
    ensure!(
        delay == 0 || (count == 2 && (2..=frames / count - WRITES).contains(&delay)),
        "delay requires two cameras, at least two ticks and four spare slots per camera"
    );
    let store = Store::open(
        root,
        frames,
        BYTES,
        setting("REPLAY_CAP_BYTES", 1_000_000_000)?,
        setting("REPLAY_RESERVE_BYTES", 20_000_000_000)?,
    )?;
    let ring = Ring::new(store.file()?, SLOTS * count, BYTES)?;
    Ok((store, ring, frames / count))
}

pub fn run(session: &Path, root: &Path, dual: bool, delay: usize) -> Result<()> {
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let count = if dual { 2 } else { 1 };
    let (store, ring, frames) = storage(root, count, delay)?;
    let _session = Session::create(session)?;
    let domain = session.join("domain");
    let mut inputs = Vec::with_capacity(count);
    let mut schedules = Vec::with_capacity(count);
    let mut outputs = Vec::with_capacity(count);
    for (input, output) in [(CAMERA, PROGRAM), (control::CAMERA_B, control::PREVIEW)]
        .into_iter()
        .take(count)
    {
        let camera = Writer::new(&domain, input)?;
        inputs.push(Input {
            camera,
            reader: Reader::new(&domain, input)?,
        });
        outputs.push(Writer::new(&domain, output)?);
        schedules.push(if delay > 0 {
            Schedule::delayed(frames, delay).map_err(anyhow::Error::msg)?
        } else if dual {
            Schedule::dual(frames)
        } else {
            Schedule::new(frames)
        });
    }
    let mut black = vec![0; BYTES];
    fixture::black(&mut black);
    let fault = setting("REPLAY_WITHHOLD", u64::MAX)?;
    let mut d = Driver {
        metrics: Metrics::default(),
        switcher: Switcher::new(delay),
        schedules,
        frames,
        ring,
        store,
        inputs,
        outputs,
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
    d.epoch = now().checked_add(50).context("MXL clock unavailable")?;
    if dual {
        println!(
            "source_b={} preview={}",
            control::SOURCE_B,
            control::PREVIEW
        )
    }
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

fn bus_name(bus: Bus) -> &'static str {
    match bus {
        Bus::Programme => "programme",
        Bus::Preview => "preview",
    }
}

fn miss_reason(state: Delivery, withheld: bool) -> &'static str {
    match state {
        Delivery::Missing => "not_recorded",
        Delivery::Writing => "write_pending",
        Delivery::Recorded => "not_dispatched",
        Delivery::Reading => "read_pending",
        Delivery::Retiring => "retiring",
        Delivery::Failed if withheld => "withheld",
        Delivery::Failed => "read_failed",
        Delivery::Ready => unreachable!("ready frame reported as missed"),
    }
}
fn event(
    s: &Schedule,
    camera: usize,
    kind: &'static str,
    source: u64,
    due: u64,
    detail: i64,
) -> Event {
    Event {
        offset_us: None,
        reason: None,
        io_us: None,
        previous_due: None,
        camera: Some(camera),
        bus: None,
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
            delay: self.switcher.delay(),
            cameras: self.schedules.len(),
            epoch: self.epoch,
            next: self.schedules[0].next(),
            stored: self.schedules.iter().map(|s| s.storage.stored()).sum(),
            evicted: self.schedules.iter().map(|s| s.storage.evicted()).sum(),
            misses: self.misses,
            capture_gaps: self.gaps,
            late_outputs: self.late_outputs,
            dropped: self.log.dropped(),
        }
    }
    fn service_control(&mut self, status: &Status) -> Result<bool> {
        let tick = status.next;
        let inflight = self.schedules.iter().map(|s| s.storage.inflight()).sum();
        self.metrics.check(inflight);
        control::service(
            &self.control,
            &mut self.schedules,
            &mut self.switcher,
            status,
            |bus, camera, c, kind| {
                self.log.record(Event {
                    camera: Some(camera),
                    bus: Some(bus_name(bus)),
                    kind,
                    tick,
                    source: c.start,
                    due: c.at,
                    detail: c.end.try_into().expect("recorded session tick"),
                    stored: status.stored,
                    inflight,
                    ..Event::default()
                });
            },
            |bus, old, new| {
                self.log.record(Event {
                    kind: "roll",
                    bus: Some(bus_name(bus)),
                    tick,
                    due: new,
                    previous_due: Some(old),
                    stored: status.stored,
                    inflight,
                    ..Event::default()
                });
            },
            &mut self.metrics,
        )
    }
    fn drive(&mut self) -> Result<()> {
        self.log.record(Event {
            kind: "start",
            detail: self.epoch.try_into()?,
            ..Event::default()
        });
        while !STOP.load(Ordering::Relaxed) {
            self.poll()?;
            let status = self.status();
            let tick = status.next;
            if self.service_control(&status)? {
                break;
            }
            self.prefetch()?;
            let target = self.epoch + tick;
            let wait = replay_mxl::until(target)?;
            if !wait.is_zero() {
                self.ring
                    .wait(&self.control, wait.min(Duration::from_millis(20)))?;
                continue;
            }
            let start = Instant::now();
            self.publish(target)?;
            self.metrics.publish.elapsed(start);
            for schedule in &mut self.schedules {
                assert_eq!(schedule.next(), tick);
                schedule.advance();
            }
            let start = Instant::now();
            self.capture(tick, target)?;
            self.metrics.capture.elapsed(start);
        }
        for schedule in &self.schedules {
            schedule.storage.assert_consistent();
        }
        Ok(())
    }
    fn poll(&mut self) -> Result<()> {
        let mut fatal = None;
        self.ring.poll(&mut |global, result| {
            let camera = global / SLOTS;
            let slot = global % SLOTS;
            let schedule = &mut self.schedules[camera];
            let r = schedule.storage.complete(slot, result.is_ok());
            let discarded = r.window.is_some()
                && result.is_ok()
                && schedule.storage.ready(r.source) != Some(slot);
            let io_us = self.metrics.complete(global, result.is_ok(), discarded);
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
                (Some(_), Ok(())) if !discarded => "ready",
                (Some(_), Ok(())) => "discarded",
                (Some(_), Err(_)) => "read_error",
            };
            let mut row = event(
                schedule,
                camera,
                kind,
                r.source,
                r.window.and_then(|w| w.deadline).unwrap_or_default(),
                detail,
            );
            row.io_us = Some(io_us);
            self.log.record(row);
        })?;
        if let Some(e) = fatal {
            return Err(e).context("recording failed");
        }
        Ok(())
    }
    fn prefetch(&mut self) -> io::Result<()> {
        for (camera, schedule) in self.schedules.iter_mut().enumerate() {
            let partition = Partition {
                camera,
                frames: self.frames,
            };
            for _ in 0..READS {
                let Some(req) = schedule.storage.prefetch() else {
                    break;
                };
                let due = req.window.unwrap().deadline.unwrap_or_default();
                if self.withhold == Some(req.source) {
                    schedule.storage.complete(req.buffer, false);
                    self.log
                        .record(event(schedule, camera, "withheld", req.source, due, 0));
                } else {
                    partition.start(&mut self.ring, &mut self.metrics, req)?;
                    self.log
                        .record(event(schedule, camera, "read", req.source, due, 0));
                }
            }
        }
        Ok(())
    }
    fn publish(&mut self, target: u64) -> Result<()> {
        for (bus, writer) in Bus::ALL.into_iter().zip(&mut self.outputs) {
            let previous = self.switcher.selected(bus);
            let (camera, out) = self.switcher.select(&self.schedules, bus);
            let routed = self.switcher.selected(bus);
            if previous != routed {
                let s = &self.schedules[routed];
                let mut change = event(
                    s,
                    routed,
                    "cut",
                    s.next().saturating_sub(self.switcher.delay() as u64),
                    s.next(),
                    0,
                );
                change.bus = Some(bus_name(bus));
                self.log.record(change);
            }
            let partition = Partition {
                camera,
                frames: self.frames,
            };
            let (kind, source, frame) = match out {
                Output::Black => ("black", 0, self.black.as_slice()),
                Output::Miss { source } => {
                    self.misses += 1;
                    ("miss", source, self.black.as_slice())
                }
                Output::Frame { buffer, source } => {
                    ("present", source, self.ring.buffer(partition.slot(buffer)))
                }
            };
            writer.publish(target, frame)?;
            let offset = replay_mxl::publication_offset_us(target)?;
            self.metrics.offset[bus as usize].observe(offset);
            let lag = offset / 20_000;
            self.late_outputs += u64::from(lag > 0);
            let schedule = &self.schedules[camera];
            let mut row = event(
                schedule,
                camera,
                kind,
                source,
                schedule.next(),
                lag.try_into()?,
            );
            row.bus = Some(bus_name(bus));
            row.offset_us = Some(offset);
            if let Output::Miss { source } = out {
                row.reason = Some(miss_reason(
                    schedule.storage.delivery(source),
                    self.withhold == Some(source),
                ));
            }
            if out == Output::Black {
                row.camera = None
            }
            self.log.record(row);
        }
        Ok(())
    }
    fn capture(&mut self, tick: u64, target: u64) -> Result<()> {
        self.store
            .check_reserve()
            .context("recording free-space reserve breached")?;
        for (camera, input) in self.inputs.iter_mut().enumerate() {
            let schedule = &mut self.schedules[camera];
            let partition = Partition {
                camera,
                frames: self.frames,
            };
            fixture::generate(
                &mut self.image,
                if camera == 0 {
                    target
                } else {
                    target ^ control::B_MARK
                },
            );
            input.camera.publish(target, &self.image)?;
            if let Some(req) = schedule.storage.capture(tick) {
                input
                    .reader
                    .read(target, self.ring.buffer_mut(partition.slot(req.buffer)), 5)?;
                partition.start(&mut self.ring, &mut self.metrics, req)?;
                self.log.record(event(
                    schedule,
                    camera,
                    "write",
                    tick,
                    0,
                    req.disk.try_into()?,
                ));
            } else {
                self.gaps += 1;
                self.log
                    .record(event(schedule, camera, "capture_gap", tick, 0, 0));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn refuses_session_aliases_before_reclaiming_files() -> Result<()> {
        let target = tempfile::tempdir_in("/dev/shm")?;
        let alias = tempfile::tempdir_in("/dev/shm")?;
        fs::remove_dir(alias.path())?;
        symlink(target.path(), alias.path())?;
        fs::write(target.path().join(".replay-session-v1"), [])?;
        let log = target.path().join("events.jsonl");
        fs::write(&log, b"preserve")?;
        for suffix in ["", "/", "/."] {
            let name = format!("{}{suffix}", alias.path().display());
            assert!(Session::create(Path::new(&name)).is_err());
        }
        assert_eq!(fs::read(log)?, b"preserve");
        fs::remove_file(alias.path())?;
        Ok(())
    }

    #[test]
    fn cleanup_follows_the_locked_directory_after_rename() -> Result<()> {
        let session = tempfile::tempdir_in("/dev/shm")?;
        let moved = tempfile::tempdir_in("/dev/shm")?;
        let path = session.path();
        fs::remove_dir(path)?;
        let owner = Session::create(path)?;
        assert!(Session::create(path).is_err());
        fs::rename(path, moved.path())?;
        fs::create_dir_all(path.join("domain"))?;
        fs::write(path.join("control"), b"preserve")?;
        drop(owner);
        assert!(!moved.path().join("domain").exists());
        assert!(path.join("domain").is_dir());
        assert_eq!(fs::read(path.join("control"))?, b"preserve");
        Ok(())
    }
}
