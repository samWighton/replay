//! Local byte-copy experiment, not a recorder backend. Eight synthetic
//! inputs, two rotating reads, a deliberately short volatile history.
use anyhow::{Result, ensure};
use replay_mxl::BYTES;
#[path = "ram_window/angles.rs"]
mod angles;
#[path = "ram_window/mxl.rs"]
mod mxl;
#[path = "ram_window/rows.rs"]
mod rows;
use std::{
    hint::black_box,
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};

const CAMERAS: usize = 8;
const SLOTS: usize = 16;
const MAX_EXTRA: usize = 48;
const DELAY: usize = 12;
// Five minutes at 50 Hz. The high field of the 10-bit stamp remains
// <=570, and the sixteen history slots do not scale with trial length.
const MAX_TURNS: usize = 15_000;
const MAX_OFFSET: u64 = 1500;
const MAX_GRADE_LEAD: usize = 50;
const CUT_INTERVAL: usize = 25;
// Keep rotating the same read pairs, alternating the member that
// supplies programme on each visit. Camera IDs are zero based.
const PROGRAMME_CYCLE: [usize; CAMERAS] = [0, 2, 4, 6, 1, 3, 5, 7];
const PERIOD: Duration = Duration::from_millis(20);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Rotation {
    #[default]
    All,
    Ab,
    Cd,
    Ef,
    Gh,
    Edited(replay_pipeline::AngleCut<usize>),
    Sequence(replay_pipeline::AngleSequence<usize, 2>),
}

impl Rotation {
    fn cycle(self) -> [usize; CAMERAS] {
        let a = match self {
            Self::All | Self::Edited(_) | Self::Sequence(_) => return PROGRAMME_CYCLE,
            Self::Ab => 0,
            Self::Cd => 2,
            Self::Ef => 4,
            Self::Gh => 6,
        };
        [a, a + 1, a, a + 1, a, a + 1, a, a + 1]
    }
    fn camera(self, read: usize) -> usize {
        if let Some(i) = read.checked_sub(DELAY)
            && let Some((id, _)) = match self {
                Self::Edited(cut) => cut.select(i as u64),
                Self::Sequence(seq) => seq.select(i as u64),
                _ => None,
            }
        {
            return id;
        }
        self.cycle()[(read / CUT_INTERVAL) % CAMERAS]
    }
    fn edit(self) -> Option<(usize, u64, usize)> {
        if let Self::Sequence(seq) = self {
            let (at, b) = seq.changes()[0];
            return Some((seq.first(), at, b));
        }
        let Self::Edited(cut) = self else {
            return None;
        };
        let [a, b] = cut.angles();
        Some((a, cut.change(), b))
    }
    fn second_cut(self) -> Option<(u64, usize)> {
        match self {
            Self::Sequence(seq) => Some(seq.changes()[1]),
            _ => None,
        }
    }
}

struct Camera {
    rotation: Rotation,
    id: usize,
    input: Vec<u8>,
    ring: Vec<Arc<Vec<u8>>>,
    replacements: Vec<Option<Replacement>>,
    early_pending: usize,
    reclaimed: usize,
    output: Vec<u8>,
    reads: usize,
    partner_views: usize,
    invalid: usize,
}

#[derive(Clone)]
struct Replacement {
    early: bool,
    spare: Arc<Vec<u8>>,
    pool_index: usize,
}

impl Camera {
    fn pattern(id: usize) -> Vec<u8> {
        let mut input = vec![0; BYTES];
        replay_app::fixture::generate(&mut input, id as u64);
        input
    }
    fn new(id: usize) -> Self {
        Self::with_history(id, 0)
    }
    fn with_history(id: usize, extra: usize) -> Self {
        Self::with_input(id, extra, Self::pattern(id), true)
    }
    fn with_input(id: usize, extra: usize, input: Vec<u8>, copy_output: bool) -> Self {
        assert!(extra <= 23 + mxl::MAX_CLIP);
        let slots = SLOTS + extra;
        Self {
            rotation: Rotation::All,
            id,
            input,
            ring: (0..slots).map(|_| Arc::new(vec![0xff; BYTES])).collect(),
            replacements: vec![None; slots],
            early_pending: 0,
            reclaimed: 0,
            output: if copy_output {
                vec![0xff; BYTES]
            } else {
                Vec::new()
            },
            reads: 0,
            partner_views: 0,
            invalid: 0,
        }
    }
    // Three legal 10-bit samples in a little-endian v210 word, on
    // both the first and the last line. Unique for every trial tick.
    fn tag(tick: usize, id: usize) -> [u8; 4] {
        let tick = u32::try_from(tick).unwrap();
        let id = u32::try_from(id).unwrap();
        ((64 + id) | ((64 + (tick & 255)) << 10) | ((512 + (tick >> 8)) << 20)).to_le_bytes()
    }
    fn stamp(input: &mut [u8], tick: usize, id: usize) {
        let stamp = Self::tag(tick, id);
        let n = stamp.len();
        let last = input.len() - n;
        input[..n].copy_from_slice(&stamp);
        input[last..].copy_from_slice(&stamp);
    }
    fn copy(&mut self, tick: usize) {
        Self::stamp(&mut self.input, tick, self.id);
        let slot = tick % self.ring.len();
        Arc::get_mut(&mut self.ring[slot])
            .unwrap()
            .copy_from_slice(black_box(&self.input));
        self.select(tick, false, None);
    }
    fn destination(&mut self, slot: usize) -> &mut [u8] {
        if let Some(spare) = self.replacements[slot].take() {
            self.early_pending -= usize::from(spare.early);
            self.ring[slot] = spare.spare;
        }
        Arc::get_mut(&mut self.ring[slot]).expect("capture cell still leased")
    }
    fn lend(&mut self, slot: usize, pool_index: usize, spare: &mut Arc<Vec<u8>>, early: bool) {
        assert!(self.replacements[slot].is_none());
        // Reserve a replacement before lending the picture. It stays
        // readable for the full history window, even after an early return.
        self.early_pending += usize::from(early);
        self.replacements[slot] = Some(Replacement {
            early,
            pool_index,
            spare: std::mem::replace(spare, self.ring[slot].clone()),
        });
    }
    // Called by the sole capture owner under the existing input-pool
    // lock. Two references means only this ring and that pool still
    // own the original. Drafts, active workers and queued revisions
    // each keep another reference, so retain the spare in those cases.
    fn reclaim(&mut self, pool: &mut [Arc<Vec<u8>>]) {
        if self.early_pending == 0 {
            return;
        }
        for (original, reserved) in self.ring.iter().zip(&mut self.replacements) {
            let Some(entry) = reserved.as_ref() else {
                continue;
            };
            if entry.early && Arc::strong_count(original) == 2 {
                let pooled = &mut pool[entry.pool_index];
                assert!(Arc::ptr_eq(original, pooled));
                *pooled = reserved.take().unwrap().spare;
                self.reclaimed += 1;
                self.early_pending -= 1;
            }
        }
    }
    fn selected(&self, tick: usize) -> bool {
        tick >= DELAY && self.id / 2 == self.rotation.camera(tick) / 2
    }
    fn select(&mut self, tick: usize, loan: bool, reference: Option<&[u8]>) {
        if self.selected(tick) {
            let source = tick - DELAY;
            self.select_at(source, source % self.ring.len(), loan, reference);
        }
    }
    fn select_at(&mut self, source: usize, slot: usize, loan: bool, reference: Option<&[u8]>) {
        let original = &self.ring[slot];
        let got = if loan {
            original.as_slice()
        } else {
            self.output.copy_from_slice(original);
            black_box(self.output.as_slice())
        };
        self.invalid += usize::from(!Self::matches(got, source, self.id, reference));
        self.reads += 1;
    }
    fn matches(got: &[u8], source: usize, id: usize, reference: Option<&[u8]>) -> bool {
        let expected = Self::tag(source, id);
        let n = expected.len();
        got[..n] == expected
            && got[BYTES - n..] == expected
            && reference.is_none_or(|r| rows::matches(got, r, n))
    }
    fn verify<'a>(
        &self,
        end: usize,
        valid: &[bool],
        original: impl Fn(usize) -> &'a [u8],
    ) -> usize {
        assert_eq!(self.invalid, 0);
        let mut checked = 0;
        let slots = self.ring.len();
        assert_eq!(valid.len(), slots);
        for tick in end - slots..end {
            if !valid[tick % slots] {
                continue;
            }
            let expected = Self::tag(tick, self.id);
            let n = expected.len();
            let got = &self.ring[tick % slots];
            assert_eq!(&got[..n], &expected);
            assert_eq!(&got[BYTES - n..], &expected);
            assert!(got[n..BYTES - n] == original(tick)[n..BYTES - n]);
            checked += 1;
        }
        checked
    }
}

#[test]
fn reclaim_only_returns_the_unused_spare_after_the_last_worker_releases() {
    let mut camera = Camera::new(0);
    camera.copy(0);
    camera.copy(1);
    let mut pool = vec![Arc::new(vec![0; BYTES]), Arc::new(vec![1; BYTES])];
    let spares = [pool[0].as_ptr(), pool[1].as_ptr()];
    camera.lend(0, 1, &mut pool[1], true);
    camera.lend(1, 0, &mut pool[0], true);
    assert_eq!(camera.early_pending, 2);
    let draft = pool[1].clone();
    let revision = draft.clone();
    drop(draft);
    camera.reclaim(&mut pool);
    assert_eq!(camera.reclaimed, 1);
    assert!(camera.replacements[0].is_some());
    assert_eq!(pool[0].as_ptr(), spares[0]);
    assert_eq!(camera.ring[1][..4], Camera::tag(1, 0));
    drop(revision);
    camera.reclaim(&mut pool);
    camera.reclaim(&mut pool);
    assert_eq!(camera.reclaimed, 2);
    assert_eq!(pool[1].as_ptr(), spares[1]);
    assert_eq!(camera.destination(0)[..4], Camera::tag(0, 0));
    camera.lend(0, 1, &mut pool[1], true);
    let slow = pool[1].clone();
    camera.destination(0).fill(0);
    camera.reclaim(&mut pool);
    assert_eq!(slow[..4], Camera::tag(0, 0));
    assert_eq!(camera.reclaimed, 2);
    assert_eq!(camera.early_pending, 0);
}

#[test]
fn retained_checks_cover_both_transfers_and_interior_bytes_after_wrap() {
    let mut c = Camera::with_history(2, 4);
    let reference = c.input.clone();
    for i in 0..=20 {
        c.copy(i);
    }
    c.select(20 + DELAY, false, Some(&reference));
    c.select(20 + DELAY, true, Some(&reference));
    assert_eq!(c.invalid, 0);
    c.destination(0)[BYTES / 2] ^= 1;
    c.select(20 + DELAY, false, Some(&reference));
    c.select(20 + DELAY, true, Some(&reference));
    assert_eq!(c.invalid, 2);
}

#[test]
fn missed_turn_does_not_exempt_the_rest_of_a_wrapped_camera_ring() {
    let mut camera = Camera::new(0);
    let end = SLOTS + 3;
    let mut valid = [true; SLOTS];
    for tick in 0..end {
        if tick == SLOTS + 1 {
            valid[tick % SLOTS] = false;
        } else {
            camera.copy(tick);
        }
    }
    // Cell 1 still contains the old picture. Only that cell is exempt.
    assert_eq!(camera.verify(end, &valid, |_| &camera.input), SLOTS - 1);
    camera.destination(0)[BYTES / 2] ^= 1;
    assert!(std::panic::catch_unwind(|| camera.verify(end, &valid, |_| &camera.input)).is_err());
}

#[test]
fn extended_trial_has_unique_legal_camera_stamps() {
    let mut seen = std::collections::HashSet::new();
    for tick in 0..MAX_TURNS {
        for id in 0..CAMERAS {
            let stamp = u32::from_le_bytes(Camera::tag(tick, id));
            assert_eq!(stamp >> 30, 0);
            assert!(
                [0, 10, 20]
                    .iter()
                    .all(|shift| (64..=940).contains(&((stamp >> shift) & 1023)))
            );
            assert!(seen.insert(stamp));
        }
    }
}

fn trial(cameras: &mut [Camera], workers: usize, count: usize) -> Result<()> {
    let start = Barrier::new(workers + 1);
    let done = Barrier::new(workers + 1);
    let mut finish = Vec::with_capacity(count);
    let mut work = Vec::with_capacity(count);
    let mut misses = Vec::with_capacity(count);
    thread::scope(|scope| {
        for shard in cameras.chunks_mut(CAMERAS / workers) {
            scope.spawn(|| {
                for tick in 0..SLOTS + count {
                    start.wait();
                    for camera in shard.iter_mut() {
                        camera.copy(tick);
                    }
                    done.wait();
                }
            });
        }
        for _ in 0..SLOTS {
            start.wait();
            done.wait();
        }
        let mut due = Instant::now() + PERIOD;
        for i in 0..count {
            thread::sleep(due.saturating_duration_since(Instant::now()));
            let begin = Instant::now();
            start.wait();
            done.wait();
            let end = Instant::now();
            work.push((end - begin).as_micros());
            finish.push((end - due).as_micros());
            due += PERIOD;
            if end >= due {
                misses.push(i);
            }
        }
    });
    for camera in cameras.iter() {
        assert_eq!(
            camera.verify(SLOTS + count, &[true; SLOTS], |_| &camera.input),
            SLOTS
        );
    }
    let reads: usize = cameras.iter().map(|c| c.reads).sum();
    ensure!(reads == 2 * (count + SLOTS - DELAY), "incorrect read count");
    work.sort_unstable();
    finish.sort_unstable();
    let p95 = (95 * count).div_ceil(100) - 1;
    println!(
        "{}",
        serde_json::json!({
            "synthetic":true,"workers":workers,"frames":count,"slots_per_input":SLOTS,
            "bytes_per_turn":(CAMERAS+2)*BYTES,"late_turns":misses,
            "work_us":{"median":work[count/2],"p95":work[p95],"max":work[count-1]},
            "finish_us":{"median":finish[count/2],"p95":finish[p95],"max":finish[count-1]},
        })
    );
    Ok(())
}

fn grade_deadline(args: &[String]) -> Result<(&[String], Option<usize>, u64)> {
    let (args, lead) = match args {
        [rest @ .., flag, n] if flag == "--grade-lead" => {
            let ticks = n.parse::<usize>()?;
            ensure!(
                (12..=MAX_GRADE_LEAD).contains(&ticks),
                "expected 12–50 grade ticks"
            );
            (rest, Some(ticks))
        }
        rest => (rest, None),
    };
    let budget = lead.unwrap_or(12) as u64 * 20_000;
    let (args, reserve_us) = match args {
        [rest @ .., flag, n] if flag == "--reserve-us" => {
            let us = n.parse::<u64>()?;
            ensure!(
                (1..budget).contains(&us),
                "expected positive grade service below {budget} us"
            );
            (rest, us)
        }
        rest => (rest, 0),
    };
    Ok((args, lead, reserve_us))
}

fn worker_cpus(list: &str, lanes: usize) -> Result<Vec<usize>> {
    let mut cpus = Vec::with_capacity(lanes);
    for id in list.split(':') {
        let cpu = id.parse::<usize>()?;
        ensure!(
            cpu < rustix::thread::CpuSet::MAX_CPU && !cpus.contains(&cpu) && cpus.len() < lanes,
            "expected one distinct logical CPU per worker"
        );
        cpus.push(cpu);
    }
    ensure!(cpus.len() == lanes, "expected one logical CPU per worker");
    Ok(cpus)
}

#[test]
fn affinity_is_an_explicit_one_to_one_worker_mapping() {
    assert_eq!(worker_cpus("5:0:2", 3).unwrap(), [5, 0, 2]);
    for invalid in ["2:2", "2", "0:1:2", "0:", "-1:0", "0:999999"] {
        assert!(worker_cpus(invalid, 2).is_err());
    }
}

#[test]
fn output_delay_injection_requires_programme_and_is_bounded() {
    let args = ["--programme", "--programme-slip-us", "40000"].map(String::from);
    assert!(programme_options(&args[1..]).is_err());
    assert_eq!(
        programme_options(&args[..1]).unwrap().1,
        Some(mxl::OutputTiming::Phase(0))
    );
    assert_eq!(
        programme_options(&args).unwrap().1,
        Some(mxl::OutputTiming::CutSlip(40000))
    );
    let mut invalid = args;
    invalid[2] = "40001".into();
    assert!(programme_options(&invalid).is_err());
    invalid[1] = "--programme-phase-us".into();
    invalid[2] = "20000".into();
    assert!(programme_options(&invalid).is_err());
    invalid[2] = "12000".into();
    assert_eq!(
        programme_options(&invalid).unwrap().1,
        Some(mxl::OutputTiming::Phase(12000))
    );
}

fn programme_options(args: &[String]) -> Result<(&[String], Option<mxl::OutputTiming>)> {
    let (args, slip) = option(args, "--programme-slip-us");
    let (args, phase) = option(args, "--programme-phase-us");
    ensure!(
        slip.is_none() || phase.is_none(),
        "choose a programme phase or a cut slip, not both"
    );
    let timing = match slip {
        Some(value) => {
            let us = value.parse()?;
            ensure!(
                (1..=40_000).contains(&us),
                "expected 1–40000 us programme slip"
            );
            mxl::OutputTiming::CutSlip(us)
        }
        None => {
            let us = phase.unwrap_or("0").parse()?;
            ensure!(us < 20_000, "programme phase must be inside one tick");
            mxl::OutputTiming::Phase(us)
        }
    };
    match args {
        [rest @ .., flag] if flag == "--programme" => Ok((rest, Some(timing))),
        _ if slip.is_some() || phase.is_some() => {
            anyhow::bail!("programme timing requires --programme")
        }
        _ => Ok((args, None)),
    }
}

#[test]
fn timed_look_requires_a_nonempty_source_interval_and_a_grade() {
    let args = [
        "--grade",
        "4",
        "base.clf",
        "--look",
        "13:38",
        "alternate.clf",
        "--loan",
        "--programme",
    ]
    .map(String::from);
    let (rest, grade) = grade_options(&args).unwrap();
    assert!(rest.is_empty());
    let (range, path) = grade.unwrap().look.unwrap();
    assert!(range.contains(&13) && range.contains(&37) && !range.contains(&38));
    assert_eq!(path, std::path::Path::new("alternate.clf"));
    let mut revised = args.to_vec();
    revised.splice(6..6, ["--revise-after".into(), "7".into()]);
    let (rest, grade) = grade_options(&revised).unwrap();
    assert!(rest.is_empty());
    assert_eq!(grade.unwrap().revise_after, Some(7));
    revised.drain(3..6);
    assert!(grade_options(&revised).is_err());
    assert!(grade_options(&args[3..6]).is_err());
    for interval in ["0:5", "14:14", "30:29", "12", "23:-1"] {
        let mut invalid = args.clone();
        invalid[4] = interval.into();
        assert!(grade_options(&invalid).is_err());
    }
}

type Look<'a> = (std::ops::Range<usize>, &'a std::path::Path);

fn look_options(args: &[String]) -> Result<(&[String], Option<Look<'_>>)> {
    let [rest @ .., flag, interval, path] = args else {
        return Ok((args, None));
    };
    if flag != "--look" {
        return Ok((args, None));
    }
    let (start, end) = interval
        .split_once(':')
        .ok_or_else(|| anyhow::anyhow!("expected --look START:END FILE.clf"))?;
    let range = start.parse::<usize>()?..end.parse::<usize>()?;
    ensure!(
        range.start > 0 && !range.is_empty(),
        "expected 0 < look start < return"
    );
    Ok((rest, Some((range, std::path::Path::new(path)))))
}

fn grade_priority(args: &[String]) -> Result<(&[String], i32, u64)> {
    let (args, nice) = match args {
        [rest @ .., flag, n] if flag == "--grade-nice" => {
            let inc = n.parse::<i32>()?;
            ensure!(
                (1..=19).contains(&inc),
                "expected positive grade nice increment 1–19"
            );
            (rest, inc)
        }
        rest => (rest, 0),
    };
    let (args, quiet_us) = match args {
        [rest @ .., flag, n] if flag == "--quiet-us" => {
            let us = n.parse::<u64>()?;
            ensure!(
                (1..=6000).contains(&us),
                "expected 1–6000 us for grade quiet time"
            );
            (rest, us)
        }
        rest => (rest, 0),
    };
    Ok((args, nice, quiet_us))
}

struct Output {
    programme: Option<mxl::OutputTiming>,
    proof: Option<usize>,
    return_us: Option<(u64, u64)>,
}

fn sample_window(n: &str) -> Result<(u64, u64)> {
    let (start, end) = n.split_once(':').unwrap_or((n, n));
    Ok((start.parse()?, end.parse()?))
}

#[test]
fn return_wait_ends_on_the_presentation_clock() {
    let mut args = ["--programme", "--return-us", "8000:12000", "--proof", "213"].map(String::from);
    let (rest, output) = output_options(&args).unwrap();
    assert!(rest.is_empty());
    assert_eq!(output.return_us, Some((8000, 12000)));
    assert_eq!(output.proof, Some(213));
    assert!(output_options(&args[1..3]).is_err());
    args[2] = "0".into();
    assert_eq!(output_options(&args).unwrap().1.return_us, Some((0, 0)));
    for invalid in ["1:0", "19999:20000", "20000", "1:2:3"] {
        args[2] = invalid.into();
        assert!(output_options(&args).is_err());
    }
}

fn output_options(args: &[String]) -> Result<(&[String], Output)> {
    let (args, proof) = option(args, "--proof");
    let (args, monitor) = option(args, "--return-us");
    let (args, programme) = programme_options(args)?;
    ensure!(
        proof.is_none() || programme.is_some(),
        "--proof requires --programme"
    );
    let return_us = monitor.map(sample_window).transpose()?;
    ensure!(
        return_us.is_none_or(|(t, end)| programme.is_some() && t <= end && end < 20_000),
        "--return-us requires --programme and 0 <= START <= UNTIL < 20000 us"
    );
    Ok((
        args,
        Output {
            programme,
            proof: proof.map(str::parse).transpose()?,
            return_us,
        },
    ))
}

fn grade_options(args: &[String]) -> Result<(&[String], Option<mxl::GradeConfig<'_>>)> {
    let (args, output) = output_options(args)?;
    let (args, loan) = match args {
        [rest @ .., flag] if flag == "--loan" => (rest, true),
        rest => (rest, false),
    };
    let (args, lead, reserve_us) = grade_deadline(args)?;
    let (args, nice, quiet_us) = grade_priority(args)?;
    let (args, cpus) = match args {
        [rest @ .., flag, list] if flag == "--grade-cpus" => (rest, Some(list)),
        rest => (rest, None),
    };
    let cancel_drafts = args.last().is_some_and(|arg| arg == "--cancel-drafts");
    let args = if cancel_drafts {
        &args[..args.len() - 1]
    } else {
        args
    };
    let (args, revise_after) = option(args, "--revise-after");
    ensure!(
        !cancel_drafts || revise_after.is_some(),
        "--cancel-drafts requires --revise-after"
    );
    let (args, look) = look_options(args)?;
    ensure!(
        revise_after.is_none() || look.is_some(),
        "--revise-after requires --look"
    );
    let has_look = look.is_some();
    let (args, grading) = match args {
        [rest @ .., flag, n, path] if flag == "--grade" => {
            let lanes = n.parse::<usize>()?;
            ensure!((1..=12).contains(&lanes), "expected 1–12 grade workers");
            (
                rest,
                Some(mxl::GradeConfig {
                    proof: output.proof,
                    return_us: output.return_us,
                    cancel_drafts,
                    revise_after: revise_after.map(|n| n.parse()).transpose()?,
                    look,
                    cpus: cpus.map(|list| worker_cpus(list, lanes)).transpose()?,
                    loan,
                    lead: lead.unwrap_or(12),
                    lanes,
                    path: std::path::Path::new(path),
                    programme: output.programme,
                    quiet_us,
                    reserve_us,
                    nice,
                }),
            )
        }
        rest => (rest, None),
    };
    ensure!(
        (output.programme.is_none()
            && !has_look
            && !loan
            && cpus.is_none()
            && lead.is_none()
            && quiet_us == 0
            && reserve_us == 0
            && nice == 0)
            || grading.is_some(),
        "grade timing and --programme require --grade WORKERS FILE.clf"
    );
    Ok((args, grading))
}

fn hq_phase(args: &[String]) -> Result<(&[String], mxl::Phase<'static>)> {
    Ok(match args {
        [rest @ .., flag, n] if flag == "--hq-phase-us" => {
            let (publish, capture) = n.split_once(':').unwrap_or((n, n));
            (
                rest,
                mxl::Phase {
                    publish: publish.parse()?,
                    capture: capture.parse()?,
                    ..Default::default()
                },
            )
        }
        rest => (rest, mxl::Phase::default()),
    })
}

fn validate_lag(lag: u64, offset: u64, paired_clips: bool, count: usize) -> Result<()> {
    ensure!(
        offset <= MAX_OFFSET && (offset == 0 || paired_clips),
        "HQ offset requires --paired-clips and at most 1500 ticks"
    );
    ensure!(
        (offset + 1..=offset + 3).contains(&lag),
        "expected MXL lag 1–3 ticks after publication"
    );
    ensure!(
        lag + ((DELAY + MAX_GRADE_LEAD + 1) as u64) < count as u64,
        "increase turn count for overlap with delayed output"
    );
    Ok(())
}

#[test]
fn sampling_is_relative_to_publication_and_must_overlap_the_proxy_window() {
    assert!(validate_lag(1451, 1450, true, 3000).is_ok());
    for (lag, offset, paired, n) in [
        (1, 1450, true, 3000),
        (1450, 1450, true, 3000),
        (1454, 1450, true, 3000),
        (1451, 1450, false, 3000),
        (1451, 1450, true, 1500),
        (u64::MAX, u64::MAX, true, 3000),
    ] {
        assert!(validate_lag(lag, offset, paired, n).is_err());
    }
}

fn fixture_mode(args: &[String]) -> Result<(&[String], mxl::Mode<'_>, mxl::Phase<'static>)> {
    let (args, capture_first) = match args {
        [rest @ .., flag] if flag == "--capture-first" => (rest, true),
        rest => (rest, false),
    };
    let (args, span) = option(args, "--hq-spread-us");
    let (args, mut phase) = hq_phase(args)?;
    phase.capture_first = capture_first;
    if let Some(span) = span {
        phase.spread = span.parse()?;
        ensure!(phase.spread > 0, "expected positive HQ spread");
    }
    let args = match args {
        [rest @ .., flag, value] if flag == "--cut-slip-us" => {
            phase.cut_slip_us = value.parse()?;
            ensure!(
                (1..=40_000).contains(&phase.cut_slip_us),
                "expected 1–40000 µs of extra HQ delay at cuts"
            );
            rest
        }
        rest => rest,
    };
    let (args, mode) = match args {
        [rest @ .., flag] if flag == "--paired" => (rest, mxl::Mode::Independent),
        [rest @ .., flag] if flag == "--shared" => (rest, mxl::Mode::Shared),
        [rest @ .., flag, dir] if flag == "--shared-clips" => {
            (rest, mxl::Mode::Clips(std::path::Path::new(dir)))
        }
        [rest @ .., flag, dir] if flag == "--shared-rows" => {
            (rest, mxl::Mode::Rows(std::path::Path::new(dir)))
        }
        [rest @ .., flag, dir] if flag == "--paired-clips" => {
            (rest, mxl::Mode::PairedClips(std::path::Path::new(dir)))
        }
        rest => (rest, mxl::Mode::Hq),
    };
    let args = match args {
        [rest @ .., flag, value] if flag == "--offset" => {
            phase.offset = value.parse()?;
            ensure!(phase.offset > 0, "expected positive HQ offset");
            rest
        }
        rest => rest,
    };
    ensure!(
        phase.cut_slip_us == 0 || matches!(mode, mxl::Mode::PairedClips(_)),
        "--cut-slip-us requires --paired-clips"
    );
    let args = retention_options(args, mode, &mut phase)?;
    Ok((args, mode, phase))
}

fn retention_options<'a>(
    args: &'a [String],
    mode: mxl::Mode<'_>,
    phase: &mut mxl::Phase<'_>,
) -> Result<&'a [String]> {
    let args = match args {
        [rest @ .., flag] if flag == "--hold-first" => {
            phase.hold = true;
            rest
        }
        rest => rest,
    };
    let (args, pair) = option(args, "--read-pair");
    phase.rotation = match pair {
        None => Rotation::All,
        Some("AB") => Rotation::Ab,
        Some("CD") => Rotation::Cd,
        Some("EF") => Rotation::Ef,
        Some("GH") => Rotation::Gh,
        _ => anyhow::bail!("expected --read-pair AB, CD, EF or GH"),
    };
    let args = match args {
        [rest @ .., flag] if flag == "--check-reads" => {
            phase.check_reads = true;
            rest
        }
        rest => rest,
    };
    let (args, extra) = option(args, "--retain-extra");
    if let Some(value) = extra {
        phase.extra = value.parse()?;
        ensure!(
            (1..=MAX_EXTRA).contains(&phase.extra) && mode.motion() && phase.offset == 0,
            "--retain-extra requires 1–48 additional ticks, motion clips and no publication offset"
        );
    }
    ensure!(
        !phase.check_reads || phase.extra > 0,
        "--check-reads requires --retain-extra E before it"
    );
    ensure!(
        pair.is_none() || phase.extra > 0,
        "--read-pair requires --retain-extra E"
    );
    ensure!(
        !phase.hold || phase.check_reads,
        "--hold-first requires --check-reads"
    );
    Ok(args)
}

#[test]
fn full_read_checks_require_captured_clips_and_bounded_history() {
    let args = |s: &str| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    let good = args("--mxl 2 --retain-extra 48 --check-reads --paired-clips bank");
    let (rest, _, phase) = fixture_mode(&good).unwrap();
    assert_eq!(rest, ["--mxl", "2"]);
    assert!(phase.check_reads);
    assert_eq!(phase.extra, 48);
    let shared = args("--retain-extra 1 --check-reads --shared-clips bank");
    let (_, mode, phase) = fixture_mode(&shared).unwrap();
    assert!(phase.check_reads);
    assert_eq!(proxy_count(Some("8"), mode, 4).unwrap(), Some(8));
    assert!(proxy_count(Some("2"), mode, 4).is_err());
    for bad in [
        "--read-pair AB --paired-clips bank",
        "--retain-extra 1 --hold-first --paired-clips bank",
        "--retain-extra 1 --read-pair AC --paired-clips bank",
        "--check-reads --paired-clips bank",
        "--retain-extra 0 --check-reads --paired-clips bank",
        "--retain-extra 49 --paired-clips bank",
        "--retain-extra 1 --check-reads --shared",
        "--retain-extra 1 --shared-clips bank --cut-slip-us 20000",
        "--retain-extra 1 --check-reads --offset 2 --paired-clips bank",
    ] {
        assert!(fixture_mode(&args(bad)).is_err(), "{bad}");
    }
}

#[test]
fn fixed_reads_keep_both_members_active_and_cut_on_the_same_ticks() {
    for (i, pair) in ["AB", "CD", "EF", "GH"].into_iter().enumerate() {
        let args =
            format!("--retain-extra 48 --check-reads --read-pair {pair} --paired-clips bank");
        let args = args
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let (rest, _, phase) = fixture_mode(&args).unwrap();
        assert!(rest.is_empty() && phase.check_reads);
        for source in 0..400 {
            let read = source + DELAY;
            assert_eq!(phase.rotation.camera(read), 2 * i + read / 25 % 2);
        }
    }
}

fn option<'a>(args: &'a [String], key: &str) -> (&'a [String], Option<&'a str>) {
    match args {
        [rest @ .., flag, value] if flag == key => (rest, Some(value)),
        rest => (rest, None),
    }
}

fn proxy_count(value: Option<&str>, mode: mxl::Mode, workers: usize) -> Result<Option<usize>> {
    let count = value.map(str::parse).transpose()?;
    ensure!(
        count.is_none_or(|n| mode.motion() && matches!(n, 1 | 2 | 4 | 8) && n >= workers),
        "--proxy-shards requires motion clips and 1/2/4/8 shards, at least as many as HQ"
    );
    Ok(count)
}

fn pause(
    value: Option<&str>,
    mode: mxl::Mode,
    workers: usize,
    sampling: bool,
    count: usize,
) -> Result<Option<mxl::Slip>> {
    let Some(value) = value else { return Ok(None) };
    ensure!(
        mode.shared_motion() && workers == CAMERAS && sampling,
        "--proxy-slip needs shared clips, eight proxy workers and desk sampling"
    );
    mxl::Slip::parse(value, count).map(Some)
}

const USAGE: &str = "usage: ram_window WORKERS TURNS [--mxl LAG [--paired|--shared|\
    [--offset D|[--replay-at TURN[:SOURCE[:LENGTH]] [--mark-after TICKS] [--replay-speed half|quarter[:IN:OUT] [--share-grades]] [--replay-cut FROM:AFTER:TO[:AFTER:LAST] \
    [--recut FROM:AFTER:TO[:AFTER:LAST]:NOTICE] [--omit-hq CAMERA:SOURCE]]] \
    --retain-extra TICKS [--check-reads] [--read-pair AB|CD|EF|GH] [--hold-first]] \
    (--shared-clips DIR|--shared-rows DIR|--paired-clips DIR [--cut-slip-us US])] \
    [--hq-phase-us PUBLISH[:CAPTURE]] [--hq-spread-us SPAN] [--capture-first] \
    [--proxy-slip CAMERA:SOURCE:TICKS|CAMERA:SOURCE:STARTus] [--proxy-shards COUNT] \
    [--proxy-cpus ID:ID:...] [--hq-cpus PUB:CAP:...] [--desk-us START[:UNTIL]] \
    [--grade WORKERS FILE.clf [--look START:END FILE.clf [--revise-after TICKS \
    [--cancel-drafts]]] [--grade-cpus ID:ID:...] [--quiet-us N] [--grade-nice INC] \
    [--reserve-us N] [--grade-lead TICKS] [--loan] [--programme \
    [--programme-slip-us US|--programme-phase-us US] [--return-us START[:UNTIL]] \
    [--proof SOURCE]]]]";

fn experiment_flags(
    phase: &mut mxl::Phase<'_>,
    mode: mxl::Mode<'_>,
    grading: Option<&mxl::GradeConfig<'_>>,
    lag: u64,
    desk: bool,
) -> Result<()> {
    let loan = grading.is_some_and(|g| g.loan);
    if let Some(flag) = std::env::var_os("REPLAY_WINDOW_ROLLING_PROXIES") {
        ensure!(
            flag == "1" && desk,
            "REPLAY_WINDOW_ROLLING_PROXIES=1 requires --desk-us"
        );
        phase.rolling_proxies(lag, grading.and_then(|g| g.proof))?;
    }
    if let Some(flag) = std::env::var_os("REPLAY_WINDOW_DECISION_PROXIES") {
        ensure!(
            flag == "1" && desk && std::env::var_os("REPLAY_WINDOW_DECISION_SOCKET").is_some(),
            "REPLAY_WINDOW_DECISION_PROXIES=1 requires --desk-us and a local decision socket"
        );
    }
    ensure!(
        std::env::var_os("REPLAY_WINDOW_DECISION_SOCKET").is_none() || phase.proposal.is_some(),
        "external decision needs --recut"
    );
    phase.rolling_loans =
        std::env::var_os("REPLAY_WINDOW_ROLLING_LOANS").as_deref() == Some("1".as_ref());
    if std::env::var_os("REPLAY_WINDOW_AUDIT_MARK").as_deref() == Some("1".as_ref()) {
        phase.audit_mark()?;
    }
    ensure!(
        !phase.rolling_loans || (phase.mark_after > 0 && loan),
        "rolling loans require --mark-after and --loan"
    );
    phase.keep_last_grade =
        std::env::var_os("REPLAY_WINDOW_KEEP_GRADE").as_deref() == Some("1".as_ref());
    ensure!(
        !phase.keep_last_grade || phase.share_grades,
        "saved grades need --share-grades"
    );
    phase.view_partner =
        std::env::var_os("REPLAY_WINDOW_VIEW_PARTNER").as_deref() == Some("1".as_ref());
    ensure!(
        !phase.view_partner || phase.check_reads,
        "partner views need --check-reads"
    );
    phase.prefault_hq = std::env::var_os("REPLAY_WINDOW_PREFAULT").as_deref() == Some("1".as_ref());
    phase.latest_proxy =
        std::env::var_os("REPLAY_WINDOW_LATEST_PROXY").as_deref() == Some("1".as_ref());
    ensure!(
        !phase.latest_proxy || mode.shared_motion(),
        "latest proxy needs --shared-clips or --shared-rows"
    );
    Ok(())
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let (args, grading) = grade_options(&args)?;
    let (args, desk) = option(args, "--desk-us");
    let desk = desk.map(sample_window).transpose()?;
    let (args, hq_cpus) = option(args, "--hq-cpus");
    let (args, proxy_cpus) = option(args, "--proxy-cpus");
    let (args, proxy_shards) = option(args, "--proxy-shards");
    let (args, proxy_slip) = option(args, "--proxy-slip");
    let (args, mode, mut phase) = fixture_mode(args)?;
    let (args, replay) = angles::options(args)?;
    let (args, lag) = match args {
        [rest @ .., flag, n] if flag == "--mxl" => (rest, Some(n.parse::<u64>()?)),
        rest => (rest, None),
    };
    let [workers, count] = args else {
        anyhow::bail!("{USAGE}")
    };
    let workers = workers.parse()?;
    let count = count.parse()?;
    ensure!(
        matches!(workers, 1 | 2 | 4 | 8) && (100..=MAX_TURNS).contains(&count),
        "expected 1/2/4/8 workers and 100–15000 turns"
    );
    let cpus = hq_cpus
        .map(|list| worker_cpus(list, 2 * workers))
        .transpose()?;
    phase.cpus = cpus.as_deref();
    phase.proxy_shards = proxy_count(proxy_shards, mode, workers)?;
    let proxy_workers = phase.proxy_shards.unwrap_or(workers);
    phase.proxy_slip = pause(proxy_slip, mode, proxy_workers, desk.is_some(), count)?;
    let proxies = proxy_cpus
        .map(|list| worker_cpus(list, proxy_workers))
        .transpose()?;
    ensure!(
        proxies.is_none() || mode != mxl::Mode::Hq,
        "--proxy-cpus requires proxy inputs"
    );
    phase.proxy_cpus = proxies.as_deref();
    if let Some((us, end)) = desk {
        ensure!(
            cfg!(feature = "bridge") && mode != mxl::Mode::Hq && us <= end && end < 20_000,
            "--desk-us requires bridge, paired proxies and 0 <= START <= UNTIL < 20000 us"
        );
    }
    if let Some(lag) = lag {
        validate_lag(
            lag,
            phase.offset,
            matches!(mode, mxl::Mode::PairedClips(_)),
            count.saturating_sub(phase.extra),
        )?;
        phase.validate(workers)?;
        if let Some(value) = replay {
            phase.schedule(value, lag, count, grading.as_ref())?;
        }
        experiment_flags(&mut phase, mode, grading.as_ref(), lag, desk.is_some())?;
        return mxl::trial(workers, count, lag, mode, phase, desk, grading);
    }
    ensure!(
        replay.is_none()
            && mode == mxl::Mode::Hq
            && phase == mxl::Phase::default()
            && grading.is_none(),
        "timing options require --mxl LAG"
    );
    let mut cameras = (0..CAMERAS).map(Camera::new).collect::<Vec<_>>();
    trial(&mut cameras, workers, count)
}
