//! Rehearsal fixtures only. Store one already-scaled v210 line for
//! every six identical lines of a nearest-neighbour 180p enlargement.
//! MXL, capture, replay and rendering still use full 1080 pictures.
use replay_processing::v210::{FRAME_BYTES, ROW_BYTES};
use std::sync::Arc;

const REPEAT: usize = 6;
const GROUP: usize = ROW_BYTES * REPEAT;
pub(super) const BYTES: usize = FRAME_BYTES / REPEAT;
pub(super) const FRAMES: usize = 50;

type Picture = Arc<Vec<u8>>;

// One worker can hold a picture and one more can be queued. A
// future offer cached while skipping gaps occupies the active slot.
pub(super) struct Scratch {
    current: Vec<Picture>,
    spare: Vec<[Picture; 2]>,
}

impl Scratch {
    pub(super) fn new(width: usize) -> Self {
        // Touch every page during setup, including the spare used
        // only when the proxy worker has fallen behind.
        let blank = || Arc::new(vec![0xff; FRAME_BYTES]);
        Self {
            current: (0..width).map(|_| blank()).collect(),
            spare: (0..width).map(|_| [blank(), blank()]).collect(),
        }
    }

    pub(super) fn prepare(&mut self, originals: &[Picture]) -> anyhow::Result<&mut Vec<Picture>> {
        anyhow::ensure!(
            originals.len() == self.current.len(),
            "wrong motion shard width"
        );
        for ((picture, pair), input) in self.current.iter_mut().zip(&mut self.spare).zip(originals)
        {
            if Arc::get_mut(picture).is_none() {
                let free = pair
                    .iter_mut()
                    .find(|p| Arc::strong_count(p) == 1)
                    .ok_or_else(|| anyhow::anyhow!("too many motion loans"))?;
                std::mem::swap(picture, free);
            }
            expand(
                input,
                Arc::get_mut(picture).expect("exclusive motion buffer"),
            );
        }
        Ok(&mut self.current)
    }
}

#[test]
fn active_and_queued_inputs_survive_the_next_picture() {
    let mut scratch = Scratch::new(2);
    let input = |i| [Arc::new(vec![i; BYTES]), Arc::new(vec![i + 1; BYTES])];
    let first = scratch.prepare(&input(1)).unwrap()[0].clone();
    let second = scratch.prepare(&input(3)).unwrap()[0].clone();
    let third = scratch.prepare(&input(5)).unwrap()[0].clone();
    assert!(scratch.prepare(&input(7)).is_err());
    assert!(first.iter().all(|&v| v == 1));
    assert!(second.iter().all(|&v| v == 3));
    drop(first);
    let next = scratch.prepare(&input(7)).unwrap();
    assert_eq!(next[0][0], 7);
    assert_eq!(next[1][0], 8);
    assert_eq!(third[0], 5);
}

pub(super) fn expand(src: &[u8], dst: &mut [u8]) {
    assert_eq!(src.len(), BYTES);
    assert_eq!(dst.len(), FRAME_BYTES);
    for (line, group) in src
        .as_chunks::<ROW_BYTES>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<GROUP>().0)
    {
        for row in group.as_chunks_mut::<ROW_BYTES>().0 {
            row.copy_from_slice(line);
        }
    }
}

// Compare all bytes between the independently checked stamps or edge
// rows. A single matching line per group is insufficient.
pub(super) fn matches(frame: &[u8], reference: &[u8], edge: usize) -> bool {
    if frame.len() != FRAME_BYTES || edge > ROW_BYTES {
        return false;
    }
    if reference.len() == FRAME_BYTES {
        let range = edge..FRAME_BYTES - edge;
        return frame[range.clone()] == reference[range];
    }
    reference.len() == BYTES
        && frame
            .as_chunks::<GROUP>()
            .0
            .iter()
            .zip(reference.as_chunks::<ROW_BYTES>().0)
            .enumerate()
            .all(|(i, (group, expected))| {
                group
                    .as_chunks::<ROW_BYTES>()
                    .0
                    .iter()
                    .enumerate()
                    .all(|(j, row)| {
                        let from = if i == 0 && j == 0 { edge } else { 0 };
                        let to = if i + 1 == BYTES / ROW_BYTES && j + 1 == REPEAT {
                            ROW_BYTES - edge
                        } else {
                            ROW_BYTES
                        };
                        row[from..to] == expected[from..to]
                    })
            })
}

#[test]
fn fresh_stamps_cannot_hide_an_old_motion_body() {
    use super::Camera;
    let original = vec![0x31; BYTES];
    let mut stale = original.clone();
    stale[BYTES / 2] ^= 1;
    let mut full = vec![0; FRAME_BYTES];
    expand(&stale, &mut full);
    Camera::stamp(&mut full, 149, 7);
    assert!(!Camera::matches(&full, 149, 7, Some(&original)));
    expand(&original, &mut full);
    Camera::stamp(&mut full, 149, 7);
    assert!(Camera::matches(&full, 149, 7, Some(&original)));
    assert!(!Camera::matches(&full, 141, 7, Some(&original)));
    assert!(!Camera::matches(&full, 149, 6, Some(&original)));
}

#[test]
fn only_exempt_the_two_actual_edges() {
    let src: Vec<_> = (0..BYTES).map(|n| (n / ROW_BYTES) as u8).collect();
    let mut dst = vec![0; FRAME_BYTES];
    expand(&src, &mut dst);
    assert!(matches(&dst, &src, 0));
    for (n, row) in dst.as_chunks::<ROW_BYTES>().0.iter().enumerate() {
        assert!(row.iter().all(|&v| usize::from(v) == n / 6));
    }
    for edge in [4, ROW_BYTES] {
        for index in [
            0,
            edge - 1,
            edge,
            ROW_BYTES,
            GROUP - 1,
            GROUP,
            FRAME_BYTES - GROUP,
            FRAME_BYTES - ROW_BYTES - 1,
            FRAME_BYTES - edge - 1,
            FRAME_BYTES - edge,
            FRAME_BYTES - 1,
        ] {
            dst[index] ^= 1;
            assert_eq!(
                matches(&dst, &src, edge),
                !(edge..FRAME_BYTES - edge).contains(&index)
            );
            dst[index] ^= 1;
        }
    }
    assert!(!matches(&dst, &src[..BYTES - 1], 4));
}

#[test]
fn spare_buffers_are_per_camera_even_when_a_group_lags() {
    let mut scratch = Scratch::new(2);
    let source = [Arc::new(vec![4; BYTES]), Arc::new(vec![7; BYTES])];
    let first = scratch.prepare(&source).unwrap().clone();
    let second = scratch.prepare(&source).unwrap().clone();
    let third = scratch.prepare(&source).unwrap();
    for i in 0..2 {
        assert!(!Arc::ptr_eq(&first[i], &second[i]));
        assert!(!Arc::ptr_eq(&first[i], &third[i]));
        assert!(!Arc::ptr_eq(&second[i], &third[i]));
    }
    drop(first);
    let next = scratch.prepare(&source).unwrap();
    assert_eq!(next[0][FRAME_BYTES - 1], 4);
    assert_eq!(next[1][FRAME_BYTES - 1], 7);
}
