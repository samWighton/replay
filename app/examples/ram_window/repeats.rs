//! Share an in-flight final grade only between presentations of the
//! same held camera picture and look. Workers never wait for a render.
//! Once a batch closes, a later repeat can start a new batch.
use super::{BYTES, Completion, Completions, Job, Worker, publication_offset_us};
use anyhow::{Result, ensure};
use replay_pipeline::Insert;
use std::sync::Mutex;
#[path = "last_grade.rs"]
mod last_grade;

pub(super) type Followers = [Option<Job>; 3];

pub(super) fn receipts(rows: &[Completion]) -> Vec<(usize, usize)> {
    let mut pairs = rows
        .iter()
        .filter_map(|row| row.shared_from.map(|from| (row.source, from)))
        .collect::<Vec<_>>();
    pairs.sort_unstable();
    pairs
}

struct Flight {
    camera: usize,
    alternate: bool,
    leader: usize,
    followers: Followers,
}

pub(super) struct Groups {
    last: Option<last_grade::Last>,
    insert: Insert,
    active: Vec<Mutex<Option<Flight>>>,
}

pub(super) enum Admission<'a> {
    Saved(usize, std::sync::Arc<Vec<u8>>),
    Independent,
    Lead(Leader<'a>),
    Joined,
}

pub(super) struct Leader<'a>(&'a Mutex<Option<Flight>>);

pub(super) struct Batch {
    pending: Followers,
    pixels: Vec<u8>,
}

impl Batch {
    pub fn reuse(
        &mut self,
        job: &Job,
        leader: usize,
        pixels: std::sync::Arc<Vec<u8>>,
        output: &mut Vec<u8>,
        worker: &Worker<'_>,
        completed: &mut Completions,
    ) -> Result<()> {
        debug_assert!(self.pending.iter().all(Option::is_none));
        self.pending[0] = Some(job.clone());
        self.deliver(leader, output, worker, completed, Some(pixels), true)
    }
    pub fn new(enabled: bool) -> Self {
        Self {
            pending: Default::default(),
            pixels: if enabled {
                vec![0xff; BYTES]
            } else {
                Vec::new()
            },
        }
    }

    // Keep the verified bytes independent of the staging spare. The
    // publisher can take the leader while its followers are checked.
    pub fn save(&mut self, leader: Leader<'_>, verified: &[u8]) -> u64 {
        self.pending = leader.close();
        if self.pending[0].is_some() {
            self.pending
                .sort_unstable_by_key(|j| j.as_ref().map_or(usize::MAX, |j| j.source));
            let start = super::super::thread_us();
            self.pixels.copy_from_slice(verified);
            return super::super::thread_us().saturating_sub(start);
        }
        0
    }

    pub fn finish(
        &mut self,
        leader: usize,
        output: &mut Vec<u8>,
        worker: &Worker<'_>,
        completed: &mut Completions,
    ) -> Result<()> {
        let saved = self.pending[0].as_ref().and_then(|job| {
            let groups = worker.reference.groups.as_ref()?;
            let cache = groups.last.as_ref()?;
            let next = leader + self.pending.iter().flatten().count() + 1;
            if groups.insert.timestamp(leader as u64) != groups.insert.timestamp(next as u64) {
                return None;
            }
            cache.retain(
                leader,
                job.angle,
                worker.reference.select(leader).1,
                &mut self.pixels,
            )
        });
        self.deliver(leader, output, worker, completed, saved, false)
    }

    fn deliver(
        &mut self,
        leader: usize,
        output: &mut Vec<u8>,
        worker: &Worker<'_>,
        completed: &mut Completions,
        saved: Option<std::sync::Arc<Vec<u8>>>,
        cached: bool,
    ) -> Result<()> {
        let count = self.pending.iter().flatten().count();
        for (i, slot) in self.pending[..count].iter_mut().enumerate() {
            let job = slot.take().unwrap();
            let started_us = publication_offset_us(job.released)?;
            let cpu = super::super::thread_us();
            if let Some(shared) = &saved {
                output.copy_from_slice(shared);
            } else if i + 1 == count {
                std::mem::swap(output, &mut self.pixels);
            } else {
                output.copy_from_slice(&self.pixels);
            }
            let render_cpu_us = super::super::thread_us().saturating_sub(cpu);
            let rendered_us = publication_offset_us(job.released)?;
            let (_, alternate) = worker.reference.select(job.source);
            worker.reference.verify(&job, output, alternate)?;
            let finish_us = worker.offer(&job, output)?;
            ensure!(
                job.submitted_us <= started_us
                    && started_us <= rendered_us
                    && rendered_us <= finish_us,
                "TAI moved backwards during repeat"
            );
            completed.graded.push(Completion {
                cached,
                shared_from: Some(leader),
                copy_cpu_us: 0,
                alternate,
                source: job.source,
                camera: job.angle,
                worker: worker.lane,
                submitted_us: job.submitted_us,
                started_us,
                rendered_us,
                finish_us,
                render_cpu_us,
                sleep_us: 0,
            });
        }
        Ok(())
    }
}

impl Leader<'_> {
    pub fn close(self) -> Followers {
        self.0.lock().unwrap().take().unwrap().followers
    }
}

impl Groups {
    pub fn cached(&self, rows: &[Completion]) -> Option<Vec<usize>> {
        self.last.as_ref()?;
        let mut saved: Vec<_> = rows.iter().filter(|r| r.cached).map(|r| r.source).collect();
        saved.sort_unstable();
        Some(saved)
    }
    pub fn keep_last(mut self, enabled: bool) -> Self {
        self.last = enabled.then(|| last_grade::Last::new(self.insert));
        self
    }
    pub fn new(insert: Insert) -> Option<Self> {
        (insert.speed().repeats() > 1).then(|| Self {
            last: None,
            insert,
            active: insert.recorded().map(|_| Mutex::default()).collect(),
        })
    }

    pub fn admit(&self, job: &Job, alternate: bool) -> Admission<'_> {
        let Some(media) = self
            .insert
            .timestamp(job.source as u64)
            .filter(|_| !job.draft)
        else {
            return Admission::Independent;
        };
        let index = usize::try_from(media - self.insert.recorded().start).unwrap();
        // The normal-speed lead-in and exit have no followers. Skip both
        // the saved-picture lookup and the in-flight batch lock.
        if self
            .insert
            .section()
            .is_some_and(|(a, b)| !(a..b).contains(&(index as u64)))
        {
            return Admission::Independent;
        }
        if let Some((leader, pixels)) = self
            .last
            .as_ref()
            .and_then(|cache| cache.find(job, alternate))
        {
            return Admission::Saved(leader, pixels);
        }
        let cell = &self.active[index];
        let Ok(mut state) = cell.try_lock() else {
            return Admission::Independent;
        };
        if let Some(flight) = state.as_mut() {
            // Never defer an earlier deadline behind a later one. The
            // camera resolves one HQ Flow for the life of this rehearsal.
            if flight.camera == job.angle
                && flight.alternate == alternate
                && flight.leader < job.source
                && let Some(slot) = flight.followers.iter_mut().find(|s| s.is_none())
            {
                *slot = Some(job.clone());
                return Admission::Joined;
            }
            return Admission::Independent;
        }
        *state = Some(Flight {
            camera: job.angle,
            alternate,
            leader: job.source,
            followers: Default::default(),
        });
        Admission::Lead(Leader(cell))
    }
}

#[test]
fn only_repeated_originals_enter_a_batch() {
    let clip =
        Insert::with_section(127..139, 574, replay_pipeline::ReplaySpeed::Quarter, 2..4).unwrap();
    let groups = Groups::new(clip).unwrap().keep_last(true);
    let mut job = Job {
        _permit: None,
        draft: false,
        source: 574,
        released: 0,
        submitted_us: 0,
        angle: 1,
        pixels: Default::default(),
    };
    for i in 574..592 {
        job.source = i;
        match groups.admit(&job, true) {
            Admission::Independent => assert!(!(576..584).contains(&i)),
            Admission::Lead(batch) => {
                assert!((576..584).contains(&i));
                assert!(batch.close().iter().all(Option::is_none));
            }
            _ => panic!("no other batch active"),
        }
    }
}

#[test]
fn batches_cannot_cross_timestamp_angle_look_or_draft_boundaries() {
    use Admission::*;
    use replay_pipeline::ReplaySpeed;
    let clip = Insert::at_speed(127..139, 574, ReplaySpeed::Quarter).unwrap();
    let groups = Groups::new(clip).unwrap();
    let mut job = Job {
        _permit: None,
        draft: false,
        source: 575,
        released: 0,
        submitted_us: 0,
        angle: 1,
        pixels: Default::default(),
    };
    let Lead(batch) = groups.admit(&job, true) else {
        panic!()
    };
    job.source = 574;
    assert!(matches!(groups.admit(&job, true), Independent));
    job.source = 576;
    assert!(matches!(groups.admit(&job, false), Independent));
    job.angle = 5;
    assert!(matches!(groups.admit(&job, true), Independent));
    job.angle = 1;
    job.draft = true;
    assert!(matches!(groups.admit(&job, true), Independent));
    job.draft = false;
    assert!(matches!(groups.admit(&job, true), Joined));
    job.source = 578;
    let Lead(next) = groups.admit(&job, true) else {
        panic!()
    };
    assert!(next.close().iter().all(Option::is_none));
    let [Some(held), None, None] = batch.close() else {
        panic!()
    };
    assert_eq!(held.source, 576);
    job.source = 577;
    assert!(matches!(groups.admit(&job, true), Lead(_)));
    job.source = 622;
    assert!(matches!(groups.admit(&job, true), Independent));
}

#[test]
fn racing_close_either_keeps_the_input_or_leaves_a_worker_responsible() {
    use std::sync::Arc;
    let clip = Insert::at_speed(127..139, 574, replay_pipeline::ReplaySpeed::Quarter).unwrap();
    let groups = Groups::new(clip).unwrap();
    let original = Job {
        _permit: Some(Arc::new(Vec::new())),
        pixels: Arc::new(vec![73]),
        draft: false,
        source: 574,
        released: 1000,
        angle: 1,
        submitted_us: 900,
    };
    for _ in 0..32 {
        let Admission::Lead(leader) = groups.admit(&original, true) else {
            panic!()
        };
        std::thread::scope(|s| {
            let threads = [1, 2, 3].map(|n| {
                let mut job = original.clone();
                let groups = &groups;
                job.source += n;
                // Simulate only one open batch. Keep any worker which
                // arrives after close responsible for its independent job.
                s.spawn(move || match groups.admit(&job, true) {
                    Admission::Saved(..) => unreachable!(),
                    Admission::Independent => (false, None),
                    Admission::Joined => (true, None),
                    Admission::Lead(batch) => (false, Some(batch.close())),
                })
            });
            let mut pending = vec![leader.close()];
            let joined = threads.map(|t| {
                let (joined, other) = t.join().unwrap();
                pending.extend(other);
                joined
            });
            for (i, expected) in joined.into_iter().enumerate() {
                let count = pending
                    .iter()
                    .flatten()
                    .flatten()
                    .filter(|j| j.source == 575 + i)
                    .count();
                assert_eq!(count, usize::from(expected));
            }
        });
        assert_eq!(Arc::strong_count(&original.pixels), 1);
        assert_eq!(Arc::strong_count(original._permit.as_ref().unwrap()), 1);
    }
}
