//! One bounded spare for a presentation arriving just after a batch
//! closes. Never hold the cache lock during a picture copy or render.
use super::{BYTES, Job};
use replay_pipeline::Insert;
use std::sync::{Arc, Mutex};

struct Entry {
    key: Option<(usize, usize, bool)>,
    pixels: Arc<Vec<u8>>,
}

pub(super) struct Last {
    clip: Insert,
    entry: Mutex<Entry>,
}

impl Last {
    pub(super) fn new(clip: Insert) -> Self {
        Self {
            clip,
            entry: Mutex::new(Entry {
                key: None,
                pixels: Arc::new(vec![0xff; BYTES]),
            }),
        }
    }

    // Only the verified leader's independent copy can enter this slot.
    // Its own handoff has already been offered. The worker keeps the
    // displaced spare and reads the saved copy to serve its followers.
    pub(super) fn retain(
        &self,
        leader: usize,
        camera: usize,
        look: bool,
        pixels: &mut Vec<u8>,
    ) -> Option<Arc<Vec<u8>>> {
        let mut entry = self.entry.try_lock().ok()?;
        if entry.key.is_some_and(|(i, _, _)| i >= leader) {
            return None;
        }
        std::mem::swap(Arc::get_mut(&mut entry.pixels)?, pixels);
        entry.key = Some((leader, camera, look));
        Some(entry.pixels.clone())
    }

    pub(super) fn find(&self, job: &Job, look: bool) -> Option<(usize, Arc<Vec<u8>>)> {
        let original = self.clip.timestamp(job.source as u64)?;
        if job.draft {
            return None;
        }
        let entry = self.entry.try_lock().ok()?;
        let (leader, camera, alternate) = entry.key?;
        (leader < job.source
            && camera == job.angle
            && alternate == look
            && self.clip.timestamp(leader as u64) == Some(original))
        .then(|| (leader, entry.pixels.clone()))
    }
}

#[test]
fn held_copies_cannot_be_replaced_and_timestamps_angles_and_looks_must_match() {
    let clip = Insert::at_speed(127..139, 574, replay_pipeline::ReplaySpeed::Quarter).unwrap();
    let last = Last::new(clip);
    let mut pixels = vec![4; BYTES];
    let mut job = Job {
        source: 577,
        angle: 1,
        draft: false,
        submitted_us: 0,
        released: 0,
        pixels: Default::default(),
        _permit: None,
    };
    assert!(last.find(&job, true).is_none());
    let lease = last.retain(575, 1, true, &mut pixels).unwrap();
    assert_eq!(pixels[0], 0xff);
    assert!(last.retain(578, 5, false, &mut pixels).is_none());
    assert!(Arc::ptr_eq(&lease, &last.find(&job, true).unwrap().1));
    assert!(last.find(&job, false).is_none());
    job.angle = 5;
    assert!(last.find(&job, true).is_none());
    job.angle = 1;
    job.draft = true;
    assert!(last.find(&job, true).is_none());
    job.draft = false;
    for i in [574, 575, 578, 622] {
        job.source = i;
        assert!(last.find(&job, true).is_none());
    }
    drop(lease);
    assert!(last.retain(578, 5, false, &mut pixels).is_some());
    assert_eq!(pixels[0], 4);
    assert!(last.retain(574, 1, true, &mut pixels).is_none());
}
