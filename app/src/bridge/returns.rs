//! One pair at a time. The helper owns only the copied Preview frame;
//! control, MXL readers and publication sampling remain on the caller.
use anyhow::{Context, Result};
use replay_app::proxy::encode_into;
use std::{
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
};

struct Worker {
    send: SyncSender<(Vec<u8>, Vec<u8>)>,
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
            let (send, jobs) = sync_channel::<(Vec<u8>, Vec<u8>)>(0);
            let (done, receive) = sync_channel(0);
            let helper = thread::Builder::new()
                .name("preview-jpeg".into())
                .spawn_scoped(scope, move || {
                    let mut rgb = Vec::new();
                    while let Ok((frame, mut jpeg)) = jobs.recv() {
                        let result = encode_into(&frame, &mut rgb, &mut jpeg).map(|()| jpeg);
                        if done.send((frame, result)).is_err() {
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
        mut images: [Vec<u8>; 2],
    ) -> Result<[Vec<u8>; 2]> {
        // Clear both slots even for a single-camera epoch or missing Grain.
        for image in &mut images {
            image.clear();
        }
        if present == [true, true]
            && let Some(worker) = &self.worker
        {
            worker
                .send
                .send((
                    std::mem::take(&mut frames[1]),
                    std::mem::take(&mut images[1]),
                ))
                .context("Preview encoder stopped")?;
            // Reclaim the buffer even if programme encoding fails. No job
            // can carry over to the next request or recorder epoch.
            let programme = encode_into(&frames[0], &mut self.rgb, &mut images[0]);
            let (frame, preview) = worker.receive.recv().context("missing Preview result")?;
            frames[1] = frame;
            programme?;
            images[1] = preview?;
            return Ok(images);
        }
        for (i, frame) in frames.iter().enumerate() {
            if present[i] {
                encode_into(frame, &mut self.rgb, &mut images[i])?;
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
            let [a, b] =
                Encoder::default().images(&mut frames, [true, true], Default::default())?;
            assert_ne!(a, b);
            let pointer = frames[1].as_ptr();
            frames[0].pop();
            assert!(
                encoder
                    .images(&mut frames, [true, true], Default::default())
                    .is_err()
            );
            assert_eq!(frames[1].as_ptr(), pointer);
            frames[0].push(0);
            frames[1].pop();
            assert!(
                encoder
                    .images(&mut frames, [true, true], Default::default())
                    .is_err()
            );
            frames[1].push(255);
            frames.swap(0, 1);
            let pair = encoder.images(&mut frames, [true, true], Default::default())?;
            assert_eq!(pair, [b.clone(), a.clone()]);
            let buffers = pair.each_ref().map(Vec::as_ptr);
            let pair = encoder.images(&mut frames, [false, true], pair)?;
            assert_eq!(pair, [vec![], a.clone()]);
            let pair = encoder.images(&mut frames, [true, true], pair)?;
            assert_eq!(pair, [b.clone(), a]);
            assert_eq!(buffers, pair.each_ref().map(Vec::as_ptr));
            let single = encoder.images(&mut frames[..1], [true, false], pair)?;
            assert_eq!(single, [b, vec![]]);
            Ok(())
        })
    }
}
