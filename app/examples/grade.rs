//! Independent MXL colour function. The raw relay and grade share source
//! time. A missing Grain stays missing; neither output is a playout bus.
use anyhow::{Result, ensure};
use replay_app::shm::{Budget, external_domain};
use replay_mxl::{BYTES, FlowId, MAX_CLOCK_INDEX, Reader, Writer, now, until};
use replay_processing::{
    clf::{self, Transform},
    v210::FRAME_BYTES,
};
use std::{
    fs::File,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const _: () = assert!(BYTES == FRAME_BYTES);
static STOP: AtomicBool = AtomicBool::new(false);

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
        let parent = FlowId::parse(input.definition()["id"].as_str().unwrap())?;
        let original = input.relay(domain)?;
        let corrected = Writer::graded(domain, flow, parent, &transform.id)?;
        Ok(Self {
            input,
            original,
            corrected,
            transform,
            raw: vec![0; BYTES],
            output: vec![0; BYTES],
        })
    }

    fn step(&mut self, index: u64) -> Result<bool> {
        if !self.input.try_read(index, &mut self.raw)? {
            return Ok(false);
        }
        self.transform.frame(&self.raw, &mut self.output)?;
        self.original.publish(index, &self.raw)?;
        self.corrected.publish(index, &self.output)?;
        Ok(true)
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

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [domain, parent, file, lag] = args.as_slice() else {
        anyhow::bail!("usage: grade INPUT_DOMAIN INPUT_FLOW FILE.clf INPUT_LAG");
    };
    let transform = clf::load(Path::new(file))?;
    let parent = FlowId::parse(parent)?;
    let input = Reader::new(&external_domain(Path::new(domain))?, parent.text())?;
    let lag: u64 = lag.parse()?;
    ensure!(
        (1..input.history()).contains(&lag),
        "lag must be positive and below input history"
    );
    let flow = FlowId::parse(std::fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim())?;
    ctrlc::set_handler(|| STOP.store(true, Ordering::Relaxed))?;
    let out = tempfile::Builder::new()
        .prefix("replay-grade-")
        .tempdir_in("/dev/shm")?;
    Budget::practice(&File::open(out.path())?)?.check()?;
    let mut grade = Grade::new(input, out.path(), flow, transform)?;
    println!(
        "{}",
        serde_json::json!({
            "kind":"grade_open","domain":out.path(),"original":parent,"graded":flow,
            "process_list":grade.transform.id,"input_lag":lag,
            "warning":(!grade.transform.has_uuid_syntax()).then_some("ProcessList id is not a UUID")
        })
    );
    let (mut next, _) = select(now(), lag, 0)?;
    let (mut skipped, mut missing, mut published) = (0u64, 0u64, 0u64);
    while !STOP.load(Ordering::Relaxed) {
        let (index, jump) = select(now(), lag, next)?;
        skipped += jump;
        if grade.step(index)? {
            published += 1;
        } else {
            missing += 1;
        }
        next = index + 1;
        std::thread::sleep(until(next + lag)?);
    }
    println!(
        "{}",
        serde_json::json!({
            "kind":"grade_stop","graded":flow,"published_pairs":published,
            "missing_input":missing,"skipped":skipped
        })
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_processing::{Cube, clf::Clipping};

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
        let input = tempfile::tempdir_in("/dev/shm")?;
        let output = tempfile::tempdir_in("/dev/shm")?;
        Budget::practice(&File::open(input.path())?)?.check()?;
        for dir in [&input, &output] {
            std::fs::write(
                dir.path().join("options.json"),
                r#"{"urn:x-mxl:option:history_duration/v1.0":80000000}"#,
            )?;
        }
        let a = "a5696e53-ea10-4f31-b427-6b13ec12bc7c";
        let b = "dad2bb46-4d21-4e82-82ef-5ba40d81f051";
        let mut camera = Writer::new(input.path(), a)?;
        let source = Reader::new(input.path(), a)?;
        let transform = Transform {
            id: "test-black".into(),
            clipping: Clipping::SdiClip,
            cube: Cube::new(vec![[64. / 1023.; 3]; 33 * 33 * 33].into())?,
        };
        let mut grade = Grade::new(source, output.path(), FlowId::parse(b)?, transform)?;
        let mut original = Reader::new(output.path(), a)?;
        let mut corrected = Reader::new(output.path(), b)?;
        let mut raw = vec![0; BYTES];
        let mut got = vec![0; BYTES];
        let mut black = vec![0; BYTES];
        replay_app::fixture::black(&mut black);
        for index in [100, 102] {
            replay_app::fixture::generate(&mut raw, index);
            camera.publish(index, &raw)?;
            if index == 102 {
                assert!(!grade.step(101)?);
            }
            assert!(grade.step(index)?);
            assert!(original.try_read(index, &mut got)?);
            ensure!(got == raw, "relay changed Grain {index}");
            assert!(corrected.try_read(index, &mut got)?);
            ensure!(got == black, "incorrect grade at Grain {index}");
        }
        assert!(!original.try_read(101, &mut got)?);
        assert!(!corrected.try_read(101, &mut got)?);
        Ok(())
    }
}
