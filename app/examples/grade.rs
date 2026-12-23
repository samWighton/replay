//! Independent MXL colour function. The raw relay and grade share source
//! time. A missing Grain stays missing; neither output is a playout bus.
use anyhow::{Context, Result, ensure};
use replay_app::continuity::{GapRuns, Runs};
use replay_app::shm::{Budget, external_domain};
use replay_mxl::{BYTES, FlowId, MAX_CLOCK_INDEX, Reader, Writer, now, until};
use replay_processing::{
    bands::Bands,
    clf::{self, Transform},
    v210::{FRAME_BYTES, difference},
};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const _: () = assert!(BYTES == FRAME_BYTES);
static STOP: AtomicBool = AtomicBool::new(false);

enum Publication {
    Missing,
    RelayOnly(anyhow::Error),
    Pair,
}

enum Output {
    Serial(Vec<u8>),
    Parallel(Bands),
}

struct Grade {
    input: Reader,
    original: Writer,
    corrected: Writer,
    transform: Arc<Transform>,
    raw: Arc<Vec<u8>>,
    output: Output,
}

impl Grade {
    fn new(
        input: Reader,
        domain: &Path,
        flow: FlowId,
        transform: Transform,
        (workers, bands): (usize, usize),
    ) -> Result<Self> {
        let transform = Arc::new(transform);
        let output = if workers == 1 {
            ensure!(bands == 1, "serial grade requires one band");
            Output::Serial(vec![0; BYTES])
        } else {
            Output::Parallel(Bands::partitioned(&transform, workers, bands)?)
        };
        let original = input.relay(domain)?;
        let corrected = input.graded_writer(
            domain,
            flow,
            &transform.id,
            transform.profile(),
            transform.clipping.token(),
        )?;
        Ok(Self {
            input,
            original,
            corrected,
            transform,
            raw: Arc::new(vec![0; BYTES]),
            output,
        })
    }

    fn step(&mut self, index: u64) -> Result<Publication> {
        self.process(index, |_| {})
    }

    fn process(&mut self, index: u64, mark: impl Fn(Stage)) -> Result<Publication> {
        if !self.input.try_read(
            index,
            Arc::get_mut(&mut self.raw).context("grade input still busy")?,
        )? {
            return Ok(Publication::Missing);
        }
        mark(Stage::Read);
        match &mut self.output {
            Output::Parallel(pool) => {
                let (relay, graded) = pool.render_while(&self.raw, || {
                    self.original.publish(index, &self.raw)?;
                    mark(Stage::Relay);
                    Ok::<_, anyhow::Error>(())
                });
                relay?;
                match graded {
                    Ok(rows) => {
                        mark(Stage::Ready);
                        self.corrected.publish_bands(index, rows)?;
                    }
                    Err(error) => return Ok(Publication::RelayOnly(error)),
                }
            }
            Output::Serial(frame) => {
                self.original.publish(index, &self.raw)?;
                mark(Stage::Relay);
                if let Err(error) = self.transform.frame(&self.raw, frame) {
                    return Ok(Publication::RelayOnly(error));
                }
                mark(Stage::Ready);
                self.corrected.publish(index, frame)?;
            }
        }
        Ok(Publication::Pair)
    }
}

enum Stage {
    Read,
    Relay,
    Ready,
}

#[derive(serde::Serialize)]
struct PairTiming {
    grain: u64,
    start_us: u64,
    read_us: u64,
    relay_us: u64,
    ready_us: u64,
    work_us: u64,
    finish_us: u64,
}

const RETAIN: usize = 32;

#[derive(serde::Serialize)]
#[serde(transparent)]
struct SlowPairs(Vec<PairTiming>);

impl Default for SlowPairs {
    fn default() -> Self {
        Self(Vec::with_capacity(RETAIN))
    }
}

impl SlowPairs {
    fn record(&mut self, row: PairTiming) {
        // The live loop visits strictly increasing Grains. Keep earlier
        // observations on ties and evict before inserting, never grow.
        let slot = self.0.partition_point(|old| old.finish_us >= row.finish_us);
        if slot < RETAIN {
            if self.0.len() == RETAIN {
                self.0.pop();
            }
            self.0.insert(slot, row);
        }
    }
}

// Keep no private backlog. The producer's history may still contain the
// next unattempted index after a slow turn. Never retry a failed read.
fn select(clock: u64, lag: u64, next: u64, catch_up: u64) -> Result<(u64, u64)> {
    ensure!(
        (lag..=MAX_CLOCK_INDEX).contains(&clock),
        "invalid MXL clock"
    );
    let due = clock - lag;
    ensure!(due >= next, "MXL clock moved backwards");
    let index = due.saturating_sub(catch_up).max(next);
    Ok((index, index - next))
}

fn fresh_id() -> Result<FlowId> {
    FlowId::parse(std::fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim())
}

fn fixture_domain() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir_in("/dev/shm")?;
    Budget::practice(&File::open(dir.path())?)?.check()?;
    std::fs::write(
        dir.path().join("options.json"),
        r#"{"urn:x-mxl:option:history_duration/v1.0":80000000}"#,
    )?;
    Ok(dir)
}

const STILL_INDEX: u64 = 100;

// Keep the writers alive while a downstream stage reads the graded Flow.
fn stage(
    reader: Reader,
    output: &Path,
    transform: Transform,
    picture: &mut [u8],
) -> Result<(Grade, Reader, serde_json::Value)> {
    let parent = FlowId::parse(
        reader.definition()["id"]
            .as_str()
            .context("missing input Flow")?,
    )?;
    let flow = fresh_id()?;
    let mut grade = Grade::new(reader, output, flow, transform, (1, 1))?;
    let mut original = Reader::new(output, parent.text())?;
    let mut corrected = Reader::new(output, flow.text())?;
    ensure!(
        original.definition() == grade.input.definition(),
        "relay definition mismatch"
    );
    let def = corrected.definition();
    let metadata =
        replay_mxl::Grade::from_definition(def).context("missing graded Flow metadata")?;
    ensure!(
        def["parents"] == serde_json::json!([parent])
            && def["tags"][replay_mxl::CLF_TAG] == serde_json::json!([grade.transform.id])
            && metadata.profile == Some(grade.transform.profile())
            && metadata.clipping == Some(grade.transform.clipping.token()),
        "incorrect graded Flow provenance"
    );
    let mut got = vec![0; BYTES];
    let index = STILL_INDEX;
    match grade.step(index)? {
        Publication::Pair => {}
        Publication::Missing => anyhow::bail!("input Grain missing"),
        Publication::RelayOnly(error) => return Err(error.context("still grade failed")),
    }
    ensure!(
        original.try_read(index, &mut got)? && got == picture,
        "relay mismatch"
    );
    ensure!(corrected.try_read(index, picture)?, "graded Grain missing");
    let levels = replay_processing::v210::levels(picture)?;
    ensure!(
        levels.outside(&grade.transform.clipping) == [[0; 2]; 3],
        "graded Grain exceeds declared clipping limits"
    );
    let receipt = serde_json::json!({
        "kind":"grade_still","grain":index,"original":parent,"graded":flow,
        "input_levels":replay_processing::v210::levels(&got)?.report(),
        "output_levels":levels.report(),
        "inverse_of":grade.transform.inverse_of,
        "curves":grade.transform.curves(),
        "profile":grade.transform.profile(),
        "clipping":metadata.clipping,
        "labels":grade.transform.labels(),
        "process_list":grade.transform.id,"relay_verified":true,
        "short_decimals":grade.transform.short_decimals(),"warning":grade.transform.warning()
    });
    Ok((grade, corrected, receipt))
}

fn still(
    transform: Transform,
    companion: Option<Transform>,
    mut src: impl Read,
    mut dst: impl Write,
) -> Result<()> {
    if let Some(other) = &companion {
        ensure!(
            transform.id != other.id
                && transform.inverse_of.as_ref() == Some(&other.id)
                && other.inverse_of.as_ref() == Some(&transform.id),
            "expected distinct ProcessLists with reciprocal inverseOf links"
        );
    }
    let mut picture = vec![0; BYTES];
    src.read_exact(&mut picture)
        .context("expected one 1080p v210 picture")?;
    let input = fixture_domain()?;
    let output = fixture_domain()?;
    let parent = fresh_id()?;
    let mut camera = Writer::new(input.path(), parent.text())?;
    let reader = Reader::new(input.path(), parent.text())?;
    camera.publish(STILL_INDEX, &picture)?;
    let (producer, graded, first) = stage(reader, output.path(), transform, &mut picture)?;
    let receipt = if let Some(other) = companion {
        let final_domain = fixture_domain()?;
        let (consumer, _, second) = stage(graded, final_domain.path(), other, &mut picture)?;
        serde_json::json!({"kind":"grade_pair","grain":STILL_INDEX,"stages":[first,second],
        "from_original":{
            "intermediate":difference(&producer.raw,&consumer.raw)?,
            "final":difference(&producer.raw,&picture)?
        }})
    } else {
        first
    };
    dst.write_all(&picture)?;
    dst.flush()?;
    eprintln!("{receipt}");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [mode, file] = args.as_slice()
        && mode == "--still"
    {
        return still(
            clf::load(Path::new(file))?,
            None,
            std::io::stdin().lock(),
            std::io::stdout().lock(),
        );
    }
    if let [mode, first, second] = args.as_slice()
        && mode == "--pair"
    {
        return still(
            clf::load(Path::new(first))?,
            Some(clf::load(Path::new(second))?),
            std::io::stdin().lock(),
            std::io::stdout().lock(),
        );
    }
    let (args, catch_up) = match args.as_slice() {
        [rest @ .., flag, n] if flag == "--catch-up" => (rest, n.parse::<u64>()?),
        rest => (rest, 0),
    };
    let (args, bands) = match args {
        [rest @ .., flag, n] if flag == "--bands" => {
            let (workers, parts) = n.split_once(':').unwrap_or((n, n));
            (rest, (workers.parse::<usize>()?, parts.parse::<usize>()?))
        }
        rest => (rest, (1, 1)),
    };
    let [domain, parent, file, lag] = args else {
        anyhow::bail!(
            "usage: grade INPUT_DOMAIN INPUT_FLOW FILE.clf INPUT_LAG [--bands WORKERS[:PARTS]] [--catch-up TICKS] | grade --still FILE.clf | grade --pair FIRST.clf SECOND.clf < input.v210 > output.v210"
        );
    };
    live(domain, parent, file, lag, bands, catch_up)
}

fn live(
    domain: &str,
    parent: &str,
    file: &str,
    lag: &str,
    (workers, bands): (usize, usize),
    catch_up: u64,
) -> Result<()> {
    ensure!(
        (1..=16).contains(&workers)
            && (workers..=128).contains(&bands)
            && (workers != 1 || bands == 1),
        "expected 1 or 2–16 workers and up to 128 bands"
    );
    let transform = clf::load(Path::new(file))?;
    let parent = FlowId::parse(parent)?;
    let input = Reader::new(&external_domain(Path::new(domain))?, parent.text())?;
    let lag: u64 = lag.parse()?;
    let offset = replay_mxl::publication_offset(input.definition())?;
    ensure!(
        lag <= MAX_CLOCK_INDEX && lag > offset && lag - offset <= input.max_lookback(),
        "lag must exceed publication offset and leave head and writer slots"
    );
    let flow = fresh_id()?;
    ensure!(
        catch_up <= 8 && lag - offset + catch_up <= input.max_lookback(),
        "catch-up must fit input history and be at most eight ticks"
    );
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let out = tempfile::Builder::new()
        .prefix("replay-grade-")
        .tempdir_in("/dev/shm")?;
    Budget::practice(&File::open(out.path())?)?.check()?;
    let grade = Grade::new(input, out.path(), flow, transform, (workers, bands))?;
    println!(
        "{}",
        serde_json::json!({
            "kind":"grade_open","domain":out.path(),"original":parent,"graded":flow,"workers":workers,"bands":bands,"catch_up":catch_up,
            "input_source":grade.input.source_id()?,"publication_offset":offset,"sampling_slack":lag-offset,
            "inverse_of":grade.transform.inverse_of,
            "curves":grade.transform.curves(),
            "profile":grade.transform.profile(),
            "clipping":grade.transform.clipping.token(),
            "labels":grade.transform.labels(),
            "process_list":grade.transform.id,"input_lag":lag,
            "short_decimals":grade.transform.short_decimals(),"warning":grade.transform.warning()
        })
    );
    run(grade, flow, lag, catch_up)
}

#[derive(Default, serde::Serialize)]
struct Continuity {
    slowest_pairs: SlowPairs,
    #[serde(with = "GapRuns")]
    original_gaps: Runs,
    #[serde(with = "GapRuns")]
    corrected_gaps: Runs,
    published_pairs: u64,
    missing_input: u64,
    skipped: u64,
    relay_only: u64,
    behind_at_start: u64,
    peak_behind_ticks: u64,
    peak_pair_finish_us: u64,
    peak_pair_grain: Option<u64>,
    pair_finish: Periods,
    pair_work: Periods,
}

/// Counts crossing each 20 ms boundary. Exact ties have no margin.
#[derive(Default, serde::Serialize)]
struct Periods {
    at_least_20ms: u64,
    at_least_40ms: u64,
    at_least_60ms: u64,
    at_least_80ms: u64,
}

impl Periods {
    fn observe(&mut self, us: u64) {
        self.at_least_20ms += u64::from(us >= 20_000);
        self.at_least_40ms += u64::from(us >= 40_000);
        self.at_least_60ms += u64::from(us >= 60_000);
        self.at_least_80ms += u64::from(us >= 80_000);
    }
}

impl Continuity {
    fn timed(
        &mut self,
        grain: u64,
        start_us: u64,
        finish_us: u64,
        [read, relay, ready]: [std::time::Duration; 3],
        work: std::time::Duration,
    ) -> Result<()> {
        let work_us = work.as_micros().try_into()?;
        self.slowest_pairs.record(PairTiming {
            grain,
            start_us,
            finish_us,
            work_us,
            read_us: read.as_micros().try_into()?,
            relay_us: relay.as_micros().try_into()?,
            ready_us: ready.as_micros().try_into()?,
        });
        self.pair_finish.observe(finish_us);
        self.pair_work.observe(work_us);
        if self.peak_pair_grain.is_none() || finish_us > self.peak_pair_finish_us {
            self.peak_pair_grain = Some(grain);
            self.peak_pair_finish_us = finish_us;
        }
        Ok(())
    }

    fn observe(&mut self, index: u64, jump: u64, publication: &Publication) {
        self.skipped += jump;
        self.original_gaps.gap(index - jump..index);
        self.corrected_gaps.gap(index - jump..index);
        self.original_gaps
            .observe(index, matches!(publication, Publication::Missing));
        self.corrected_gaps
            .observe(index, !matches!(publication, Publication::Pair));
        match publication {
            Publication::Pair => self.published_pairs += 1,
            Publication::Missing => self.missing_input += 1,
            Publication::RelayOnly(_) => self.relay_only += 1,
        }
    }
}

#[derive(serde::Serialize)]
struct Stop {
    kind: &'static str,
    graded: FlowId,
    grain_range: [u64; 2],
    unrecovered_fault: Option<u64>,
    #[serde(flatten)]
    stats: Continuity,
}

fn run(mut grade: Grade, flow: FlowId, lag: u64, catch_up: u64) -> Result<()> {
    let (start, _) = select(now(), lag, 0, 0)?;
    let mut next = start;
    let mut stats = Continuity::default();
    let mut first_fault = None;
    while !STOP.load(Ordering::Relaxed) {
        let clock = now();
        let (index, jump) = select(clock, lag, next, catch_up)?;
        let behind = clock - lag - index;
        stats.behind_at_start += u64::from(behind > 0);
        stats.peak_behind_ticks = stats.peak_behind_ticks.max(behind);
        let start_us = replay_mxl::publication_offset_us(index + lag)?;
        let start_work = std::time::Instant::now();
        let marks = [const { std::cell::Cell::new(std::time::Duration::ZERO) }; 3];
        let publication = grade.process(index, |stage| {
            marks[stage as usize].set(start_work.elapsed())
        })?;
        let work = start_work.elapsed();
        let finish = replay_mxl::publication_offset_us(index + lag)?;
        stats.observe(index, jump, &publication);
        match publication {
            Publication::Pair => {
                stats.timed(
                    index,
                    start_us,
                    finish,
                    marks.map(std::cell::Cell::into_inner),
                    work,
                )?;
                if let Some(first) = first_fault.take() {
                    println!(
                        "{}",
                        serde_json::json!({"kind":"grade_recovered","graded":flow,
                        "first_fault":first,"grain":index,"relay_only":stats.relay_only,
                        "corrected_gap":stats.corrected_gaps.last_range})
                    );
                }
            }
            Publication::Missing => (),
            Publication::RelayOnly(error) => {
                if first_fault.is_none() {
                    first_fault = Some(index);
                    println!(
                        "{}",
                        serde_json::json!({"kind":"grade_fault","graded":flow,
                        "grain":index,"action":"relay_only","cause":format!("{error:#}")})
                    );
                }
            }
        }
        next = index + 1;
        std::thread::sleep(until(next + lag)?);
    }
    println!(
        "{}",
        serde_json::to_string(&Stop {
            kind: "grade_stop",
            graded: flow,
            grain_range: [start, next],
            unrecovered_fault: first_fault,
            stats
        })?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_processing::{Cube, clf::Clipping};

    #[test]
    fn slow_pair_window_retains_same_grain_evidence_and_earliest_ties() {
        let mut rows = SlowPairs::default();
        let ptr = rows.0.as_ptr();
        for grain in 0..100 {
            rows.record(PairTiming {
                grain,
                start_us: grain,
                read_us: 1,
                relay_us: 2,
                ready_us: 3,
                work_us: 4,
                finish_us: if grain == 98 { 500 } else { 200 },
            });
        }
        assert_eq!(ptr, rows.0.as_ptr());
        assert_eq!(rows.0.len(), RETAIN);
        assert_eq!(rows.0[0].grain, 98);
        assert_eq!(rows.0[1].grain, 0);
        assert_eq!(rows.0[31].grain, 30);
    }

    #[test]
    fn adjacent_faults_and_clock_jumps_have_distinct_flow_coverage() -> Result<()> {
        let mut stats = Continuity::default();
        let fault = Publication::RelayOnly(anyhow::anyhow!("invalid transform"));
        stats.observe(100, 0, &Publication::Pair);
        stats.observe(101, 0, &Publication::Missing);
        stats.observe(104, 2, &fault);
        stats.observe(105, 0, &Publication::Missing);
        stats.observe(106, 0, &Publication::Pair);
        assert_eq!(stats.original_gaps.longest_range, Some([101, 104]));
        assert_eq!(stats.original_gaps.last_range, Some([105, 106]));
        assert_eq!(stats.corrected_gaps.last_range, Some([101, 106]));
        assert_eq!(stats.corrected_gaps.current, 0);
        stats.observe(107, 0, &fault);
        let report = serde_json::to_value(Stop {
            kind: "grade_stop",
            graded: fresh_id()?,
            grain_range: [100, 108],
            unrecovered_fault: Some(107),
            stats,
        })?;
        for key in ["missing_input", "skipped", "relay_only", "published_pairs"] {
            assert_eq!(report[key], 2);
        }
        assert_eq!(report["original_gaps"]["consecutive_gaps"], 0);
        assert_eq!(report["corrected_gaps"]["consecutive_gaps"], 1);
        assert_eq!(
            report["corrected_gaps"]["longest_gap_range"],
            serde_json::json!([101, 106])
        );
        Ok(())
    }

    #[test]
    fn second_stage_reads_the_first_grade_and_requires_reciprocal_links() -> Result<()> {
        fn negative(id: &str, other: &str) -> Result<Transform> {
            let mut samples = Vec::new();
            for r in 0u8..=32 {
                for g in 0u8..=32 {
                    for b in 0u8..=32 {
                        samples.push([r, g, b].map(|v| 1. - f32::from(v) / 32.));
                    }
                }
            }
            let mut t =
                Transform::from_cube(id.into(), Clipping::SdiClip, Cube::new(samples.into())?);
            t.inverse_of = Some(other.into());
            Ok(t)
        }
        let mut black = vec![0; BYTES];
        replay_app::fixture::black(&mut black);
        let mut result = Vec::new();
        assert!(
            still(
                negative("one", "two")?,
                Some(negative("two", "other")?),
                &black[..],
                &mut result
            )
            .is_err()
        );
        assert!(result.is_empty());
        still(
            negative("one", "two")?,
            Some(negative("two", "one")?),
            &black[..],
            &mut result,
        )?;
        ensure!(result == black, "double negative did not recover black");
        Ok(())
    }

    #[test]
    fn late_turn_skips_only_unattempted_source_indices() {
        assert_eq!(select(103, 3, 100, 0).unwrap(), (100, 0));
        assert_eq!(select(107, 3, 101, 0).unwrap(), (104, 3));
        assert_eq!(select(107, 3, 101, 2).unwrap(), (102, 1));
        assert_eq!(select(107, 3, 103, 2).unwrap(), (103, 0));
        assert_eq!(select(107, 3, 104, 2).unwrap(), (104, 0));
        assert!(select(107, 3, 105, 2).is_err());
        assert!(select(0, 3, 0, 0).is_err());
        assert!(select(u64::MAX, 3, 0, 0).is_err());
    }

    #[test]
    fn separate_readers_observe_same_instant_and_gap_without_rewriting_parent() -> Result<()> {
        let (input, output) = (fixture_domain()?, fixture_domain()?);
        let a = "a5696e53-ea10-4f31-b427-6b13ec12bc7c";
        let b = "dad2bb46-4d21-4e82-82ef-5ba40d81f051";
        let pair = replay_mxl::ProxyPair::new(replay_app::SOURCE, a, fresh_id()?.text())?;
        let mut camera = pair.delayed_writer(input.path(), 450)?;
        let source = Reader::new(input.path(), a)?;
        let transform = Transform::from_cube(
            "test-black".into(),
            Clipping::SdiClip,
            Cube::new(vec![[64. / 1023.; 3]; 33 * 33 * 33].into())?,
        );
        let mut grade = Grade::new(source, output.path(), FlowId::parse(b)?, transform, (1, 1))?;
        let mut original = Reader::new(output.path(), a)?;
        let mut corrected = Reader::new(output.path(), b)?;
        for reader in [&original, &corrected] {
            assert_eq!(
                reader.source_id()?,
                Some(FlowId::parse(replay_app::SOURCE)?)
            );
            assert_eq!(replay_mxl::publication_offset(reader.definition())?, 450);
        }
        let mut raw = vec![0; BYTES];
        let mut got = vec![0; BYTES];
        let mut black = vec![0; BYTES];
        replay_app::fixture::black(&mut black);
        for index in [100, 102] {
            replay_app::fixture::generate(&mut raw, index);
            camera.publish(index, &raw)?;
            if index == 102 {
                assert!(matches!(grade.step(101)?, Publication::Missing));
            }
            assert!(matches!(grade.step(index)?, Publication::Pair));
            assert!(original.try_read(index, &mut got)?);
            ensure!(got == raw, "relay changed Grain {index}");
            assert!(corrected.try_read(index, &mut got)?);
            ensure!(got == black, "incorrect grade at Grain {index}");
        }
        assert!(!original.try_read(101, &mut got)?);
        assert!(!corrected.try_read(101, &mut got)?);
        Ok(())
    }

    #[test]
    fn uneven_bands_match_serial_grade_across_reused_input_and_output() -> Result<()> {
        let mut samples = Vec::new();
        for r in 0..=32u8 {
            for g in 0..=32u8 {
                for b in 0..=32u8 {
                    samples.push([g, b, r].map(|v| 1. - f32::from(v) / 32.));
                }
            }
        }
        let transform = Arc::new(Transform::from_cube(
            "negative rotation".into(),
            Clipping::SdiClip,
            Cube::new(samples.into())?,
        ));
        let mut pool = Bands::partitioned(&transform, 7, 128)?;
        let mut fixed = Bands::new(&transform, 7)?;
        let mut input = Arc::new(vec![0; BYTES]);
        let mut serial = vec![0; BYTES];
        let domain = fixture_domain()?;
        let id = fresh_id()?;
        let mut writer = Writer::new(domain.path(), id.text())?;
        let mut reader = Reader::new(domain.path(), id.text())?;
        let mut actual = vec![0; BYTES];
        for tick in [13, 624] {
            assert!(writer.publish_bands(tick, [&input[..5120]]).is_err());
            assert!(
                writer
                    .publish_bands(tick, [&input[..1], &input[1..]])
                    .is_err()
            );
            assert!(!reader.try_read(tick, &mut actual)?);
            replay_app::fixture::generate(Arc::get_mut(&mut input).unwrap(), tick);
            transform.frame(&input, &mut serial)?;
            ensure!(
                fixed.render(&input)?.flatten().eq(serial.iter()),
                "fixed bands differ"
            );
            writer.publish_bands(tick, pool.render(&input)?)?;
            ensure!(
                reader.try_read(tick, &mut actual)?,
                "missing graded picture"
            );
            ensure!(actual == serial, "band mismatch on {tick}");
        }
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pool.render_while(&input, || panic!("interrupted relay"));
        }));
        assert!(interrupted.is_err());
        let (relayed, rows) = pool.render_while(&input, || true);
        assert!(relayed && rows.is_err());
        drop(rows);
        assert!(Arc::get_mut(&mut input).is_some());
        Ok(())
    }

    #[test]
    fn transform_fault_preserves_original_and_leaves_exact_hole_on_grade() -> Result<()> {
        let (input, output) = (fixture_domain()?, fixture_domain()?);
        let (a, b) = (fresh_id()?, fresh_id()?);
        let mut camera = Writer::new(input.path(), a.text())?;
        let mut samples = vec![[64. / 1023.; 3]; 33 * 33 * 33];
        samples[17 * 33 * 33..].fill([f32::MAX, 0., 0.]);
        let transform = Transform::from_cube(
            "overflow on bright red".into(),
            Clipping::SdiClip,
            Cube::new(samples.into())?,
        );
        let mut grade = Grade::new(
            Reader::new(input.path(), a.text())?,
            output.path(),
            b,
            transform,
            (7, 61),
        )?;
        let mut original = Reader::new(output.path(), a.text())?;
        let mut corrected = Reader::new(output.path(), b.text())?;
        let mut raw = vec![0; BYTES];
        let mut got = vec![0; BYTES];
        let mut stats = Continuity::default();
        for index in 100..=102 {
            replay_app::fixture::black(&mut raw);
            if index == 101 {
                // Fail after processing valid rows, so partial output must be discarded.
                let mut bars = vec![0; BYTES];
                replay_app::fixture::generate(&mut bars, index);
                raw[BYTES / 2..].copy_from_slice(&bars[..BYTES / 2]);
            }
            camera.publish(index, &raw)?;
            let result = grade.step(index)?;
            stats.observe(index, 0, &result);
            match result {
                Publication::RelayOnly(error) if index == 101 => {
                    assert!(error.to_string().contains("non-finite"))
                }
                Publication::Pair if index != 101 => {
                    assert!(corrected.try_read(index, &mut got)?);
                    ensure!(got == raw, "incorrect grade at {index}");
                }
                _ => anyhow::bail!("unexpected publication at {index}"),
            }
            assert!(original.try_read(index, &mut got)?);
            ensure!(got == raw, "relay changed Grain {index}");
        }
        assert!(!corrected.try_read(101, &mut got)?);
        assert_eq!(stats.original_gaps.count, 0);
        assert_eq!(stats.corrected_gaps.last_range, Some([101, 102]));
        assert_eq!(stats.corrected_gaps.current, 0);
        Ok(())
    }
}
