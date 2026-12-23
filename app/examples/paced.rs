//! Offline, paced private rendering. Optional isolated MXL programme loopback.
#[path = "paced/disk.rs"]
mod disk;
#[path = "common/loopback.rs"]
mod loopback;
#[path = "paced/private.rs"]
mod private;
#[cfg(feature = "bridge")]
#[path = "paced/proxies.rs"]
mod proxies;
use anyhow::{Context, Result, ensure};
use replay_pipeline::{
    Budget, Decision, Plan,
    rehearsal::{A, ArrivalTrace, B, FRAMES, TraceInputs},
    renders::{Blocked, Lease, Pool},
};
use replay_processing::{clf, v210::FRAME_BYTES};
use serde_json::json;
use std::{
    io::Read,
    path::Path,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_millis(20);
const FIRST: u64 = 499;
const PAUSES: [u64; 2] = [35, 60];
const INSERT: std::ops::Range<usize> = 100..103;
type Pixels = Vec<u8>;
type Clip = Vec<Pixels>;

struct Grade {
    first: clf::Transform,
    second: Option<clf::Transform>,
    alternate: Option<clf::Transform>,
}

impl Grade {
    fn load(first: &Path, then: Option<&Path>, switch: bool) -> Result<Self> {
        let first = clf::load(first)?;
        let second = then.map(clf::load).transpose()?;
        ensure!(
            second.as_ref().is_none_or(|t| t.id != first.id),
            "choose distinct ProcessList IDs"
        );
        let (second, alternate) = if switch {
            (None, second)
        } else {
            (second, None)
        };
        Ok(Self {
            first,
            second,
            alternate,
        })
    }

    fn frame(&self, version: u128, src: &[u8], dst: &mut [u8]) -> Result<()> {
        if version == 2 {
            return self
                .alternate
                .as_ref()
                .context("missing alternate grade")?
                .frame(src, dst);
        }
        ensure!(version == 1, "unknown transform version");
        match &self.second {
            Some(next) => self.first.frame_then(next, src, dst),
            None => self.first.frame(src, dst),
        }
    }

    // Independent full-frame stage boundary outside the timed path.
    fn reference(&self, input: &[u8]) -> Result<Pixels> {
        let mut dst = vec![0; FRAME_BYTES];
        self.first.frame(input, &mut dst)?;
        if let Some(next) = &self.second {
            let mut final_frame = vec![0; FRAME_BYTES];
            next.frame(&dst, &mut final_frame)?;
            return Ok(final_frame);
        }
        Ok(dst)
    }
}

struct Job {
    input: Option<std::sync::Arc<Pixels>>,
    lease: Lease<Pixels>,
    plan: Plan,
    sent: Instant,
}

struct Completion {
    job: Job,
    finished: Instant,
    result: Result<()>,
}

struct Worker {
    send: SyncSender<Job>,
    done: Receiver<Completion>,
    busy: bool,
}

fn worker<'a>(
    scope: &'a thread::Scope<'a, '_>,
    transform: &'a Grade,
    inputs: &'a [Clip; 2],
    from_disk: bool,
    wake: Option<SyncSender<()>>,
) -> Worker {
    let (send, jobs) = sync_channel::<Job>(1);
    let (reply, done) = sync_channel(1);
    scope.spawn(move || {
        while let Ok(mut job) = jobs.recv() {
            let camera = usize::from(job.plan.production.flow == B.production);
            let clip = &inputs[camera];
            let at = usize::try_from(job.plan.production.timestamp)
                .expect("bounded fixture timestamp")
                % clip.len();
            let src = if from_disk {
                job.input.as_deref().expect("independent disk input")
            } else {
                &clip[at]
            };
            let result = transform.frame(job.plan.decision.transform, src, job.lease.pixels_mut());
            let finished = Instant::now();
            if reply
                .send(Completion {
                    job,
                    finished,
                    result,
                })
                .is_err()
            {
                break;
            }
            // One wake covers all completed workers. Never block on a stale wake.
            if let Some(wake) = &wake {
                let _ = wake.try_send(());
            }
        }
    });
    Worker {
        send,
        done,
        busy: false,
    }
}

struct Trial {
    private: private::Inputs,
    switch_grade: bool,
    disk: Option<disk::Disk>,
    trace: Option<TraceInputs>,
    output: Option<loopback::Loopback>,
    refills: usize,
    edit: u64,
    budget: Budget,
    pause: u64,
    pool: Pool<Pixels>,
    plans: Vec<Plan>,
    sent: Vec<bool>,
    margin_us: Vec<Option<i64>>,
    missed: Vec<usize>,
    costs: Vec<u128>,
    discarded: usize,
    retired: usize,
    late: usize,
    peak: usize,
    wake_us: u128,
    handoff_us: u128,
    overrun: Vec<usize>,
}

fn plan(budget: Budget, index: usize, edit: Option<u64>, switch_grade: bool) -> Result<Plan> {
    let revised = edit.is_some();
    let pair = if revised && !switch_grade { B } else { A };
    let timestamp = index as u64;
    let decision = Decision {
        source: pair.source,
        timestamp,
        presentation: FIRST + 1 + timestamp,
        transform: if revised && switch_grade { 2 } else { 1 },
        revision: u64::from(revised),
    };
    budget
        .plan(edit.unwrap_or(0), pair, decision)
        .map_err(|e| anyhow::anyhow!("{e:?}"))
}

impl Trial {
    fn new(
        eager: u64,
        pause: u64,
        process: u64,
        notice: u64,
        frames: usize,
        switch_grade: bool,
    ) -> Result<Self> {
        ensure!((150..=3000).contains(&frames), "expected 150–3000 frames");
        ensure!(
            (1..=16).contains(&process) && (process + 2..=50).contains(&notice),
            "render ticks must be 1–16 and notice must be render ticks + 2 through 50"
        );
        let budget = Budget {
            read: 1,
            process,
            publish: 1,
            eager,
        };
        let slots = usize::try_from(eager + process)?;
        Ok(Self {
            switch_grade,
            private: private::Inputs::new(0, 0),
            disk: None,
            trace: None,
            output: None,
            refills: 0,
            edit: FIRST + INSERT.start as u64 + 1 - notice,
            budget,
            pause,
            pool: Pool::new((0..slots).map(|_| vec![0; FRAME_BYTES])),
            plans: (0..frames)
                .map(|i| plan(budget, i, None, switch_grade))
                .collect::<Result<_>>()?,
            sent: vec![false; frames],
            margin_us: vec![None; frames],
            missed: Vec::with_capacity(frames),
            costs: Vec::with_capacity(frames + INSERT.len()),
            discarded: 0,
            retired: 0,
            late: 0,
            peak: 0,
            wake_us: 0,
            handoff_us: 0,
            overrun: Vec::with_capacity(frames),
        })
    }

    fn revise(&mut self) -> Result<()> {
        let start = self.plans[INSERT.start].decision.presentation;
        self.discarded = self.pool.invalidate(start..start + INSERT.len() as u64);
        for i in INSERT {
            self.plans[i] = plan(self.budget, i, Some(self.edit), self.switch_grade)?;
            self.sent[i] = false;
            self.margin_us[i] = None;
        }
        self.private.reserve(&self.plans);
        Ok(())
    }

    fn dispatch(&mut self, tick: u64, workers: &mut [Worker], between: bool) -> Result<()> {
        if PAUSES
            .iter()
            .any(|&offset| (FIRST + offset..FIRST + offset + self.pause).contains(&tick))
        {
            return Ok(());
        }
        let mut idle = workers.iter_mut().filter(|w| !w.busy);
        // Only inspect the bounded range between latest and earliest starts.
        // A revised plan can open later, never earlier than the original.
        let last = tick + self.budget.process;
        let start = usize::try_from(last.saturating_sub(FIRST))?;
        let end = usize::try_from((last + self.budget.eager + 1).saturating_sub(FIRST))?
            .min(self.plans.len());
        if start >= end {
            return Ok(());
        }
        for (sent, &plan) in self.sent[start..end]
            .iter_mut()
            .zip(&self.plans[start..end])
        {
            // Eligibility stays tick-clocked even if direct I/O finishes early.
            let warm = self.private.pinned(plan);
            if *sent
                || tick < plan.earliest + u64::from(!warm)
                || tick + u64::from(between) > plan.delivery
                || (!warm && self.disk.as_ref().is_some_and(|d| !d.ready(plan)))
                || self
                    .trace
                    .as_ref()
                    .is_some_and(|t| !t.ready(plan.production))
            {
                continue;
            }
            let Some(w) = idle.next() else { break };
            let lease = match self.pool.start(plan, plan.production) {
                Ok(lease) => lease,
                Err(Blocked::Full) => break,
                Err(e) => anyhow::bail!("invalid dispatch: {e:?}"),
            };
            let sent_at = Instant::now();
            let input = self
                .disk
                .as_mut()
                .map(|d| self.private.acquire(plan, d))
                .transpose()?;
            w.send
                .try_send(Job {
                    input,
                    lease,
                    plan,
                    sent: sent_at,
                })
                .map_err(|_| anyhow::anyhow!("worker unavailable"))?;
            w.busy = true;
            self.refills += usize::from(between);
            *sent = true;
        }
        Ok(())
    }

    fn collect(
        &mut self,
        workers: &mut [Worker],
        clock: &impl Fn(u64) -> Instant,
        drain: bool,
    ) -> Result<()> {
        for w in workers.iter_mut().filter(|w| w.busy) {
            let completion = if drain {
                w.done.recv_timeout(Duration::from_secs(2))?
            } else {
                match w.done.try_recv() {
                    Ok(c) => c,
                    Err(std::sync::mpsc::TryRecvError::Empty) => continue,
                    Err(e) => return Err(e.into()),
                }
            };
            w.busy = false;
            let Completion {
                job,
                finished,
                result,
            } = completion;
            let boundary = clock(job.plan.render_by);
            let timely = finished <= boundary;
            let i = usize::try_from(job.plan.production.timestamp)?;
            if self.plans[i] == job.plan {
                self.margin_us[i] = Some(if timely {
                    i64::try_from(boundary.duration_since(finished).as_micros())?
                } else {
                    -i64::try_from(finished.duration_since(boundary).as_nanos().div_ceil(1000))?
                });
            }
            self.costs
                .push(finished.duration_since(job.sent).as_micros());
            self.late += usize::from(!timely);
            let kept = self
                .pool
                .complete(job.lease, timely && result.is_ok())
                .map_err(|_| anyhow::anyhow!("foreign lease"))?;
            self.retired += usize::from(!kept);
            result?;
        }
        Ok(())
    }

    fn run(
        &mut self,
        workers: &mut [Worker],
        reference: &[Clip; 2],
        inputs: &[Clip; 2],
        start: Instant,
        wake: Option<&Receiver<()>>,
    ) -> Result<serde_json::Value> {
        let begin = self.plans[0].earliest;
        let clock = |t: u64| start + PERIOD * u32::try_from(t - begin).unwrap();
        for tick in begin..FIRST + self.plans.len() as u64 {
            let due = clock(tick);
            thread::sleep(due.saturating_duration_since(Instant::now()));
            self.wake_us = self.wake_us.max(due.elapsed().as_micros());
            // This picture was already staged on the previous tick. Do
            // not put the next two ingest copies in front of its clock.
            if tick > FIRST
                && let Some(output) = &mut self.output
            {
                output.publish(usize::try_from(tick - FIRST - 1)?)?;
            }
            self.pool.advance_to(tick);
            if let Some(d) = &mut self.disk {
                d.advance(tick, inputs, due)?;
            }
            if let Some(t) = &mut self.trace {
                t.advance(tick)
                    .map_err(|e| anyhow::anyhow!("arrival clock: {e:?}"))?;
            }
            if tick == self.edit {
                self.revise()?;
            }
            self.collect(workers, &clock, false)?;
            if tick >= FIRST {
                let i = usize::try_from(tick - FIRST)?;
                self.verify(i, due, reference)?;
            }
            self.peak = self.peak.max(self.pool.ready());
            if due.elapsed() < PERIOD {
                self.dispatch(tick, workers, false)?;
            }
            if let Some(t) = &mut self.trace {
                t.submit(&self.plans, &self.sent)
                    .map_err(|e| anyhow::anyhow!("arrival plan: {e:?}"))?;
            }
            if let Some(d) = &mut self.disk {
                d.submit(tick, &self.plans, &self.sent, &self.private)?;
            }
            if let Some(wake) = wake {
                let next = due + PERIOD;
                while let Some(left) = next.checked_duration_since(Instant::now()) {
                    if wake.recv_timeout(left).is_err() {
                        break;
                    }
                    self.collect(workers, &clock, false)?;
                    if Instant::now() < next {
                        self.dispatch(tick, workers, true)?;
                    }
                }
            }
        }
        if let Some(output) = &mut self.output {
            thread::sleep(
                clock(FIRST + self.plans.len() as u64).saturating_duration_since(Instant::now()),
            );
            output.publish(self.plans.len() - 1)?;
        }
        self.collect(workers, &clock, true)?;
        self.finish(workers.len())
    }

    fn finish(&mut self, workers: usize) -> Result<serde_json::Value> {
        let mut report = self.report(workers)?;
        if let Some(d) = &mut self.disk {
            report["disk"] = d.finish()?;
            report["disk"]["private"] = self.private.report();
            ensure!(
                d.copies() + self.private.hits() == self.costs.len(),
                "missing disk input"
            );
        }
        if let Some(t) = &self.trace {
            report["arrival_trace"] = json!({
                "latest_read_age":self.plans[0].latest_dispatch,
                "pressure_ticks":t.pressure_ticks(),
                "recorded_at":self.plans.iter().map(|p|t.recorded(p.production)).collect::<Vec<_>>(),
            });
        }
        Ok(report)
    }

    fn report(&mut self, workers: usize) -> Result<serde_json::Value> {
        self.costs.sort_unstable();
        let n = self.costs.len();
        let mut not_started = Vec::new();
        let mut late = Vec::new();
        let mut unavailable = Vec::new();
        for &i in &self.missed {
            match self.margin_us[i] {
                None => not_started.push(i),
                Some(v) if v < 0 => late.push(i),
                Some(_) => unavailable.push(i),
            }
        }
        Ok(json!({
            "schema": "replay-paced-1", "hz": 50, "insert": [INSERT.start, INSERT.end],
            "edit_offset": self.edit-FIRST, "pause_offsets": PAUSES,
            "between_tick_starts": self.refills,
            "offline": true, "workers": workers, "lead": self.budget.eager, "render_ticks":self.budget.process,
            "pause_ticks": self.pause, "frames": self.plans.len(), "missed": self.missed,
            "misses_by_stage": {"not_started":not_started, "late":late, "unavailable":unavailable},
            "finish_margin_us": &self.margin_us[..],
            "hq_clean":self.missed.is_empty() && self.overrun.is_empty(),
            "verified": self.plans.len() - self.missed.len(), "jobs": n, "invalidated": self.discarded,
            "unkept_completions": self.retired, "finished_late": self.late,
            "peak_ready": self.peak, "max_wake_us": self.wake_us,
            "max_verified_us_after_handoff": self.handoff_us,
            "verification_overran_presentation": self.overrun,
            "job_p95_us": (n>0).then(||self.costs[(n*95).div_ceil(100)-1]), "job_max_us": self.costs.last()
        }))
    }

    fn verify(&mut self, i: usize, due: Instant, reference: &[Clip; 2]) -> Result<()> {
        let plan = self.plans[i];
        let Some(pixels) = self.pool.handoff_mut(plan) else {
            self.missed.push(i);
            if let Some(output) = &mut self.output {
                output.stage(i, None)?;
            }
            return Ok(());
        };
        let revised = INSERT.contains(&i);
        ensure!(
            plan.production.timestamp == i as u64
                && plan.production.flow
                    == if revised && !self.switch_grade {
                        B.production
                    } else {
                        A.production
                    }
                && plan.decision.transform == if revised && self.switch_grade { 2 } else { 1 }
                && plan.decision.revision == u64::from(revised)
                && pixels == &reference[usize::from(revised)][i % reference[0].len()],
            "wrong picture at {i}"
        );
        if let Some(output) = &mut self.output {
            output.stage(i, Some(pixels))?;
        }
        let elapsed = due.elapsed();
        self.handoff_us = self.handoff_us.max(elapsed.as_micros());
        if elapsed >= PERIOD {
            self.overrun.push(i);
        }
        Ok(())
    }
}

fn clip(path: &Path, count: usize) -> Result<Clip> {
    ensure!((1..=8).contains(&count), "loop length must be 1–8 frames");
    let mut input = std::fs::File::open(path)?;
    ensure!(
        input.metadata()?.len() == (count * FRAME_BYTES) as u64,
        "expected exactly {count} 1080p v210 frames"
    );
    (0..count)
        .map(|_| {
            let mut pixels = vec![0; FRAME_BYTES];
            input.read_exact(&mut pixels)?;
            Ok(pixels)
        })
        .collect()
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    run(&args)
}

fn load_trace(file: &Path) -> Result<TraceInputs> {
    let mut bytes = Vec::new();
    std::fs::File::open(file)?
        .take(16385)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16384, "arrival trace exceeds 16 KiB");
    let rows: Vec<[Option<u16>; 2]> = serde_json::from_slice(&bytes)?;
    let trace: &ArrivalTrace = rows
        .as_slice()
        .try_into()
        .context("expected 200 A/B arrival pairs")?;
    Ok(TraceInputs::new(trace))
}

struct ProxyLoad<'a> {
    lanes: usize,
    directory: Option<&'a Path>,
}

fn proxy_lanes(extra: &[std::ffi::OsString]) -> Result<ProxyLoad<'_>> {
    match extra {
        [] => Ok(ProxyLoad {
            lanes: 0,
            directory: None,
        }),
        [mode, n, rest @ ..] if mode == "--proxy-lanes" && cfg!(feature = "bridge") => {
            let n = n.to_str().context("expected lane count")?.parse()?;
            ensure!(matches!(n, 2 | 4 | 8), "choose 2, 4 or 8 proxy lanes");
            let directory = match rest {
                [] => None,
                [flag, path] if flag == "--iso-dir" => Some(Path::new(path)),
                _ => anyhow::bail!("expected --iso-dir DIRECTORY"),
            };
            Ok(ProxyLoad {
                lanes: n,
                directory,
            })
        }
        _ => anyhow::bail!("expected --proxy-lanes 2|4|8 with --features bridge"),
    }
}

fn disk_path(
    args: &[std::ffi::OsString],
    traced: bool,
) -> Result<(&[std::ffi::OsString], Option<disk::Source<'_>>)> {
    match args {
        [flag, dir, rest @ ..] if flag == "--disk" || flag == "--rolling" => {
            let (rest, depth) = match rest {
                [key, n, tail @ ..] if key == "--retain" => (
                    tail,
                    n.to_str().context("invalid retention")?.parse::<usize>()?,
                ),
                _ => (rest, 0),
            };
            ensure!(depth <= 24, "retain 0–24 private inputs");
            ensure!(
                !traced,
                "choose recorded disk inputs or a simulated arrival trace"
            );
            Ok((
                rest,
                Some(disk::Source {
                    root: Path::new(dir),
                    rolling: flag == "--rolling",
                    depth,
                }),
            ))
        }
        _ => Ok((args, None)),
    }
}

fn run(args: &[std::ffi::OsString]) -> Result<()> {
    let (args, require_clean) = match args {
        [rest @ .., flag] if flag == "--require-clean" => (rest, true),
        args => (args, false),
    };
    let (args, mxl) = match args {
        [rest @ .., flag] if flag == "--mxl-loopback" => (rest, true),
        args => (args, false),
    };
    let [clf, a, b, workers, lead, pause, extra @ ..] = args else {
        anyhow::bail!(
            "usage: paced FILE.clf A.v210 B.v210 WORKERS LEAD PAUSE [--loop 1..8] [--then SECOND.clf | --switch-grade ALTERNATE.clf] [--render-ticks 1..16] [--notice 3..50] [--frames 150..3000 | --arrivals TRACE.json] [--disk DIR | --rolling DIR] [--retain 0..24] [--refill] [--proxy-lanes 2|4|8 [--iso-dir DIR]] [--mxl-loopback] [--require-clean]"
        );
    };
    let parse = |arg: &std::ffi::OsStr| -> Result<u64> {
        Ok(arg.to_str().context("expected integer")?.parse()?)
    };
    let workers = usize::try_from(parse(workers)?)?;
    let (lead, pause) = (parse(lead)?, parse(pause)?);
    let (extra, count) = match extra {
        [flag, n, rest @ ..] if flag == "--loop" => (rest, usize::try_from(parse(n)?)?),
        _ => (extra, 1),
    };
    let (extra, then, switch) = match extra {
        [flag, file, rest @ ..] if flag == "--then" || flag == "--switch-grade" => {
            (rest, Some(Path::new(file)), flag == "--switch-grade")
        }
        _ => (extra, None, false),
    };
    let (extra, render) = match extra {
        [flag, n, rest @ ..] if flag == "--render-ticks" => (rest, parse(n)?),
        _ => (extra, 5),
    };
    let (extra, notice) = match extra {
        [flag, n, rest @ ..] if flag == "--notice" => (rest, parse(n)?),
        _ => (extra, 10),
    };
    let (extra, frames, trace) = match extra {
        [flag, n, rest @ ..] if flag == "--frames" => (rest, usize::try_from(parse(n)?)?, None),
        [flag, path, rest @ ..] if flag == "--arrivals" => {
            (rest, FRAMES, Some(load_trace(path.as_ref())?))
        }
        _ => (extra, 150, None),
    };
    let (extra, disk) = disk_path(extra, trace.is_some())?;
    let (extra, refill) = match extra {
        [flag, rest @ ..] if flag == "--refill" => (rest, true),
        _ => (extra, false),
    };
    let lanes = proxy_lanes(extra)?;
    ensure!(
        (1..=8).contains(&workers) && lead <= 24 && pause <= 20,
        "workers 1–8, lead 0–24, pause 0–20"
    );
    let transform = Grade::load(clf.as_ref(), then, switch)?;
    let inputs = [clip(a.as_ref(), count)?, clip(b.as_ref(), count)?];
    let mut trial = Trial::new(lead, pause, render, notice, frames, switch)?;
    trial.trace = trace;
    trial.disk = disk
        .map(|source| {
            trial.private = private::Inputs::new(workers, source.depth);
            disk::Disk::record(source, &inputs, &trial.plans)
        })
        .transpose()?;
    let report = measure(&mut trial, &transform, &inputs, workers, lanes, refill, mxl)?;
    println!("{report}");
    ensure!(
        !require_clean || report["clean"] == true,
        "paced deadline check failed"
    );
    Ok(())
}

fn references(transform: &Grade, inputs: &[Clip; 2]) -> Result<[Clip; 2]> {
    let grade = |clip: &Clip| {
        clip.iter()
            .map(|frame| transform.reference(frame))
            .collect::<Result<Clip>>()
    };
    let changed = if let Some(alt) = &transform.alternate {
        inputs[0]
            .iter()
            .map(|frame| {
                let mut dst = vec![0; FRAME_BYTES];
                alt.frame(frame, &mut dst)?;
                Ok(dst)
            })
            .collect::<Result<Clip>>()?
    } else {
        grade(&inputs[1])?
    };
    let reference = [grade(&inputs[0])?, changed];
    ensure!(
        reference[0].iter().zip(&reference[1]).all(|(a, b)| a != b),
        "choose distinct graded pictures at each timestamp"
    );
    Ok(reference)
}

fn measure(
    trial: &mut Trial,
    transform: &Grade,
    inputs: &[Clip; 2],
    workers: usize,
    load: ProxyLoad<'_>,
    refill: bool,
    mxl: bool,
) -> Result<serde_json::Value> {
    let reference = references(transform, inputs)?;
    let preroll = FIRST - trial.plans[0].earliest;
    #[cfg(feature = "bridge")]
    let cameras = (load.lanes > 0)
        .then(|| proxies::prepare(inputs, load.directory))
        .transpose()?;
    let lanes = load.lanes;
    if mxl {
        trial.output = Some(loopback::Ready::new(trial.plans.len(), false)?.start(preroll, None)?);
    }
    let start = trial.output.as_ref().map(|o| o.start);
    let mut report = thread::scope(|scope| {
        let (wake, events) = sync_channel(1);
        let events = refill.then_some(&events);
        let mut team = (0..workers)
            .map(|_| {
                worker(
                    scope,
                    transform,
                    inputs,
                    trial.disk.is_some(),
                    refill.then(|| wake.clone()),
                )
            })
            .collect::<Vec<_>>();
        if lanes > 0 {
            #[cfg(feature = "bridge")]
            return proxies::run(
                lanes,
                cameras.as_ref().unwrap(),
                trial.plans.len(),
                preroll,
                start,
                |start| trial.run(&mut team, &reference, inputs, start, events),
            );
            #[cfg(not(feature = "bridge"))]
            unreachable!();
        }
        trial.run(
            &mut team,
            &reference,
            inputs,
            start.unwrap_or_else(Instant::now),
            events,
        )
    })?;
    if let Some(o) = &trial.output {
        report["mxl"] = o.report();
    }
    let clean = report["hq_clean"] == true
        && report["disk"]["rolling"]["clean"] != false
        && (lanes == 0 || report["proxies"]["clean"] == true)
        && (!mxl || report["mxl"]["clean"] == true);
    report["clean"] = json!(clean);
    report["refill"] = json!(refill);
    report["loop_frames"] = json!(inputs[0].len());
    if lanes > 0 {
        report["proxies"]["input_files"] = json!(if load.directory.is_some() { 8 } else { 2 });
    }
    describe_grade(transform, &mut report);
    Ok(report)
}

fn describe_grade(transform: &Grade, report: &mut serde_json::Value) {
    let stage = |t: &clf::Transform| json!({"id":t.id,"description":t.description(),"edge":t.edge(),"clipping":t.clipping.token()});
    report["grade_insert"] = json!(transform.alternate.as_ref().map(stage));
    report["process_list"] = json!(
        (transform.second.is_none() && transform.alternate.is_none())
            .then_some(&transform.first.id)
    );
    report["stages"] = json!(
        std::iter::once(&transform.first)
            .chain(&transform.second)
            .map(stage)
            .collect::<Vec<_>>()
    );
}
