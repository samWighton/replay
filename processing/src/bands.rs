//! Single-picture CLF execution on persistent horizontal bands.
//! One immutable input is shared; each worker owns disjoint output rows.
use crate::{
    clf::Transform,
    v210::{FRAME_BYTES, ROW_BYTES},
};
use anyhow::{Result, ensure};
use std::{
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

type Job = (Arc<Vec<u8>>, Vec<u8>);
struct Lane {
    submit: SyncSender<Job>,
    done: Receiver<(Vec<u8>, Result<()>)>,
    output: Vec<u8>,
}

pub struct Bands {
    lanes: Vec<Lane>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl Bands {
    pub fn new(transform: &Arc<Transform>, count: usize) -> Result<Self> {
        ensure!((2..=16).contains(&count), "expected 2–16 bands");
        let mut pool = Self {
            lanes: Vec::with_capacity(count),
            workers: Vec::with_capacity(count),
        };
        let rows = FRAME_BYTES / ROW_BYTES;
        for i in 0..count {
            let start = i * rows / count * ROW_BYTES;
            let end = (i + 1) * rows / count * ROW_BYTES;
            let (submit, jobs) = sync_channel::<Job>(1);
            let (reply, done) = sync_channel(1);
            let lut = Arc::clone(transform);
            pool.workers
                .push(
                    thread::Builder::new()
                        .name(format!("clf-{i}"))
                        .spawn(move || {
                            while let Ok((input, mut output)) = jobs.recv() {
                                let result = input[start..end]
                                    .as_chunks::<ROW_BYTES>()
                                    .0
                                    .iter()
                                    .zip(output.as_chunks_mut::<ROW_BYTES>().0)
                                    .try_for_each(|(a, b)| lut.row(a, b));
                                drop(input);
                                if reply.send((output, result)).is_err() {
                                    break;
                                }
                            }
                        })?,
                );
            pool.lanes.push(Lane {
                submit,
                done,
                output: vec![0; end - start],
            });
        }
        Ok(pool)
    }

    /// Return all input references before the caller can refill the frame,
    /// even if one transform failed. Discard the entire output on error.
    pub fn frame(&mut self, input: &Arc<Vec<u8>>, output: &mut [u8]) -> Result<()> {
        ensure!(
            input.len() == FRAME_BYTES && output.len() == FRAME_BYTES,
            "expected 1080p v210 frame"
        );
        ensure!(!self.lanes.is_empty(), "CLF workers stopped");
        for lane in &mut self.lanes {
            if lane
                .submit
                .send((Arc::clone(input), std::mem::take(&mut lane.output)))
                .is_err()
            {
                self.stop();
                anyhow::bail!("CLF worker stopped");
            }
        }
        let mut result = Ok(());
        let mut start = 0;
        for lane in &mut self.lanes {
            let Ok((bytes, status)) = lane.done.recv() else {
                self.stop();
                anyhow::bail!("CLF worker stopped");
            };
            lane.output = bytes;
            let end = start + lane.output.len();
            result = result.and(status);
            if result.is_ok() {
                output[start..end].copy_from_slice(&lane.output);
            }
            start = end;
        }
        result
    }
    fn stop(&mut self) {
        self.lanes.clear();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl Drop for Bands {
    fn drop(&mut self) {
        self.stop();
    }
}
