//! Preflight only. Each repeating fixture body needs one comparison
//! picture per camera, bank position and look. The two changing edge
//! rows are still verified against the actual timestamp on every use.
#[cfg(test)]
use super::super::Rotation;
use super::super::{CAMERAS, DELAY, Mode, Phase, rows};
use anyhow::{Context, Result};
use replay_processing::{clf, v210::ROW_BYTES};

pub(super) struct Pictures {
    angles: [Vec<Option<Vec<u8>>>; CAMERAS],
    banks: usize,
    pub count: usize,
}

impl Pictures {
    pub fn new(
        mode: Mode<'_>,
        phase: Phase<'_>,
        range: std::ops::Range<usize>,
        transform: &clf::Transform,
    ) -> Result<Self> {
        let banks = mode.bank_count();
        let masks = required(phase, range, banks);
        let mut angles = std::array::from_fn(|_| Vec::new());
        let mut count = 0;
        let mut frame = vec![0; mode.picture_bytes()];
        for (id, &mask) in masks.iter().enumerate() {
            if mask == 0 {
                continue;
            }
            let fixtures = mode.fixture_reader(id)?;
            for j in 0..banks {
                let expected = if mask & (1 << j) != 0 {
                    fixtures.picture(j, &mut frame)?;
                    let mut graded = vec![0; frame.len()];
                    // CLF is scanline-local. Keep only one copy of each
                    // repeated row in the independent comparison image.
                    for (src, dst) in frame
                        .as_chunks::<ROW_BYTES>()
                        .0
                        .iter()
                        .zip(graded.as_chunks_mut::<ROW_BYTES>().0)
                    {
                        transform.row(src, dst)?;
                    }
                    count += 1;
                    Some(graded)
                } else {
                    None
                };
                angles[id].push(expected);
            }
        }
        Ok(Self {
            angles,
            banks,
            count,
        })
    }
    pub fn get(&self, camera: usize, media: usize) -> Result<(usize, &[u8])> {
        let index = media % self.banks;
        let picture = self.angles[camera]
            .get(index)
            .and_then(Option::as_deref)
            .context("unplanned grade reference")?;
        Ok((index, picture))
    }
}

fn required(phase: Phase<'_>, range: std::ops::Range<usize>, banks: usize) -> [u64; CAMERAS] {
    assert!((1..=rows::FRAMES).contains(&banks));
    let mut masks = [0; CAMERAS];
    for i in range {
        let source = phase
            .replay
            .and_then(|r| r.timestamp(i as u64))
            .unwrap_or(i as u64);
        let bit = 1 << (source % banks as u64);
        masks[phase.rotation.camera(i + DELAY)] |= bit;
        // The proposal is pending during preflight. Either edit may
        // become authoritative (including a refusal on an incomplete hold).
        if let Some(p) = phase.proposal {
            masks[p.replacement.camera(i + DELAY)] |= bit;
        }
    }
    masks
}

#[test]
fn missing_entry_never_uses_an_adjacent_picture_or_a_different_camera() {
    let mut plan = Pictures {
        angles: std::array::from_fn(|_| Vec::new()),
        banks: 2,
        count: 1,
    };
    plan.angles[5] = vec![None, Some(vec![3, 1, 4])];
    assert_eq!(plan.get(5, 127).unwrap(), (1, &[3, 1, 4][..]));
    assert!(plan.get(5, 128).is_err());
    assert!(plan.get(4, 127).is_err());
}

#[test]
fn late_recut_needs_both_possible_endings_at_the_original_bank_phase() {
    let replay = replay_pipeline::Insert::new(127..177, 574).unwrap();
    let old = replay_pipeline::AngleCut::new(replay, [1, 5], 49).unwrap();
    let proposal =
        super::super::recut::Proposal::parse("B:49:A:1", Rotation::Edited(old), replay).unwrap();
    let phase = Phase {
        rotation: Rotation::Edited(old),
        replay: Some(replay),
        proposal: Some(proposal),
        ..Default::default()
    };
    assert_eq!(required(phase, 574..624, 8), [1, 255, 0, 0, 0, 1, 0, 0]);
    assert_eq!(required(phase, 574..575, 8), [0, 128, 0, 0, 0, 0, 0, 0]);
    assert_eq!(required(phase, 623..624, 8), [1, 0, 0, 0, 0, 1, 0, 0]);
    let all = (1u64 << 50) - 1;
    let last = 1u64 << 26;
    assert_eq!(
        required(phase, 574..624, 50),
        [last, all ^ last, 0, 0, 0, last, 0, 0]
    );
    assert_eq!(required(phase, 574..624, 2), [1, 3, 0, 0, 0, 1, 0, 0]);
    // The ordinary feed resumes at output 624, read tick 636 (C).
    assert_eq!(required(phase, 624..625, 8), [0, 0, 1, 0, 0, 0, 0, 0]);
}

#[test]
fn fixed_pair_and_short_range_need_only_reachable_references() {
    let phase = Phase {
        rotation: Rotation::Gh,
        ..Default::default()
    };
    assert_eq!(required(phase, 12..14, 8), [0, 0, 0, 0, 0, 0, 16, 32]);
    assert_eq!(required(phase, 0..188, 8), [0, 0, 0, 0, 0, 0, 255, 255]);
    assert_eq!(required(Phase::default(), 0..188, 8), [255; 8]);
}
