//! Single-picture CLF execution on persistent horizontal bands.
//! One immutable input is shared. Each band has exactly one writer.
use crate::{
    clf::Transform,
    v210::{FRAME_BYTES, ROW_BYTES},
};
use anyhow::{Result, ensure};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
};

struct Parts {
    next: AtomicUsize,
    output: Vec<Mutex<Vec<u8>>>,
}

impl Parts {
    fn start(i: usize, count: usize) -> usize {
        i * (FRAME_BYTES / ROW_BYTES) / count * ROW_BYTES
    }

    fn render(&self, input: &[u8], lut: &Transform, fixed: Option<usize>) -> Result<()> {
        loop {
            // Dispatch and completion channels order successive pictures.
            // The counter only assigns unique bands within this picture.
            let i = fixed.unwrap_or_else(|| self.next.fetch_add(1, Ordering::Relaxed));
            let Some(part) = self.output.get(i) else {
                break;
            };
            let start = Self::start(i, self.output.len());
            let mut bytes = part
                .try_lock()
                .map_err(|_| anyhow::anyhow!("CLF band unavailable"))?;
            input[start..]
                .as_chunks::<ROW_BYTES>()
                .0
                .iter()
                .zip(bytes.as_chunks_mut::<ROW_BYTES>().0)
                .try_for_each(|(a, b)| lut.row(a, b))?;
            if fixed.is_some() {
                break;
            }
        }
        Ok(())
    }
}

type Job = (Arc<Vec<u8>>, Arc<Parts>);
struct Lane {
    submit: SyncSender<Job>,
    done: Receiver<Result<()>>,
}

pub struct Bands {
    parts: Arc<Parts>,
    busy: bool,
    lanes: Vec<Lane>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl Bands {
    pub fn new(transform: &Arc<Transform>, count: usize) -> Result<Self> {
        Self::partitioned(transform, count, count)
    }

    /// With more bands than workers, workers claim the next available
    /// group on completion. Always expose rows in picture order.
    pub fn partitioned(transform: &Arc<Transform>, count: usize, parts: usize) -> Result<Self> {
        ensure!((2..=16).contains(&count), "expected 2–16 workers");
        ensure!(
            (count..=128).contains(&parts),
            "expected one band per worker up to 128 bands"
        );
        let output = (0..parts)
            .map(|i| {
                let len = Parts::start(i + 1, parts) - Parts::start(i, parts);
                Mutex::new(vec![0; len])
            })
            .collect();
        let mut pool = Self {
            parts: Arc::new(Parts {
                output,
                next: AtomicUsize::new(0),
            }),
            busy: false,
            lanes: Vec::with_capacity(count),
            workers: Vec::with_capacity(count),
        };
        for i in 0..count {
            let fixed = (parts == count).then_some(i);
            let (submit, jobs) = sync_channel::<Job>(1);
            let (reply, done) = sync_channel(1);
            let lut = Arc::clone(transform);
            pool.workers
                .push(
                    thread::Builder::new()
                        .name(format!("clf-{i}"))
                        .spawn(move || {
                            while let Ok((input, parts)) = jobs.recv() {
                                let result = parts.render(&input, &lut, fixed);
                                drop(input);
                                drop(parts);
                                if reply.send(result).is_err() {
                                    break;
                                }
                            }
                        })?,
                );
            pool.lanes.push(Lane { submit, done });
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
        if self.busy {
            self.stop();
            anyhow::bail!("interrupted CLF render");
        }
        self.busy = true;
        self.parts.next.store(0, Ordering::Relaxed);
        for lane in &mut self.lanes {
            if lane
                .submit
                .send((Arc::clone(input), Arc::clone(&self.parts)))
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
            let Ok(status) = lane.done.recv() else {
                self.stop();
                anyhow::bail!("CLF worker stopped");
            };
            result = result.and(status);
        }
        self.busy = false;
        result?;
        let parts = Arc::get_mut(&mut self.parts).expect("all workers returned their bands");
        Ok(parts
            .output
            .iter_mut()
            .map(|band| band.get_mut().expect("successful band").as_slice()))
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
