use crate::{
    control::{self, CAMERA, FlowId, PROGRAM, Status},
    fixture,
    metrics::{Gap, InputHealth, Metrics, MissReason},
    telemetry::{Event, Log, SEGMENTS},
};
use anyhow::{Context, Result, ensure};
use replay_app::schedule::{Bus, FEED_TICKS, MAX_FEED_TICKS, Output, Schedule, Switcher};
use replay_app::shm::Budget;
use replay_engine::{
    residency::{MAX_FRAMES, MAX_WRITES, READS, Request, WRITES},
    ring::Ring,
    store::Store,
};
use replay_mxl::{BYTES, HISTORY_OVERHEAD, Reader, Writer, now};
use std::{
    fs, io,
    os::fd::AsRawFd,
    os::unix::{fs::DirBuilderExt, net::UnixDatagram},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

mod doctor;
mod sample;
pub use doctor::doctor;

static STOP: AtomicBool = AtomicBool::new(false);
const _: () = assert!(BYTES == 5_529_600 && BYTES.is_multiple_of(4096));

struct Session {
    anchor: PathBuf,
    lock: fs::File,
    restarting: bool,
}
impl Session {
    fn domain(&self) -> PathBuf {
        self.anchor.join("domain")
    }

    fn validate_path(path: &Path) -> Result<()> {
        let root = Path::new("/dev/shm");
        let name = path.file_name().context("missing session name")?;
        ensure!(
            path.as_os_str() == root.join(name).as_os_str(),
            "use a fresh /dev/shm/NAME directory"
        );
        // The server binds through a short /proc descriptor alias, but
        // clients must be able to address the full public socket path.
        std::os::unix::net::SocketAddr::from_pathname(path.join("control"))
            .context("session path too long for the control socket")?;
        Ok(())
    }

    fn open_private(path: &Path) -> Result<fs::File> {
        use rustix::fs::{Mode, OFlags, open};
        use std::os::unix::fs::MetadataExt;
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
        Ok(lock)
    }

    fn create<T>(path: &Path, allocate: impl FnOnce() -> Result<T>) -> Result<(Self, T)> {
        Self::validate_path(path)?;
        let new = match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e.into()),
        };
        let lock = Self::open_private(path)?;
        lock.try_lock().context("session in use")?;
        // Anchor cleanup to the locked directory, even if its public name
        // is reused while the engine is running.
        let anchor = PathBuf::from(format!("/proc/self/fd/{}", lock.as_raw_fd()));
        if new {
            fs::File::create_new(anchor.join(".replay-session-v1"))?;
        } else {
            Self::validate_restart(&anchor)?;
        }
        // A failed allocation drops only the lock. Do not construct a Session
        // (whose destructor owns the domain) until reclamation succeeds.
        let storage = allocate()?;
        Self::prepare(&anchor, new, || {
            // A crashed producer may still occupy hundreds of MiB in the
            // old domain. Check the actual locked filesystem after reclaim.
            Budget::session(&lock)?.check()
        })?;
        Ok((
            Self {
                anchor,
                lock,
                restarting: !new,
            },
            storage,
        ))
    }

    fn has_socket(path: &Path) -> io::Result<bool> {
        use std::os::unix::fs::FileTypeExt;
        match path.join("control").symlink_metadata() {
            Ok(meta) if meta.file_type().is_socket() => Ok(true),
            Ok(_) => Err(io::Error::other(
                "expected a socket at session control path",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn validate_restart(path: &Path) -> Result<()> {
        ensure!(
            path.join(".replay-session-v1")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() == 0),
            "not a replay session"
        );
        Self::has_socket(path)?;
        Self::validate_logs(path)?;
        Ok(())
    }

    fn prepare(path: &Path, new: bool, check_space: impl FnOnce() -> Result<()>) -> Result<()> {
        if !new {
            Self::validate_restart(path)?;
            // remove_dir_all does not follow symlinks, including a dangling
            // domain link. Never reclaim until the session marker is valid.
            if let Err(e) = fs::remove_dir_all(path.join("domain"))
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(e.into());
            }
        }
        check_space()?;
        if !new && Self::has_socket(path)? {
            fs::remove_file(path.join("control"))?;
        }
        fs::create_dir(path.join("domain"))?;
        Ok(())
    }

    fn validate_logs(anchor: &Path) -> Result<()> {
        for name in SEGMENTS {
            let path = anchor.join(name);
            match path.symlink_metadata() {
                Ok(meta) => ensure!(
                    meta.is_file(),
                    "expected a telemetry file at {}",
                    path.display()
                ),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn install_logs(&self, staged: &fs::File) -> Result<()> {
        use rustix::fs::{AtFlags, RenameFlags, renameat, renameat_with, unlinkat};
        let [current, spare] = SEGMENTS;
        // Keep the previous first inode in staging until the second rename
        // commits. A marker-only session has no previous inode to exchange.
        let swap = || renameat_with(staged, current, &self.lock, current, RenameFlags::EXCHANGE);
        let exchanged = match swap() {
            Ok(()) => true,
            Err(rustix::io::Errno::NOENT) => {
                renameat_with(staged, current, &self.lock, current, RenameFlags::NOREPLACE)?;
                false
            }
            Err(e) => return Err(e.into()),
        };
        if let Err(error) = renameat(staged, spare, &self.lock, spare) {
            if exchanged {
                swap()
            } else {
                renameat_with(&self.lock, current, staged, current, RenameFlags::NOREPLACE)
            }
            .with_context(|| {
                format!("restore telemetry after spare installation failed: {error}")
            })?;
            return Err(error).context("install spare telemetry segment");
        }
        if exchanged && let Err(e) = unlinkat(staged, current, AtFlags::empty()) {
            // Both new names are live. Domain cleanup can retry disposal.
            eprintln!("old telemetry segment cleanup: {e}");
        }
        Ok(())
    }

    // Stage both fresh files under the disposable domain. A failed open or
    // worker spawn leaves both previous segments in place. The worker has
    // no events until we return, and rotation uses the same open handles.
    fn start_log(&self, epoch: u64) -> Result<Log> {
        use rustix::fs::{Mode, OFlags, openat};
        if !self.restarting {
            return Log::new(&self.lock, epoch);
        }
        Self::validate_logs(&self.anchor)?;
        let directory = fs::File::from(openat(
            &self.lock,
            "domain",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let log = Log::new(&directory, epoch)?;
        self.install_logs(&directory)?;
        Ok(log)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if Self::has_socket(&self.anchor).unwrap_or(false) {
            let _ = fs::remove_file(self.anchor.join("control"));
        }
        if let Err(e) = fs::remove_dir_all(self.domain()) {
            eprintln!("MXL domain cleanup: {e}");
        }
        let _ = self.lock.unlock();
    }
}

struct Input {
    source: Option<FlowId>,
    offset: u64,
    grade: Option<replay_mxl::Grade>,
    health: InputHealth,
    reader: Reader,
    camera: Option<Writer>,
    flow: FlowId,
}

struct Config {
    offset: u64,
    lag: u64,
    dual: bool,
    delay: usize,
    external: Option<PathBuf>,
    flows: [FlowId; 2],
}

impl Config {
    fn layout(options: &[String]) -> Result<(bool, usize, &[String])> {
        let (dual, rest) = match options {
            [flag, rest @ ..] if flag == "--dual" => (true, rest),
            _ => (false, options),
        };
        let (delay, rest) = match rest {
            [flag, value, rest @ ..] if dual && flag == "--delay" => {
                let n = value.parse()?;
                ensure!(n >= 2, "delay must be at least two ticks");
                (n, rest)
            }
            _ => (0, rest),
        };
        Ok((dual, delay, rest))
    }
    fn lag(options: &[String], delay: usize, planning: bool) -> Result<(u64, u64, &[String])> {
        let (lag, rest) = match options {
            [args @ .., flag, value] if flag == "--lag" => {
                let n = value.parse::<u64>()?;
                ensure!(
                    (planning || !args.is_empty()) && (1..=MAX_FRAMES as u64).contains(&n),
                    "expected positive external capture lag"
                );
                (n, args)
            }
            _ => (u64::from(!options.is_empty()), options),
        };
        ensure!(
            delay == 0 || delay as u64 >= lag + 2,
            "delay must exceed external capture lag by at least two ticks"
        );
        let (offset, rest) = match rest {
            [args @ .., flag, value] if flag == "--offset" => {
                let n = value.parse::<u64>()?;
                ensure!(
                    (planning || !args.is_empty()) && n > 0 && n < lag,
                    "publication offset must be positive and below capture lag"
                );
                (n, args)
            }
            _ => (0, rest),
        };
        Ok((lag, offset, rest))
    }

    fn parse(session: &Path, options: &[String]) -> Result<Self> {
        let (dual, delay, rest) = Self::layout(options)?;
        let (lag, offset, rest) = Self::lag(rest, delay, false)?;
        let mut flows = [FlowId::parse(CAMERA)?, FlowId::parse(control::CAMERA_B)?];
        let external = match rest {
            [] => None,
            [flag, domain, ids @ ..] if flag == "--input" && ids.len() == 1 + usize::from(dual) => {
                let domain = replay_app::shm::external_domain(Path::new(domain))?;
                ensure!(
                    !domain.starts_with(session) && !session.starts_with(&domain),
                    "input and replay session must be separate"
                );
                for (slot, id) in flows.iter_mut().zip(ids) {
                    *slot = FlowId::parse(id)?;
                }
                ensure!(!dual || flows[0] != flows[1], "duplicate camera Flow");
                Some(domain)
            }
            _ => anyhow::bail!("{}", crate::USAGE),
        };
        Ok(Self {
            lag,
            offset,
            dual,
            delay,
            external,
            flows,
        })
    }

    fn open_inputs(&self, domain: &Path) -> Result<Vec<Input>> {
        let count = 1 + usize::from(self.dual);
        let mut inputs = Vec::with_capacity(count);
        for &flow in &self.flows[..count] {
            let camera = if self.external.is_some() {
                None
            } else {
                Some(Writer::new(domain, flow.text())?)
            };
            let reader = open_input(domain, flow, self.lag, self.offset)?;
            inputs.push(Input {
                source: reader.source_id()?,
                offset: self.offset,
                grade: replay_mxl::Grade::from_definition(reader.definition()),
                health: InputHealth::default(),
                flow,
                reader,
                camera,
            });
        }
        Ok(inputs)
    }

    fn schedule(&self, plan: &StoragePlan) -> Result<Schedule> {
        let frames = plan.frames_per_camera;
        let writes = plan.buffers.writes_per_camera;
        let feed = plan.buffers.feed_ticks;
        let schedule = if self.lag > 0 {
            Schedule::external(
                frames,
                self.dual,
                self.delay,
                writes,
                feed,
                usize::try_from(self.offset)?,
                self.lag,
            )
        } else {
            Schedule::configured(frames, self.dual, self.delay, writes, feed)
        };
        schedule.map_err(anyhow::Error::msg)
    }
}

fn open_input(domain: &Path, flow: FlowId, lag: u64, offset: u64) -> Result<Reader> {
    let reader = Reader::new(domain, flow.text())?;
    let declared = replay_mxl::publication_offset(reader.definition())?;
    ensure!(
        declared == offset,
        "Flow {} declares publication offset {declared}, requested {offset}",
        flow.text()
    );
    ensure!(
        lag - offset <= reader.max_lookback(),
        "capture lag{} must leave two slots in the {}-Grain history of {}",
        if offset == 0 {
            ""
        } else {
            " after publication"
        },
        reader.history(),
        flow.text()
    );
    Ok(reader)
}

fn maximum_lag(history: impl Iterator<Item = u64>, delay: usize) -> u64 {
    let shortest = history.min().expect("at least one Flow");
    let limit = shortest
        .saturating_sub(HISTORY_OVERHEAD)
        .min(MAX_FRAMES as u64);
    if delay == 0 {
        limit
    } else {
        limit.min(delay as u64 - 2)
    }
}

fn input_grade(flow: FlowId, def: &serde_json::Value) -> Option<serde_json::Value> {
    let grade = replay_mxl::Grade::from_definition(def)?;
    let mut entry = serde_json::json!({
        "flow":flow,"parents":def["parents"],"process_list":grade.process_list()
    });
    if let Some(profile) = grade.profile {
        entry["profile"] = profile.into();
    }
    if let Some(clipping) = grade.clipping {
        entry["clipping"] = clipping.into();
    }
    Some(entry)
}

struct SampleOptions<'a> {
    count: Option<usize>,
    proxies: Option<[&'a String; 2]>,
    current: bool,
}

fn sample_options(options: &[String]) -> Result<(&[String], SampleOptions<'_>)> {
    let (options, count) = match options {
        [rest @ .., flag, n] if flag == "--sample" => {
            let n = n.parse::<usize>()?;
            ensure!((1..=1500).contains(&n), "expected 1–1500 input samples");
            (rest, Some(n))
        }
        _ => (options, None),
    };
    let current = options.last().is_some_and(|s| s == "--current-wait");
    let options = &options[..options.len() - usize::from(current)];
    let (options, proxies) = match options {
        [rest @ .., flag, a, b] if flag == "--proxies" => (rest, Some([a, b])),
        _ => (options, None),
    };
    ensure!(
        !current || (proxies.is_some() && count.is_some()),
        "--current-wait requires --proxies PA PB and --sample FRAMES"
    );
    Ok((
        options,
        SampleOptions {
            count,
            proxies,
            current,
        },
    ))
}

/// Validate producer contracts; only an explicit sample waits for media.
pub fn inputs(path: &Path, options: &[String]) -> Result<()> {
    let (options, sample) = sample_options(options)?;
    let (lag, offset, ids) = Config::lag(options, 0, false)?;
    ensure!((1..=2).contains(&ids.len()), "{}", crate::USAGE);
    let domain = replay_app::shm::external_domain(path)?;
    let flows = ids
        .iter()
        .map(|id| FlowId::parse(id))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        flows.len() == 1 || flows[0] != flows[1],
        "duplicate camera Flow"
    );
    let mut history = Vec::with_capacity(flows.len());
    let mut readers = Vec::new();
    let mut grades = Vec::new();
    for &flow in &flows {
        let input = open_input(&domain, flow, lag, offset)?;
        history.push(input.history());
        if let Some(entry) = input_grade(flow, input.definition()) {
            grades.push(entry);
        }
        readers.push(input);
    }
    let maximum = maximum_lag(history.iter().map(|h| h.saturating_add(offset)), 0);
    let sources = readers
        .iter()
        .map(Reader::source_id)
        .collect::<Result<Vec<_>>>()?;
    let mut result = serde_json::json!({
        "input_flows": flows, "history": history, "capture_lag": lag,
        "maximum_lag": maximum, "minimum_delay": (flows.len() == 2).then_some(lag + 2)
    });
    if offset > 0 {
        result["publication_offset"] = offset.into();
        result["sampling_slack"] = (lag - offset).into();
    }
    if !grades.is_empty() {
        result["grades"] = grades.into();
    }
    if sources.iter().any(Option::is_some) {
        result["input_sources"] = serde_json::to_value(&sources)?;
    }
    let mut pairs = Vec::new();
    if let Some(proxy) = sample.proxies {
        pairs = sample::pairs(&flows, &sources, proxy)?;
        result["proxy_flows"] = serde_json::to_value(proxy)?;
    }
    let mut small = sample::open(&domain, &pairs)?;
    if let Some(count) = sample.count {
        let probe = sample::run(
            &mut readers,
            &mut small,
            lag,
            count,
            sample.current.then_some((&domain, &pairs)),
        )?;
        let clean = probe.clean;
        result["sample"] = serde_json::to_value(probe)?;
        println!("{result}");
        ensure!(clean, "input sample missed pictures or deadlines");
    } else {
        println!("{result}");
    }
    Ok(())
}

// Partition one file and one registered buffer pool. The partitions never grow.
#[derive(Clone, Copy, Debug, serde::Serialize)]
struct Buffers {
    writes_per_camera: usize,
    feed_ticks: usize,
}
impl Buffers {
    fn configured(delay: usize) -> Result<Self> {
        let writes_per_camera = usize::try_from(setting("REPLAY_WRITE_BUFFERS", WRITES as u64)?)?;
        ensure!(
            (WRITES..=MAX_WRITES).contains(&writes_per_camera),
            "REPLAY_WRITE_BUFFERS must be {WRITES} to {MAX_WRITES} per camera"
        );
        let feed_ticks = usize::try_from(setting("REPLAY_FEED_TICKS", FEED_TICKS as u64)?)?;
        ensure!(
            (FEED_TICKS..=MAX_FEED_TICKS).contains(&feed_ticks)
                && (feed_ticks == FEED_TICKS || feed_ticks <= delay),
            "REPLAY_FEED_TICKS must be {FEED_TICKS} to {MAX_FEED_TICKS}; extra ticks require at least that much delay"
        );
        Ok(Self {
            writes_per_camera,
            feed_ticks,
        })
    }
    fn stride(self) -> usize {
        self.writes_per_camera + READS + self.feed_ticks - FEED_TICKS
    }
}

struct Partition {
    camera: usize,
    frames: usize,
    buffers: Buffers,
}
impl Partition {
    fn slot(&self, local: usize) -> usize {
        let stride = self.buffers.stride();
        assert!(local < stride);
        self.camera * stride + local
    }
    fn start(&self, ring: &mut Ring, metrics: &mut Metrics, r: Request) -> io::Result<()> {
        assert!(r.disk < self.frames);
        assert_eq!(
            r.window.is_none(),
            r.buffer < self.buffers.writes_per_camera
        );
        let disk = self.camera * self.frames + r.disk;
        let slot = self.slot(r.buffer);
        ring.start(slot, disk as u64 * BYTES as u64, r.window.is_none())?;
        metrics.start(slot, r.window.is_none());
        Ok(())
    }
}

struct Driver {
    buffers: Buffers,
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

#[derive(serde::Serialize, Debug)]
struct StoragePlan {
    #[serde(flatten)]
    buffers: Buffers,
    cameras: usize,
    frames: usize,
    frames_per_camera: usize,
    delay: usize,
    #[serde(skip)]
    feed_span: usize,
    protection_per_camera: usize,
    recording_bytes: u64,
    file_size_soft_bytes: Option<u64>,
    cap_bytes: u64,
    reserve_bytes: u64,
    required_bytes: u64,
}

impl StoragePlan {
    fn configured(count: usize, delay: usize, offset: u64) -> Result<Self> {
        ensure!(
            delay <= MAX_FRAMES && (delay == 0 || delay as u64 > offset),
            "invalid delayed feed timing"
        );
        let span = delay.saturating_sub(usize::try_from(offset)?);
        let mut plan = Self::with_buffers(
            count,
            span,
            usize::try_from(setting("REPLAY_FRAMES", 100)?)?,
            setting("REPLAY_CAP_BYTES", 1_000_000_000)?,
            setting("REPLAY_RESERVE_BYTES", 20_000_000_000)?,
            Buffers::configured(span)?,
        )?;
        plan.delay = delay;
        plan.file_size_soft_bytes =
            rustix::process::getrlimit(rustix::process::Resource::Fsize).current;
        Ok(plan)
    }
    #[cfg(test)]
    fn new(count: usize, delay: usize, frames: usize, cap: u64, reserve: u64) -> Result<Self> {
        Self::with_buffers(
            count,
            delay,
            frames,
            cap,
            reserve,
            Buffers {
                writes_per_camera: WRITES,
                feed_ticks: FEED_TICKS,
            },
        )
    }
    fn with_buffers(
        count: usize,
        delay: usize,
        frames: usize,
        cap_bytes: u64,
        reserve_bytes: u64,
        buffers: Buffers,
    ) -> Result<Self> {
        assert!((1..=2).contains(&count));
        let writes = buffers.writes_per_camera;
        ensure!(
            frames.is_multiple_of(count) && (writes + 1..=MAX_FRAMES).contains(&(frames / count)),
            "REPLAY_FRAMES must divide evenly with {} to {MAX_FRAMES} frames per input",
            writes + 1
        );
        ensure!(
            delay == 0 || (count == 2 && (2..=frames / count - writes).contains(&delay)),
            "delay requires two cameras, at least two ticks and {writes} spare slots per camera"
        );
        let recording_bytes = frames as u64 * BYTES as u64;
        ensure!(
            recording_bytes <= cap_bytes,
            "recording needs {recording_bytes} bytes, exceeds REPLAY_CAP_BYTES={cap_bytes}"
        );
        ensure!(
            reserve_bytes > 0,
            "a positive free-space reserve is required"
        );
        let required_bytes = recording_bytes
            .checked_add(reserve_bytes)
            .context("ring plus reserve overflows byte count")?;
        let frames_per_camera = frames / count;
        Ok(Self {
            cameras: count,
            frames,
            frames_per_camera,
            delay,
            feed_span: delay,
            buffers,
            protection_per_camera: frames_per_camera - writes - delay,
            recording_bytes,
            file_size_soft_bytes: None,
            cap_bytes,
            reserve_bytes,
            required_bytes,
        })
    }

    fn file_shortfall(&self) -> u64 {
        self.recording_bytes
            .saturating_sub(self.file_size_soft_bytes.unwrap_or(u64::MAX))
    }

    fn check_file_limit(&self) -> Result<()> {
        let deficit = self.file_shortfall();
        ensure!(
            deficit == 0,
            "RLIMIT_FSIZE is {deficit} bytes short of the recording size"
        );
        Ok(())
    }

    /// Inclusive total slot counts in steps of one complete camera set.
    fn frame_range(&self, available: u64) -> Option<[usize; 2]> {
        let budget = available
            .saturating_sub(self.reserve_bytes)
            .min(self.cap_bytes)
            .min(self.file_size_soft_bytes.unwrap_or(u64::MAX));
        let per_camera = budget / BYTES as u64 / self.cameras as u64;
        let maximum = self.cameras
            * usize::try_from(per_camera.min(MAX_FRAMES as u64)).expect("bounded by MAX_FRAMES");
        let minimum = self.cameras * (self.buffers.writes_per_camera + self.feed_span.max(1));
        assert!(minimum <= self.frames);
        assert_eq!(
            maximum >= self.frames,
            available >= self.required_bytes && self.file_shortfall() == 0
        );
        (minimum <= maximum).then_some([minimum, maximum])
    }

    fn timing(&self, lag: u64, offset: u64) -> serde_json::Value {
        let maximum = ((self.frames_per_camera - self.buffers.writes_per_camera) as u64 + offset)
            .min(MAX_FRAMES as u64);
        let minimum = (lag + 2).max(offset + self.buffers.feed_ticks as u64);
        let delays = (self.cameras == 2 && minimum <= maximum).then_some([minimum, maximum]);
        let mut timing = serde_json::json!({
            "capture_lag":lag,
            "minimum_history":(lag > 0).then_some(lag-offset + HISTORY_OVERHEAD),
            "delay_range":delays
        });
        if offset > 0 {
            timing["publication_offset"] = offset.into();
            timing["sampling_slack"] = (lag - offset).into();
            timing["feed_reservation_per_camera"] = self.feed_span.into();
        }
        timing
    }

    fn disk(&self, available_bytes: u64) -> DiskBudget {
        DiskBudget {
            available_bytes,
            shortfall_bytes: self.required_bytes.saturating_sub(available_bytes),
            frame_range: self.frame_range(available_bytes),
        }
    }

    fn open(&self, root: &Path) -> Result<(Store, Ring)> {
        let store = Store::open(root, self.frames, BYTES, self.cap_bytes, self.reserve_bytes)?;
        let ring = Ring::new(store.file()?, self.buffers.stride() * self.cameras, BYTES)?;
        ensure!(
            ring.alignment().source != replay_engine::ring::AlignmentSource::Buffered,
            "recording descriptor lost O_DIRECT"
        );
        Ok((store, ring))
    }
}

#[derive(serde::Serialize)]
struct DiskBudget {
    available_bytes: u64,
    shortfall_bytes: u64,
    frame_range: Option<[usize; 2]>,
}

#[derive(serde::Serialize)]
struct FixedBuffers {
    slots: usize,
    pool_bytes: u64,
    memlock_soft_bytes: Option<u64>,
    memlock_shortfall_bytes: u64,
}

impl FixedBuffers {
    fn budget(cameras: usize, buffers: Buffers, limit: Option<u64>) -> Result<Self> {
        let slots = buffers.stride() * cameras;
        let pool_bytes = u64::try_from(Ring::pool_bytes(slots, BYTES)?)?;
        Ok(Self {
            slots,
            pool_bytes,
            memlock_soft_bytes: limit,
            memlock_shortfall_bytes: limit.map_or(0, |bytes| pool_bytes.saturating_sub(bytes)),
        })
    }

    fn current(cameras: usize, buffers: Buffers) -> Result<Self> {
        let limit = rustix::process::getrlimit(rustix::process::Resource::Memlock).current;
        Self::budget(cameras, buffers, limit)
    }
}

pub fn plan(root: &Path, options: &[String]) -> Result<()> {
    let (dual, delay, rest) = Config::layout(options)?;
    let (lag, offset, rest) = Config::lag(rest, delay, true)?;
    ensure!(rest.is_empty(), "{}", crate::USAGE);
    let layout = StoragePlan::configured(1 + usize::from(dual), delay, offset)?;
    let available_bytes = Store::available_bytes(root)
        .context("plan requires an existing directory on a writable filesystem")?;
    let disk = layout.disk(available_bytes);
    let shortfall_bytes = disk.shortfall_bytes;
    // Registration is authoritative: privileges and other pinned pages can
    // make the soft limit alone a poor predictor of success.
    let fixed_buffers = FixedBuffers::current(layout.cameras, layout.buffers)?;
    let shared_memory = Budget::session(&fs::File::open("/dev/shm")?)?;
    println!(
        "{}",
        serde_json::json!({
            "layout":layout,"available_bytes":available_bytes,"shortfall_bytes":shortfall_bytes,
            "frame_range":disk.frame_range,
            "file_size_shortfall_bytes":layout.file_shortfall(),
            "shared_memory":shared_memory,
            "timing":layout.timing(lag,offset),
            "fixed_buffers":fixed_buffers
        })
    );
    layout.check_file_limit()?;
    ensure!(
        shortfall_bytes == 0,
        "recording plus reserve needs {shortfall_bytes} more bytes"
    );
    Ok(())
}

pub fn run(session: &Path, root: &Path, options: &[String]) -> Result<()> {
    Session::validate_path(session)?;
    let config = Config::parse(session, options)?;
    let (dual, delay) = (config.dual, config.delay);
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let count = if dual { 2 } else { 1 };
    let plan = StoragePlan::configured(count, delay, config.offset)?;
    // fallocate past RLIMIT_FSIZE can terminate the process with SIGXFSZ.
    plan.check_file_limit()?;
    let frames = plan.frames_per_camera;
    // Keep the validated readers. An invalid producer must not trigger
    // recording allocation or reclaim a previous session's domain.
    let external = config
        .external
        .as_deref()
        .map(|path| config.open_inputs(path))
        .transpose()?;
    let fault = setting("REPLAY_WITHHOLD", u64::MAX)?;
    let schedules = (0..count)
        .map(|_| config.schedule(&plan))
        .collect::<Result<Vec<_>>>()?;
    let (owner, (store, ring)) = Session::create(session, || plan.open(root))?;
    let domain = owner.domain();
    let inputs = match external {
        Some(inputs) => inputs,
        None => config.open_inputs(&domain)?,
    };
    let mut outputs = Vec::with_capacity(count);
    for output in [PROGRAM, control::PREVIEW].into_iter().take(count) {
        outputs.push(Writer::new(&domain, output)?);
    }
    let mut black = vec![0; BYTES];
    fixture::black(&mut black);
    let control = control::listen(&owner.anchor)?;
    // Allow an independent reader to attach before the first programme frame.
    let epoch = now().checked_add(50).context("MXL clock unavailable")?;
    let mut d = Driver {
        buffers: plan.buffers,
        metrics: Metrics::default(),
        switcher: Switcher::new(delay),
        schedules,
        frames,
        ring,
        store,
        inputs,
        outputs,
        image: if config.external.is_some() {
            Vec::new()
        } else {
            vec![0; BYTES]
        },
        black,
        epoch,
        withhold: (fault != u64::MAX).then_some(fault),
        control,
        log: owner.start_log(epoch)?,
    };
    announce(session, epoch, dual);
    let result = d.drive();
    let telemetry = d.log.finish();
    announce_stop(&d.status());
    result.and(telemetry)
}

fn announce_stop(status: &Status) {
    eprintln!(
        "stopped: epoch={} ticks={} capture_gaps={} misses={} late_outputs={} dropped={} stored={} evicted={}",
        status.epoch,
        status.next,
        status.capture_gaps,
        status.misses,
        status.late_outputs,
        status.dropped,
        status.stored,
        status.evicted
    );
    for (label, health) in ["A", "B"].into_iter().zip(&status.input_health) {
        if let Some(health) = health {
            eprintln!("  {label}: {health}");
        }
    }
}

fn announce(session: &Path, epoch: u64, dual: bool) {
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
        epoch,
        control::SOURCE,
        PROGRAM
    );
}

fn bus_name(bus: Bus) -> &'static str {
    match bus {
        Bus::Programme => "programme",
        Bus::Preview => "preview",
    }
}

pub(crate) fn edit_event(
    status: &Status,
    inflight: usize,
    bus: Bus,
    camera: usize,
    clip: replay_app::schedule::Clip,
    kind: &'static str,
    cue: Option<control::CueTrace>,
) -> Event {
    Event {
        cue,
        camera: Some(camera),
        bus: Some(bus_name(bus)),
        kind,
        tick: status.next,
        source: clip.start,
        due: clip.at,
        finish: clip.finish(),
        detail: clip.end.try_into().expect("recorded session tick"),
        stored: status.stored,
        inflight,
        ..Event::default()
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
        camera: Some(camera),
        kind,
        tick: s.next(),
        source,
        due,
        stored: s.storage.stored(),
        inflight: s.storage.inflight(),
        detail,
        ..Event::default()
    }
}

impl Driver {
    fn status(&self) -> Status {
        let input_history = std::array::from_fn(|i| self.inputs.get(i).map(|v| v.reader.history()));
        let capture_lag = self.schedules[0].capture_lag();
        let publication_offset = self.inputs[0].offset;
        let delay = self.switcher.delay();
        let maximum_lag = (capture_lag != 0).then(|| {
            let limit = maximum_lag(
                input_history
                    .into_iter()
                    .flatten()
                    .map(|h| h.saturating_add(publication_offset)),
                delay,
            );
            assert!(capture_lag <= limit);
            limit
        });
        Status {
            direct_io: self.ring.alignment().into(),
            recording_space: self.store.space().into(),
            input_health: std::array::from_fn(|i| self.inputs.get(i).map(|input| input.health)),
            input_flows: std::array::from_fn(|i| self.inputs.get(i).map(|input| input.flow)),
            input_sources: std::array::from_fn(|i| {
                self.inputs.get(i).and_then(|input| input.source)
            }),
            input_grades: std::array::from_fn(|i| self.inputs.get(i).and_then(|input| input.grade)),
            input_history,
            publication_offset,
            maximum_lag,
            capture_lag,
            delay,
            cameras: self.schedules.len(),
            epoch: self.epoch,
            next: self.schedules[0].next(),
            stored: self.schedules.iter().map(|s| s.storage.stored()).sum(),
            evicted: self.schedules.iter().map(|s| s.storage.evicted()).sum(),
            misses: self.metrics.outputs.iter().map(|o| o.misses).sum(),
            capture_gaps: self.inputs.iter().map(|i| i.health.gaps()).sum(),
            late_outputs: self.metrics.outputs.iter().map(|o| o.late).sum(),
            dropped: self.log.dropped(),
        }
    }
    fn service_control(&mut self, status: &Status) -> Result<bool> {
        let tick = status.next;
        let inflight = self.schedules.iter().map(|s| s.storage.inflight()).sum();
        control::service(
            &self.control,
            &mut self.schedules,
            &mut self.switcher,
            status,
            |bus, camera, clip, kind, cue| {
                self.log
                    .record(edit_event(status, inflight, bus, camera, clip, kind, cue));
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
            self.check_ownership();
            self.poll(false)?;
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
        self.drain_io()?;
        self.check_ownership();
        for schedule in &self.schedules {
            schedule.storage.assert_consistent();
        }
        Ok(())
    }
    // Stop advancing the media clock, but account for the final capture
    // and any short-transfer continuations before closing telemetry.
    fn drain_io(&mut self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            self.check_ownership();
            self.poll(true)?;
            let remaining: usize = self.schedules.iter().map(|s| s.storage.inflight()).sum();
            if remaining == 0 {
                return Ok(());
            }
            let timeout = deadline.saturating_duration_since(Instant::now());
            ensure!(
                !timeout.is_zero(),
                "{remaining} unfinished transfers at shutdown"
            );
            self.ring.wait_io(timeout)?;
        }
    }
    // Check before draining CQEs so even immediately completed operations
    // are checked. No disk index scan: at most 48 fixed buffers per turn.
    fn check_ownership(&self) {
        let mut active = 0;
        for (camera, schedule) in self.schedules.iter().enumerate() {
            let mut writing = 0;
            let stride = self.buffers.stride();
            for local in 0..stride {
                let global = camera * stride + local;
                let expected = schedule.storage.outstanding(local).map(|r| {
                    assert_eq!(r.buffer, local);
                    assert!(r.disk < self.frames);
                    let write = local < self.buffers.writes_per_camera;
                    assert_eq!(write, r.window.is_none());
                    writing += usize::from(write);
                    active += 1;
                    ((camera * self.frames + r.disk) as u64 * BYTES as u64, write)
                });
                assert_eq!(
                    self.ring.transfer(global),
                    expected,
                    "transfer mismatch at {global}"
                );
                assert_eq!(self.metrics.tracking(global), expected.is_some());
            }
            self.inputs[camera].health.check(
                schedule.next().saturating_sub(schedule.capture_lag()),
                writing,
            );
        }
        self.metrics.check(active);
    }
    fn poll(&mut self, draining: bool) -> Result<()> {
        let mut fatal = None;
        let polled_at = Instant::now();
        self.ring.poll(&mut |global, result| {
            let stride = self.buffers.stride();
            let camera = global / stride;
            let slot = global % stride;
            let schedule = &mut self.schedules[camera];
            let r = schedule.storage.complete(slot, result.is_ok());
            let discarded = r.window.is_some()
                && result.is_ok()
                && schedule.storage.ready(r.source) != Some(slot);
            let (io_us, prior_poll_us) = self.metrics.complete(global, result.is_ok(), discarded);
            let detail = result
                .as_ref()
                .err()
                .map(|e| e.raw_os_error().unwrap_or(-1) as i64)
                .unwrap_or(0);
            let kind = match (r.window, result) {
                (None, Ok(())) => {
                    self.inputs[camera].health.record(r.source);
                    if draining {
                        "drained_write"
                    } else {
                        "recorded"
                    }
                }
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
            row.prior_poll_us = prior_poll_us;
            self.log.record(row);
        })?;
        self.metrics.polled(polled_at);
        if let Some(e) = fatal {
            return Err(e).context("recording failed");
        }
        Ok(())
    }
    fn prefetch(&mut self) -> io::Result<()> {
        for (camera, schedule) in self.schedules.iter_mut().enumerate() {
            let partition = Partition {
                buffers: self.buffers,
                camera,
                frames: self.frames,
            };
            for _ in 0..schedule.storage.read_capacity() {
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
            let (camera, out, inserted) = self.switcher.select_with_origin(&self.schedules, bus);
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
                buffers: self.buffers,
                camera,
                frames: self.frames,
            };
            let (kind, source, frame) = match out {
                Output::Black => ("black", 0, self.black.as_slice()),
                Output::Miss { source } => ("miss", source, self.black.as_slice()),
                Output::Frame { buffer, source } => {
                    ("present", source, self.ring.buffer(partition.slot(buffer)))
                }
            };
            writer.publish(target, frame)?;
            let offset = replay_mxl::publication_offset_us(target)?;
            self.metrics.offset[bus as usize].observe(offset);
            let lag = offset / 20_000;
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
            row.reason = self.metrics.outputs[bus as usize].publish(
                schedule.next(),
                camera,
                out,
                lag > 0,
                |n| {
                    let reason =
                        MissReason::diagnose(&schedule.storage, n, self.withhold == Some(n));
                    if reason == MissReason::NotRecorded {
                        row.capture_gap = self.inputs[camera].health.gap_at(n);
                    }
                    (reason, row.capture_gap)
                },
            );
            row.origin = Some(self.metrics.outputs[bus as usize].origin(inserted));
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
                buffers: self.buffers,
                camera,
                frames: self.frames,
            };
            let source = if let Some(writer) = &mut input.camera {
                fixture::generate(
                    &mut self.image,
                    if camera == 0 {
                        target
                    } else {
                        target ^ control::B_MARK
                    },
                );
                writer.publish(target, &self.image)?;
                tick
            } else {
                let Some(previous) = tick.checked_sub(schedule.capture_lag()) else {
                    continue;
                };
                previous
            };
            let mut cause = Gap::WriteBuffer;
            if let Some(buffer) = schedule.storage.write_buffer() {
                let bytes = self.ring.buffer_mut(partition.slot(buffer));
                if input.camera.is_some() {
                    input.reader.read(target, bytes, 5)?;
                } else if !input.reader.try_read(self.epoch + source, bytes)? {
                    let kind = input.health.gap(source, Gap::Input);
                    self.log.record(event(schedule, camera, kind, source, 0, 0));
                    continue;
                }
                if let Some((req, evicted_source)) = schedule.storage.capture_with_eviction(source)
                {
                    assert_eq!(req.buffer, buffer);
                    partition.start(&mut self.ring, &mut self.metrics, req)?;
                    input.health.queue(source);
                    let mut write =
                        event(schedule, camera, "write", source, 0, req.disk.try_into()?);
                    write.evicted_source = evicted_source;
                    self.log.record(write);
                    continue;
                }
                cause = Gap::Disk;
            }
            let kind = input.health.gap(source, cause);
            self.log.record(event(schedule, camera, kind, source, 0, 0));
        }
        Ok(())
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn larger_capture_pool_accounts_for_both_memory_and_disk_reservations() -> Result<()> {
        let plan = |frames| {
            StoragePlan::with_buffers(
                2,
                1500,
                frames,
                20_000_000_000,
                20_000_000_000,
                Buffers {
                    writes_per_camera: 12,
                    feed_ticks: 2,
                },
            )
        };
        assert!(plan(3022).is_err());
        assert_eq!(plan(3024)?.protection_per_camera, 0);
        let layout = plan(3600)?;
        assert_eq!(layout.protection_per_camera, 288);
        assert_eq!(layout.frame_range(u64::MAX), Some([3024, 3600]));
        assert_eq!(layout.timing(0, 0)["delay_range"][1], 1788);
        let pool = FixedBuffers::budget(2, layout.buffers, Some(128 << 20))?;
        assert_eq!(pool.slots, 40);
        assert_eq!(pool.pool_bytes, 221_184_000);
        assert_eq!(pool.memlock_shortfall_bytes, 221_184_000 - (128 << 20));
        Ok(())
    }

    #[test]
    fn thirty_second_dual_delay_respects_each_partition_and_whole_file_budget() -> Result<()> {
        let reserve = 20_000_000_000;
        let cap = 20_000_000_000;
        let mut plan = StoragePlan::new(2, 1500, 3600, cap, reserve)?;
        assert_eq!(plan.recording_bytes, 19_906_560_000);
        assert_eq!(plan.protection_per_camera, 296);
        assert_eq!(plan.frame_range(u64::MAX), Some([3008, 3600]));
        assert_eq!(
            plan.frame_range(plan.required_bytes - 1),
            Some([3008, 3598])
        );
        plan.file_size_soft_bytes = Some(3008 * BYTES as u64 - 1);
        assert_eq!(plan.frame_range(u64::MAX), None);
        assert!(plan.check_file_limit().is_err());
        assert!(StoragePlan::new(2, 1500, 3006, cap, reserve).is_err());
        assert!(StoragePlan::new(2, 1500, 3602, cap, reserve).is_err());
        assert!(StoragePlan::new(1, 0, 1801, cap, reserve).is_err());
        assert!(StoragePlan::new(2, 1500, 3600, 1_000_000_000, reserve).is_err());
        Ok(())
    }

    #[test]
    fn frame_range_preserves_reserve_and_admits_only_complete_camera_sets() -> Result<()> {
        let bytes = BYTES as u64;
        let reserve = 20_000_000_000;
        let dual = StoragePlan::new(2, 25, 160, 171 * bytes, reserve)?;
        assert_eq!(dual.frame_range(reserve - 1), None);
        assert_eq!(dual.frame_range(reserve + 58 * bytes - 1), None);
        assert_eq!(dual.frame_range(reserve + 58 * bytes), Some([58, 58]));
        assert_eq!(dual.frame_range(dual.required_bytes - 1), Some([58, 158]));
        assert_eq!(dual.frame_range(dual.required_bytes), Some([58, 160]));
        assert_eq!(dual.frame_range(u64::MAX), Some([58, 170]));
        let single = StoragePlan::new(1, 0, 5, u64::MAX, reserve)?;
        assert_eq!(single.frame_range(reserve + 5 * bytes), Some([5, 5]));
        assert_eq!(single.frame_range(u64::MAX), Some([5, MAX_FRAMES]));
        Ok(())
    }

    #[test]
    fn publication_offset_moves_the_history_window_but_never_the_output_deadline() -> Result<()> {
        let options = ["--offset", "450", "--lag", "453"].map(String::from);
        let (lag, offset, rest) = Config::lag(&options, 500, true)?;
        assert!(rest.is_empty());
        let layout = StoragePlan::new(2, 500, 1100, 10_000_000_000, 20_000_000_000)?;
        let timing = layout.timing(lag, offset);
        assert_eq!(timing["minimum_history"], 5);
        assert_eq!(timing["delay_range"][0], 455);
        assert!(Config::lag(&options, 454, true).is_err());
        assert!(Config::lag(&options, 500, false).is_err());
        for n in ["450", "451", "0"] {
            assert!(
                Config::lag(
                    &["--offset", n, "--lag", "450"].map(String::from),
                    500,
                    true
                )
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn external_lag_is_limited_by_both_readers_and_the_delayed_feed() {
        for histories in [[10, 6], [6, 10]] {
            assert_eq!(maximum_lag(histories.into_iter(), 0), 4);
            assert_eq!(maximum_lag(histories.into_iter(), 3), 1);
            assert_eq!(maximum_lag(histories.into_iter(), 8), 4);
        }
        assert_eq!(maximum_lag([u64::MAX].into_iter(), 0), MAX_FRAMES as u64);
    }

    #[test]
    fn refuse_ambiguous_inputs_and_session_owned_domains() -> Result<()> {
        let session = tempfile::tempdir_in("/dev/shm")?;
        let domain = tempfile::tempdir_in("/dev/shm")?;
        let parse = |args: &[&str]| {
            Config::parse(
                session.path(),
                &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        };
        let input = domain.path().to_str().unwrap();
        let alias = session.path().join("domain");
        fs::create_dir(&alias)?;
        assert!(parse(&["--input", alias.to_str().unwrap(), CAMERA]).is_err());
        assert!(parse(&["--input", input, "not-a-flow"]).is_err());
        assert!(parse(&["--dual", "--input", input, CAMERA]).is_err());
        assert!(parse(&["--dual", "--input", input, CAMERA, CAMERA]).is_err());
        assert!(parse(&["--dual", "--delay", "5", "--lag", "3"]).is_err());
        assert!(
            parse(&[
                "--dual",
                "--delay",
                "2",
                "--input",
                input,
                CAMERA,
                control::CAMERA_B
            ])
            .is_err()
        );
        let config = parse(&["--input", input, CAMERA])?;
        assert_eq!(config.external.as_deref(), Some(domain.path()));
        Ok(())
    }
    #[test]
    fn restart_reclaims_only_owned_domain_before_space_check_and_preserves_logs_on_refusal()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let domain = path.join("domain");
        let log = path.join("events.jsonl");
        fs::create_dir(&domain)?;
        fs::write(domain.join("old-grain"), b"old")?;
        fs::write(&log, b"previous run")?;
        assert!(Session::prepare(path, false, || panic!("unmarked session")).is_err());
        assert!(domain.join("old-grain").exists());
        fs::File::create_new(path.join(".replay-session-v1"))?;
        let error = Session::prepare(path, false, || {
            assert!(!domain.exists());
            anyhow::bail!("simulated space shortage")
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "simulated space shortage");
        assert_eq!(fs::read(&log)?, b"previous run");
        Session::prepare(path, false, || Ok(()))?;
        assert!(domain.is_dir());
        assert_eq!(fs::read(&log)?, b"previous run");
        Ok(())
    }

    #[test]
    fn allocation_failure_preserves_previous_session_and_releases_lock() -> Result<()> {
        let dir = tempfile::tempdir_in("/dev/shm")?;
        let path = dir.path();
        fs::remove_dir(path)?;
        let fail = || -> Result<()> {
            assert!(fs::File::open(path)?.try_lock().is_err());
            anyhow::bail!("storage refused")
        };
        let refuse = || {
            let error = Session::create(path, fail)
                .err()
                .expect("allocation failed");
            assert_eq!(error.to_string(), "storage refused");
        };
        refuse();
        assert_eq!(fs::read_dir(path)?.count(), 1);
        let domain = path.join("domain");
        fs::create_dir(&domain)?;
        fs::write(domain.join("grain"), b"old")?;
        fs::write(path.join("events.jsonl"), b"log")?;
        drop(UnixDatagram::bind(path.join("control"))?);
        refuse();
        fs::File::open(path)?.try_lock()?;
        let spare = path.join("events.jsonl.1");
        symlink("events.jsonl", &spare)?;
        assert!(Session::create(path, || -> Result<()> { panic!("invalid segment") }).is_err());
        assert!(Session::has_socket(path)?);
        assert_eq!(fs::read(spare)?, b"log");
        assert_eq!(fs::read(domain.join("grain"))?, b"old");
        Ok(())
    }

    #[test]
    fn failed_spare_rename_restores_previous_files_or_absence() -> Result<()> {
        for existing in [false, true] {
            let dir = tempfile::tempdir_in("/dev/shm")?;
            let owner = Session {
                anchor: dir.path().to_owned(),
                lock: fs::File::open(dir.path())?,
                restarting: true,
            };
            fs::create_dir(owner.domain())?;
            let staged = fs::File::open(owner.domain())?;
            let [current, spare] = SEGMENTS.map(|name| dir.path().join(name));
            if existing {
                fs::write(&current, b"previous")?;
            }
            fs::write(&spare, b"retained")?;
            // Leave the staged spare missing to fail after the first rename.
            let first = owner.domain().join(SEGMENTS[0]);
            fs::write(&first, b"new")?;
            let error = owner.install_logs(&staged).unwrap_err();
            assert_eq!(error.to_string(), "install spare telemetry segment");
            assert_eq!(fs::read(&first)?, b"new");
            assert_eq!(fs::read(&spare)?, b"retained");
            assert_eq!(current.try_exists()?, existing);
            if existing {
                assert_eq!(fs::read(&current)?, b"previous");
            }
        }
        Ok(())
    }

    #[test]
    fn restart_checks_both_segments_before_replacing_previous_diagnostics() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let owner = Session {
            anchor: path.to_owned(),
            lock: fs::File::open(path)?,
            restarting: true,
        };
        let current = path.join("events.jsonl");
        let spare = path.join("events.jsonl.1");
        fs::create_dir(owner.domain())?;
        fs::write(&current, b"previous run")?;
        symlink(&current, &spare)?;
        assert!(owner.start_log(123).is_err());
        assert_eq!(fs::read(&current)?, b"previous run");
        assert!(spare.is_symlink());
        fs::remove_file(&spare)?;
        fs::write(&spare, b"old segment")?;
        // Force failure after only the first new descriptor opens.
        let staged_spare = owner.domain().join("events.jsonl.1");
        fs::File::create_new(&staged_spare)?;
        assert!(owner.start_log(123).is_err());
        assert_eq!(fs::read(&current)?, b"previous run");
        assert_eq!(fs::read(&spare)?, b"old segment");
        fs::remove_file(staged_spare)?;
        fs::remove_file(owner.domain().join("events.jsonl"))?;
        let log = owner.start_log(123)?;
        assert!(fs::read_dir(owner.domain())?.next().is_none());
        log.record(Event::default());
        drop(log);
        let row: serde_json::Value = serde_json::from_slice(&fs::read(current)?)?;
        assert_eq!(row["seq"], 0);
        assert_eq!(row["epoch"], 123);
        assert_eq!(fs::metadata(spare)?.len(), 0);
        Ok(())
    }

    #[test]
    fn public_control_path_must_fit_even_when_descriptor_alias_is_short() {
        let root = Path::new("/dev/shm");
        // Linux sun_path has 108 bytes including the terminating NUL.
        assert!(Session::validate_path(&root.join("a".repeat(90))).is_ok());
        assert!(Session::validate_path(&root.join("a".repeat(91))).is_err());
        assert!(Session::validate_path(&root.join("é".repeat(46))).is_err());
    }

    #[test]
    fn restart_rejects_non_socket_control_before_reclaiming_the_domain() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        fs::File::create_new(path.join(".replay-session-v1"))?;
        let control = path.join("control");
        let domain = path.join("domain");
        fs::create_dir(&domain)?;
        fs::write(domain.join("old"), b"grain")?;
        fs::write(&control, b"preserve")?;
        assert!(Session::prepare(path, false, || Ok(())).is_err());
        assert_eq!(fs::read(&control)?, b"preserve");
        fs::remove_file(&control)?;
        symlink(domain.join("old"), &control)?;
        assert!(Session::prepare(path, false, || Ok(())).is_err());
        assert_eq!(fs::read(&control)?, b"grain");
        fs::remove_file(&control)?;
        drop(UnixDatagram::bind(&control)?);
        Session::prepare(path, false, || Ok(()))?;
        assert!(!control.try_exists()? && !domain.join("old").try_exists()?);
        Ok(())
    }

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
            assert!(
                Session::create(Path::new(&name), || -> Result<()> {
                    panic!("allocated for alias")
                })
                .is_err()
            );
        }
        assert_eq!(fs::read(log)?, b"preserve");
        fs::remove_file(alias.path())?;
        Ok(())
    }

    #[test]
    fn startup_and_cleanup_follow_the_locked_directory_after_rename() -> Result<()> {
        let session = tempfile::tempdir_in("/dev/shm")?;
        let moved = tempfile::tempdir_in("/dev/shm")?;
        let path = session.path();
        fs::remove_dir(path)?;
        let (owner, ()) = Session::create(path, || Ok(()))?;
        assert!(
            Session::create(path, || -> Result<()> {
                panic!("allocated for busy session")
            })
            .is_err()
        );
        fs::rename(path, moved.path())?;
        fs::create_dir_all(path.join("domain"))?;
        fs::write(path.join("control"), b"preserve")?;
        let socket = control::listen(&owner.anchor)?;
        let client = UnixDatagram::unbound()?;
        client.send_to(b"test", moved.path().join("control"))?;
        assert_eq!(socket.recv(&mut [0; 4])?, 4);
        drop(socket);
        let log = Log::new(&owner.lock, 42)?;
        log.record(Event::default());
        drop(log);
        assert!(!path.join("events.jsonl").exists());
        assert!(!fs::read(moved.path().join("events.jsonl"))?.is_empty());
        {
            let mut writer = Writer::new(&owner.domain(), PROGRAM)?;
            let mut reader = Reader::new(&moved.path().join("domain"), PROGRAM)?;
            let mut image = vec![0; BYTES];
            let index = now();
            fixture::generate(&mut image, index);
            writer.publish(index, &image)?;
            image.fill(0);
            assert!(reader.try_read(index, &mut image)?);
            fixture::verify(&image, Some(index))?;
            assert!(fs::read_dir(path.join("domain"))?.next().is_none());
        }
        drop(owner);
        assert!(!moved.path().join("domain").exists());
        assert!(path.join("domain").is_dir());
        assert_eq!(fs::read(path.join("control"))?, b"preserve");
        Ok(())
    }
}
