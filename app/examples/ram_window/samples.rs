//! Capture desk JPEGs for the readback triplet and retained insert.
//! A late angle decision can change the selection long after sampling.
use super::{DELAY, Phase, Rotation};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use replay_processing::proxy::MAX_JPEG;

struct Sample {
    source: usize,
    camera: usize,
    jpeg: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Samples {
    slots: Vec<Sample>,
    replay: Option<replay_pipeline::Insert>,
}

#[test]
fn retained_camera_proof_keeps_original_indices_across_replay_entry() {
    let phase = Phase {
        replay: replay_pipeline::Insert::new(127..152, 574),
        ..Phase::default()
    };
    let mut samples = Samples::prepare(phase, Some(574), 0, 8);
    let mut desk = vec![super::proxies::Desk::default(); 600];
    for row in &mut desk[129..152] {
        row.gaps = 255;
    }
    desk[127].gaps = 128;
    for i in [573, 128] {
        let mut jpeg = vec![i as u8];
        samples.retain(i, 7, &mut jpeg);
        assert!(jpeg.is_empty() && jpeg.capacity() >= MAX_JPEG);
    }
    let mut grade = serde_json::json!({"programme":{"proof":{"source":574}}});
    samples
        .attach(Rotation::All, 1000, &desk, &mut grade)
        .unwrap();
    let inputs = &grade["programme"]["proof"]["inputs"];
    assert_eq!(inputs["labels"][0][1], 1573);
    assert_eq!(inputs["labels"][1][1], 1127);
    assert_eq!(inputs["jpeg"], serde_json::json!([[61], null, [128]]));
}

#[test]
fn recut_keeps_both_candidate_jpegs_until_the_decision_is_known() {
    let replay = replay_pipeline::Insert::new(127..177, 574).unwrap();
    let previous = replay_pipeline::AngleCut::new(replay, [7, 0], 49).unwrap();
    let proposal = super::recut::Proposal::parse("B:17:F:1", previous, replay).unwrap();
    let phase = Phase {
        replay: Some(replay),
        rotation: Rotation::Edited(previous),
        proposal: Some(proposal),
        ..Default::default()
    };
    for (choice, expected) in [(previous, [7, 7, 7]), (proposal.replacement, [1, 5, 5])] {
        let mut samples = Samples::default();
        for first in (0..8).step_by(2) {
            let mut shard = Samples::prepare(phase, Some(591), first, 2);
            for id in first..first + 2 {
                for tick in 127..177 {
                    shard.retain(tick, id, &mut vec![id as u8, tick as u8]);
                }
            }
            samples.merge(shard);
        }
        assert_eq!(samples.slots.len(), 100);
        let mut grade = serde_json::json!({"programme":{"proof":{"source":591}}});
        let rows = vec![super::proxies::Desk::default(); 177];
        samples
            .attach(Rotation::Edited(choice), 1000, &rows, &mut grade)
            .unwrap();
        let inputs = &grade["programme"]["proof"]["inputs"];
        let sequence = grade["programme"]["proof"]["cameras"]["samples"]
            .as_array()
            .unwrap();
        assert_eq!(sequence.len(), 50);
        for (j, sample) in sequence.iter().enumerate() {
            let angle = Rotation::Edited(choice).camera(574 + j + DELAY);
            assert_eq!(sample[0], angle);
            assert_eq!(sample[1], 1127 + j);
            assert_eq!(
                STANDARD.decode(sample[2].as_str().unwrap()).unwrap(),
                [angle as u8, 127 + j as u8]
            );
        }
        for (j, id) in expected.into_iter().enumerate() {
            assert_eq!(inputs["labels"][j][0], id);
            assert_eq!(inputs["jpeg"][j], serde_json::json!([id, 143 + j]));
        }
    }
}

#[test]
fn compact_camera_sequence_changes_flows_during_one_original() {
    use replay_pipeline::{AngleCut, Insert, ReplaySpeed};
    let replay = Insert::at_speed(127..177, 574, ReplaySpeed::Quarter).unwrap();
    let rotation = Rotation::Edited(AngleCut::new(replay, [1, 5], 197).unwrap());
    let phase = Phase {
        rotation,
        replay: Some(replay),
        ..Default::default()
    };
    let mut samples = Samples::prepare(phase, Some(771), 0, 8);
    assert_eq!(samples.slots.len(), 51);
    for sample in &mut samples.slots {
        sample.jpeg.push(u8::try_from(sample.camera).unwrap());
    }
    let mut grade = serde_json::json!({"programme":{"proof":{"source":771}}});
    let rows = vec![super::proxies::Desk::default(); 177];
    samples.attach(rotation, 1000, &rows, &mut grade).unwrap();
    let proof = &grade["programme"]["proof"];
    let sequence = proof["cameras"]["samples"].as_array().unwrap();
    assert_eq!(sequence.len(), 200);
    assert_eq!(sequence[196], serde_json::json!([1, 1176, "AQ=="]));
    assert_eq!(sequence[197], serde_json::json!([5, 1176, "BQ=="]));
    assert_eq!(sequence[198], serde_json::json!([5, 1176, "="]));
    assert_eq!(proof["inputs"]["jpeg"], serde_json::json!([[1], [5], [5]]));
}

#[test]
fn proof_of_ordinary_play_and_replay_share_a_single_original_sample() {
    let replay = replay_pipeline::Insert::new(127..177, 574).unwrap();
    let original = Rotation::All.camera(127 + DELAY);
    let phase = Phase {
        replay: Some(replay),
        rotation: Rotation::Edited(
            replay_pipeline::AngleCut::new(replay, [original, original ^ 1], 49).unwrap(),
        ),
        ..Default::default()
    };
    let mut samples = Samples::prepare(phase, Some(128), 0, 8);
    assert_eq!(
        samples
            .slots
            .iter()
            .filter(|r| r.camera == original && r.source == 127)
            .count(),
        1
    );
    let mut rows = vec![super::proxies::Desk::default(); 177];
    for r in &mut rows {
        r.gaps = 255;
    }
    rows[127].gaps &= !(1 << original);
    samples.retain(127, original, &mut vec![1, 2, 3]);
    let mut grade = serde_json::json!({"programme":{"proof":{"source":128}}});
    samples
        .attach(phase.rotation, 1000, &rows, &mut grade)
        .unwrap();
    let p = &grade["programme"]["proof"];
    assert_eq!(p["inputs"]["jpeg"][0], serde_json::json!([1, 2, 3]));
    assert_eq!(p["cameras"]["samples"][0][2], "AQID");
}

impl Samples {
    pub fn prepare(phase: Phase<'_>, centre: Option<usize>, first: usize, width: usize) -> Self {
        let Some(centre) = centre else {
            return Self::default();
        };
        // The same original may appear both live in the readback triplet
        // and later in the replay. Reserve only one destination for it.
        let mut keys = Vec::new();
        let replay = phase.replay.map(|r| r.presentation()).unwrap_or_default();
        for ordinal in (centre - 1..=centre + 1).chain(replay.map(|i| usize::try_from(i).unwrap()))
        {
            let source = phase
                .replay
                .and_then(|r| r.timestamp(ordinal as u64))
                .map_or(ordinal, |i| usize::try_from(i).unwrap());
            let original = phase.rotation.camera(ordinal + DELAY);
            let other = phase
                .proposal
                .map(|p| Rotation::Edited(p.replacement).camera(ordinal + DELAY));
            for camera in first..first + width {
                if camera == original || Some(camera) == other {
                    keys.push((source, camera));
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        Self {
            slots: keys
                .into_iter()
                .map(|(source, camera)| {
                    let mut jpeg = vec![0xff; MAX_JPEG];
                    jpeg.clear();
                    Sample {
                        source,
                        camera,
                        jpeg,
                    }
                })
                .collect(),
            replay: phase.replay,
        }
    }

    #[cfg(any(feature = "bridge", test))]
    pub fn retain(&mut self, source: usize, camera: usize, jpeg: &mut Vec<u8>) {
        if self.slots.first().is_some_and(|r| source >= r.source)
            && source <= self.slots.last().unwrap().source
            && let Ok(i) = self
                .slots
                .binary_search_by_key(&(source, camera), |r| (r.source, r.camera))
        {
            std::mem::swap(&mut self.slots[i].jpeg, jpeg);
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.replay = other.replay;
        self.slots.extend(other.slots);
    }

    pub fn attach(
        mut self,
        rotation: Rotation,
        epoch: u64,
        rows: &[super::proxies::Desk],
        grade: &mut serde_json::Value,
    ) -> Result<()> {
        if self.slots.is_empty() {
            return Ok(());
        }
        self.slots.sort_unstable_by_key(|r| (r.source, r.camera));
        let proof = &mut grade["programme"]["proof"];
        let centre = usize::try_from(
            proof["source"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("missing proxy proof target"))?,
        )?;
        let sample = |ordinal: usize| -> Result<&Sample> {
            let source = self
                .replay
                .and_then(|r| r.timestamp(ordinal as u64))
                .map(usize::try_from)
                .transpose()?
                .unwrap_or(ordinal);
            let camera = rotation.camera(ordinal + DELAY);
            let i = self
                .slots
                .binary_search_by_key(&(source, camera), |r| (r.source, r.camera))
                .map_err(|_| anyhow::anyhow!("missing proxy target at {ordinal}"))?;
            let r = &self.slots[i];
            ensure!(
                r.jpeg.is_empty() == (rows[source].gaps & (1 << camera) != 0)
                    && r.jpeg.len() <= MAX_JPEG,
                "inconsistent sampled proxy proof"
            );
            Ok(r)
        };
        if let Some(replay) = self.replay {
            let mut cameras = Vec::new();
            let compact = replay.presentation().count() > super::MAX_CLIP;
            let mut previous = None;
            for ordinal in replay.presentation() {
                let r = sample(usize::try_from(ordinal)?)?;
                let key = (r.camera, r.source);
                let repeat = compact && previous == Some(key);
                previous = Some(key);
                cameras.push((
                    r.camera,
                    epoch + r.source as u64,
                    (!r.jpeg.is_empty()).then(|| {
                        if repeat {
                            "=".to_owned()
                        } else {
                            STANDARD.encode(&r.jpeg)
                        }
                    }),
                ));
            }
            proof["cameras"] = serde_json::json!({"samples":cameras});
        }
        let mut labels = Vec::with_capacity(3);
        let mut images = Vec::with_capacity(3);
        for ordinal in centre - 1..=centre + 1 {
            let r = sample(ordinal)?;
            labels.push((
                r.camera,
                epoch + r.source as u64,
                super::identities(r.camera),
            ));
            images.push((!r.jpeg.is_empty()).then_some(&r.jpeg));
        }
        proof["inputs"] = serde_json::json!({"labels":labels,"jpeg":images});
        Ok(())
    }
}
