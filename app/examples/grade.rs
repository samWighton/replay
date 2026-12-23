//! Independent MXL colour function. The raw relay and grade share source
//! time. A missing Grain stays missing; neither output is a playout bus.
use anyhow::{Context, Result, ensure};
use replay_app::continuity::{GapRuns, Runs};
use replay_app::shm::{Budget, external_domain};
use replay_mxl::{BYTES, FlowId, MAX_CLOCK_INDEX, Reader, Writer, now, until};
use replay_processing::{
    clf::{self, Transform},
    v210::{FRAME_BYTES, difference},
};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const _: () = assert!(BYTES == FRAME_BYTES);
static STOP: AtomicBool = AtomicBool::new(false);

enum Publication {
    Missing,
    RelayOnly(anyhow::Error),
    Pair,
}

struct Grade {
    input: Reader,
    original: Writer,
    corrected: Writer,
    transform: Transform,
    raw: Vec<u8>,
    output: Vec<u8>,
}

impl Grade {
    fn new(input: Reader, domain: &Path, flow: FlowId, transform: Transform) -> Result<Self> {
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
            raw: vec![0; BYTES],
            output: vec![0; BYTES],
        })
    }

    fn step(&mut self, index: u64) -> Result<Publication> {
        if !self.input.try_read(index, &mut self.raw)? {
            return Ok(Publication::Missing);
        }
        self.original.publish(index, &self.raw)?;
        if let Err(error) = self.transform.frame(&self.raw, &mut self.output) {
            return Ok(Publication::RelayOnly(error));
        }
        self.corrected.publish(index, &self.output)?;
        Ok(Publication::Pair)
    }
}

// Select at most one source picture per turn. Never fill a backlog with
// repeated reads or publish a later picture under an earlier timestamp.
fn select(clock: u64, lag: u64, next: u64) -> Result<(u64, u64)> {
    ensure!(
        (lag..=MAX_CLOCK_INDEX).contains(&clock),
        "invalid MXL clock"
    );
    let index = clock - lag;
    ensure!(index >= next, "MXL clock moved backwards");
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
    let mut grade = Grade::new(reader, output, flow, transform)?;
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
    let [domain, parent, file, lag] = args.as_slice() else {
        anyhow::bail!(
            "usage: grade INPUT_DOMAIN INPUT_FLOW FILE.clf INPUT_LAG | grade --still FILE.clf | grade --pair FIRST.clf SECOND.clf < input.v210 > output.v210"
        );
    };
    live(domain, parent, file, lag)
}

fn live(domain: &str, parent: &str, file: &str, lag: &str) -> Result<()> {
    let transform = clf::load(Path::new(file))?;
    let parent = FlowId::parse(parent)?;
    let input = Reader::new(&external_domain(Path::new(domain))?, parent.text())?;
    let lag: u64 = lag.parse()?;
    let offset = replay_mxl::publication_offset(input.definition())?;
    ensure!(
        lag <= MAX_CLOCK_INDEX && lag > offset && lag - offset < input.history(),
        "lag must exceed publication offset by less than input history"
    );
    let flow = fresh_id()?;
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let out = tempfile::Builder::new()
        .prefix("replay-grade-")
        .tempdir_in("/dev/shm")?;
    Budget::practice(&File::open(out.path())?)?.check()?;
    let grade = Grade::new(input, out.path(), flow, transform)?;
    println!(
        "{}",
        serde_json::json!({
            "kind":"grade_open","domain":out.path(),"original":parent,"graded":flow,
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
    run(grade, flow, lag)
}

#[derive(Default, serde::Serialize)]
struct Continuity {
    #[serde(with = "GapRuns")]
    original_gaps: Runs,
    #[serde(with = "GapRuns")]
    corrected_gaps: Runs,
    published_pairs: u64,
    missing_input: u64,
    skipped: u64,
    relay_only: u64,
}

impl Continuity {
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

fn run(mut grade: Grade, flow: FlowId, lag: u64) -> Result<()> {
    let (start, _) = select(now(), lag, 0)?;
    let mut next = start;
    let mut stats = Continuity::default();
    let mut first_fault = None;
    while !STOP.load(Ordering::Relaxed) {
        let (index, jump) = select(now(), lag, next)?;
        let publication = grade.step(index)?;
        stats.observe(index, jump, &publication);
        match publication {
            Publication::Pair => {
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
        assert_eq!(select(103, 3, 100).unwrap(), (100, 0));
        assert_eq!(select(107, 3, 101).unwrap(), (104, 3));
        assert!(select(107, 3, 105).is_err());
        assert!(select(0, 3, 0).is_err());
        assert!(select(u64::MAX, 3, 0).is_err());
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
        let mut grade = Grade::new(source, output.path(), FlowId::parse(b)?, transform)?;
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
