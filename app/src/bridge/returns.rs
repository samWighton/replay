//! One pair at a time. The helper owns only the copied Preview frame;
//! control, MXL readers and publication sampling remain on the caller.
use super::encode;
use anyhow::{Context, Result};
use std::{
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
};

struct Worker {
    send: SyncSender<Vec<u8>>,
    receive: Receiver<(Vec<u8>, Result<Vec<u8>>)>,
}

#[derive(Default)]
pub(super) struct Encoder {
    rgb: Vec<u8>,
    worker: Option<Worker>,
}

impl Encoder {
    #[cfg(test)]
    pub(super) fn paired(&self) -> bool {
        self.worker.is_some()
    }

    pub(super) fn with_worker(run: impl FnOnce(Self) -> Result<()>) -> Result<()> {
        thread::scope(|scope| {
            let (send, jobs) = sync_channel::<Vec<u8>>(0);
            let (done, receive) = sync_channel(0);
            let helper = thread::Builder::new()
                .name("preview-jpeg".into())
                .spawn_scoped(scope, move || {
                    let mut rgb = Vec::new();
                    while let Ok(frame) = jobs.recv() {
                        let jpeg = encode(&frame, &mut rgb);
                        if done.send((frame, jpeg)).is_err() {
                            break;
                        }
                    }
                });
            // A process with no thread budget can still return a serial pair.
            let worker = helper.ok().map(|_| Worker { send, receive });
            run(Self {
                rgb: Vec::new(),
                worker,
            })
        })
    }

    pub(super) fn images(
        &mut self,
        frames: &mut [Vec<u8>],
        present: [bool; 2],
    ) -> Result<[Vec<u8>; 2]> {
        if present == [true, true]
            && let Some(worker) = &self.worker
        {
            worker
                .send
                .send(std::mem::take(&mut frames[1]))
                .context("Preview encoder stopped")?;
            // Reclaim the buffer even if programme encoding fails. No job
            // can carry over to the next request or recorder epoch.
            let programme = encode(&frames[0], &mut self.rgb);
            let (frame, preview) = worker.receive.recv().context("missing Preview result")?;
            frames[1] = frame;
            return Ok([programme?, preview?]);
        }
        let mut images = [vec![], vec![]];
        for (i, frame) in frames.iter().enumerate() {
            if present[i] {
                images[i] = encode(frame, &mut self.rgb)?;
            }
        }
        Ok(images)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_processing::v210::FRAME_BYTES;

    #[test]
    fn paired_worker_preserves_bus_order_and_reclaims_on_errors() -> Result<()> {
        Encoder::with_worker(|mut encoder| {
            assert!(encoder.worker.is_some());
            let mut frames = [vec![0; FRAME_BYTES], vec![255; FRAME_BYTES]];
            let [a, b] = Encoder::default().images(&mut frames, [true, true])?;
            assert_ne!(a, b);
            let pointer = frames[1].as_ptr();
            frames[0].pop();
            assert!(encoder.images(&mut frames, [true, true]).is_err());
            assert_eq!(frames[1].as_ptr(), pointer);
            frames[0].push(0);
            frames[1].pop();
            assert!(encoder.images(&mut frames, [true, true]).is_err());
            frames[1].push(255);
            frames.swap(0, 1);
            assert_eq!(
                encoder.images(&mut frames, [true, true])?,
                [b.clone(), a.clone()]
            );
            assert_eq!(encoder.images(&mut frames, [false, true])?, [vec![], a]);
            assert_eq!(encoder.images(&mut frames, [true, false])?, [b, vec![]]);
            Ok(())
        })
    }
}
