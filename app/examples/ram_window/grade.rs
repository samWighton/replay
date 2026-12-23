//! Private processing experiment. Swap one selected read into a bounded
//! worker pool. Neither storage nor the desk waits for a grade to finish.
use super::{BYTES, CAMERAS, Camera, DELAY, Mode};
use anyhow::{Result, ensure};
use replay_mxl::publication_offset_us;
use replay_processing::{clf, v210::ROW_BYTES};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
};

const INPUTS: usize = 12;
const BUDGET_US: u64 = 240_000;

struct Job {
    source: usize,
    released: u64,
    angle: usize,
    pixels: Vec<u8>,
}

#[derive(Clone)]
pub(super) struct SendGrade {
    jobs: SyncSender<Job>,
    free: Arc<Mutex<Receiver<Vec<u8>>>>,
}

impl SendGrade {
    pub fn submit(&self, camera: &mut Camera, tick: usize, released: u64) {
        if !camera.id.is_multiple_of(2) {
            return;
        }
        // A missed submission is a missing result, never a licence to
        // hold up capture. One even camera is selected on each turn.
        let Some(mut pixels) = self.free.try_lock().ok().and_then(|rx| rx.try_recv().ok()) else {
            return;
        };
        std::mem::swap(&mut pixels, &mut camera.output);
        self.jobs
            .try_send(Job {
                source: tick - DELAY,
                released,
                angle: camera.id,
                pixels,
            })
            .expect("one queued job per borrowed input");
    }
}

struct Reference {
    transform: clf::Transform,
    outputs: Vec<Vec<Vec<u8>>>,
}

impl Reference {
    fn new(mode: Mode<'_>, path: &Path) -> Result<Self> {
        let transform = clf::load(path)?;
        let mut outputs = Vec::new();
        for id in (0..CAMERAS).step_by(2) {
            let mut angle = Vec::new();
            for bank in mode.sources(id, 1)? {
                let mut graded = vec![0; BYTES];
                transform.frame(&bank[0], &mut graded)?;
                angle.push(graded);
            }
            outputs.push(angle);
        }
        Ok(Self { transform, outputs })
    }

    fn check(&self, j: &Job, output: &[u8]) -> Result<()> {
        let expected_pair = ((j.source + DELAY) / 25) % (CAMERAS / 2);
        ensure!(j.angle == expected_pair * 2, "wrong camera at cut");
        let angle = &self.outputs[expected_pair];
        let expected = &angle[j.source % angle.len()];
        let middle = ROW_BYTES..BYTES - ROW_BYTES;
        ensure!(
            expected[middle.clone()] == output[middle],
            "graded body mismatch"
        );
        // The synthetic time stamp changes the edge rows on every turn.
        let mut edge = [0; ROW_BYTES];
        for start in [0, BYTES - ROW_BYTES] {
            let range = start..start + ROW_BYTES;
            self.transform.row(&j.pixels[range.clone()], &mut edge)?;
            ensure!(output[range] == edge, "graded edge mismatch");
        }
        Ok(())
    }
}

type Completions = Vec<(usize, u64)>;
pub(super) struct Pool {
    pub submit: SendGrade,
    workers: Vec<JoinHandle<Result<Completions>>>,
    reference: Arc<Reference>,
}

impl Pool {
    pub fn new(mode: Mode<'_>, lanes: usize, path: &Path, count: usize) -> Result<Self> {
        let reference = Arc::new(Reference::new(mode, path)?);
        let (jobs, rx) = sync_channel::<Job>(INPUTS);
        let rx = Arc::new(Mutex::new(rx));
        let (recycle, free) = sync_channel(INPUTS);
        for _ in 0..INPUTS {
            recycle.send(vec![0; BYTES])?;
        }
        let mut workers = Vec::new();
        for _ in 0..lanes {
            let rx = rx.clone();
            let recycle = recycle.clone();
            let reference = reference.clone();
            workers.push(thread::spawn(move || -> Result<_> {
                let mut output = vec![0xff; BYTES];
                let mut completed = Vec::with_capacity(count);
                loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok(job) = job else { break };
                    reference.transform.frame(&job.pixels, &mut output)?;
                    reference.check(&job, &output)?;
                    completed.push((job.source, publication_offset_us(job.released)?));
                    recycle.send(job.pixels)?;
                }
                Ok(completed)
            }));
        }
        Ok(Self {
            submit: SendGrade {
                jobs,
                free: Arc::new(Mutex::new(free)),
            },
            workers,
            reference,
        })
    }

    pub fn finish(self, count: usize) -> Result<(bool, serde_json::Value)> {
        drop(self.submit.jobs);
        let mut results = vec![None; count - DELAY];
        let lanes = self.workers.len();
        for worker in self.workers {
            for (source, us) in worker
                .join()
                .map_err(|_| anyhow::anyhow!("grade panicked"))??
            {
                ensure!(results[source].replace(us).is_none(), "duplicate grade");
            }
        }
        let missing: Vec<_> = results
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.is_none().then_some(i))
            .collect();
        let late: Vec<_> = results
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.is_some_and(|v| v >= BUDGET_US).then_some(i))
            .collect();
        let mut times: Vec<_> = results.into_iter().flatten().collect();
        times.sort_unstable();
        let n = times.len();
        Ok((
            missing.is_empty() && late.is_empty(),
            serde_json::json!({
                "process_list":self.reference.transform.id,"workers":lanes,"input_slots":INPUTS,
                "verified":n,"budget_us":BUDGET_US,"missing":missing,"late":late,
                "finish_us":{"median":times.get(n/2),"p95":times.get((95*n).div_ceil(100).saturating_sub(1)),"max":times.last()}
            }),
        ))
    }
}
