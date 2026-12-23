//! Capture the actual desk JPEGs for the three Programme proof positions.
//! A late angle decision can change the selection long after sampling.
use super::{DELAY, Phase, Rotation};
use anyhow::{Result, ensure};
use replay_processing::proxy::MAX_JPEG;

struct Sample {
    ordinal: usize,
    source: usize,
    camera: usize,
    jpeg: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Samples(Vec<Sample>);

#[test]
fn retained_camera_proof_keeps_original_indices_across_replay_entry() {
    let phase = Phase {
        replay: replay_pipeline::Insert::new(127..152, 574),
        ..Phase::default()
    };
    let mut samples = Samples::prepare(phase, Some(574), 0, 8);
    let mut desk = vec![super::proxies::Desk::default(); 600];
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
                for tick in 143..146 {
                    shard.retain(tick, id, &mut vec![id as u8, tick as u8]);
                }
            }
            samples.merge(shard);
        }
        assert_eq!(samples.0.len(), 6);
        let mut grade = serde_json::json!({"programme":{"proof":{"source":591}}});
        let rows = vec![super::proxies::Desk::default(); 146];
        samples
            .attach(Rotation::Edited(choice), 1000, &rows, &mut grade)
            .unwrap();
        let inputs = &grade["programme"]["proof"]["inputs"];
        for (j, id) in expected.into_iter().enumerate() {
            assert_eq!(inputs["labels"][j][0], id);
            assert_eq!(inputs["jpeg"][j], serde_json::json!([id, 143 + j]));
        }
    }
}

impl Samples {
    pub fn prepare(phase: Phase<'_>, centre: Option<usize>, first: usize, width: usize) -> Self {
        let Some(centre) = centre else {
            return Self::default();
        };
        let mut rows = Vec::with_capacity(6);
        for ordinal in centre - 1..=centre + 1 {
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
                    // Touch the replacement destination before the clock starts.
                    let mut jpeg = vec![0xff; MAX_JPEG];
                    jpeg.clear();
                    rows.push(Sample {
                        ordinal,
                        source,
                        camera,
                        jpeg,
                    });
                }
            }
        }
        Self(rows)
    }

    #[cfg(any(feature = "bridge", test))]
    pub fn retain(&mut self, source: usize, camera: usize, jpeg: &mut Vec<u8>) {
        if let Some(row) = self
            .0
            .iter_mut()
            .find(|r| r.source == source && r.camera == camera)
        {
            std::mem::swap(&mut row.jpeg, jpeg);
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    pub fn attach(
        self,
        rotation: Rotation,
        epoch: u64,
        rows: &[super::proxies::Desk],
        grade: &mut serde_json::Value,
    ) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let mut selected = self
            .0
            .into_iter()
            .filter(|r| rotation.camera(r.ordinal + DELAY) == r.camera)
            .collect::<Vec<_>>();
        selected.sort_unstable_by_key(|r| r.ordinal);
        let proof = &mut grade["programme"]["proof"];
        ensure!(
            selected.len() == 3 && proof["source"].as_u64() == Some(selected[1].ordinal as u64),
            "missing proxy proof targets"
        );
        let mut labels = Vec::with_capacity(3);
        let mut images = Vec::with_capacity(3);
        for r in selected {
            let missing = rows[r.source].gaps & (1 << r.camera) != 0;
            ensure!(
                missing == r.jpeg.is_empty() && r.jpeg.len() <= MAX_JPEG,
                "inconsistent sampled proxy proof"
            );
            labels.push((
                r.camera,
                epoch + r.source as u64,
                super::identities(r.camera),
            ));
            images.push((!missing).then_some(r.jpeg));
        }
        proof["inputs"] = serde_json::json!({"labels":labels,"jpeg":images});
        Ok(())
    }
}
