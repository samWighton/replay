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
    /// even if one transform failed. Only a complete frame is exposed.
    pub fn render(&mut self, input: &Arc<Vec<u8>>) -> Result<impl Iterator<Item = &[u8]>> {
        self.render_while(input, || ()).1
    }

    /// Run independent coordinator work once, even if dispatch fails.
    /// Drain every launched job before either result reaches the caller.
    pub fn render_while<T>(
        &mut self,
        input: &Arc<Vec<u8>>,
        work: impl FnOnce() -> T,
    ) -> (T, Result<impl Iterator<Item = &[u8]>>) {
        let dispatched = self.submit(input);
        let other = work();
        let rows = dispatched.and_then(|()| self.collect());
        (other, rows)
    }

    fn submit(&mut self, input: &Arc<Vec<u8>>) -> Result<()> {
        ensure!(input.len() == FRAME_BYTES, "expected 1080p v210 frame");
        ensure!(!self.lanes.is_empty(), "CLF workers stopped");
        // A caller that caught a panic in its callback must never see
        // the abandoned response as the result of a new dispatch.
        if self.lanes.iter().any(|lane| lane.output.is_empty()) {
            self.stop();
            anyhow::bail!("interrupted CLF render");
        }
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
        Ok(())
    }

    fn collect(&mut self) -> Result<impl Iterator<Item = &[u8]>> {
        let mut result = Ok(());
        for lane in &mut self.lanes {
            let Ok((bytes, status)) = lane.done.recv() else {
                self.stop();
                anyhow::bail!("CLF worker stopped");
            };
            lane.output = bytes;
            result = result.and(status);
        }
        result?;
        Ok(self.lanes.iter().map(|lane| lane.output.as_slice()))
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
