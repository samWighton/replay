//! Cooperative experiment: yield the beginning of each TAI period to
//! source-time work, without changing source or presentation timestamps.
use anyhow::Result;
use replay_processing::{
    clf::Transform,
    v210::{FRAME_BYTES, ROW_BYTES},
};
use std::{
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Quiet {
    pub sleeps: u64,
    pub elapsed: Duration,
}

impl Quiet {
    pub fn render(
        &mut self,
        transform: &Transform,
        input: &[u8],
        output: &mut [u8],
        us: u64,
        released: u64,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<usize> {
        if us == 0 && cancel.is_none() {
            transform.frame(input, output)?;
            return Ok(FRAME_BYTES / ROW_BYTES);
        }
        anyhow::ensure!(
            input.len() == FRAME_BYTES && output.len() == FRAME_BYTES,
            "expected complete 1080p pictures"
        );
        // No catch-up sleep if an entire quiet interval has elapsed.
        // A scanline group already in progress can overlap the boundary.
        let mut rows = 0;
        for (src, dst) in input
            .chunks(8 * ROW_BYTES)
            .zip(output.chunks_mut(8 * ROW_BYTES))
        {
            // The SDK's nearest Grain can be in the future. Take phase
            // against the known release boundary, with one TAI read.
            let phase = if us == 0 {
                0
            } else {
                replay_mxl::publication_offset_us(released)? % 20_000
            };
            if phase < us {
                let before = Instant::now();
                thread::sleep(Duration::from_micros(us - phase));
                self.elapsed += before.elapsed();
                self.sleeps += 1;
            }
            // Check after sleeping, before touching another group. Only
            // discarded private drafts ever supply a cancellation flag.
            if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
                break;
            }
            for (a, b) in src
                .as_chunks::<ROW_BYTES>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<ROW_BYTES>().0)
            {
                transform.row(a, b)?;
            }
            rows += src.len() / ROW_BYTES;
        }
        Ok(rows)
    }
}
