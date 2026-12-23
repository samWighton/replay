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
    ) -> Result<()> {
        if us == 0 {
            return transform.frame(input, output);
        }
        anyhow::ensure!(
            input.len() == FRAME_BYTES && output.len() == FRAME_BYTES,
            "expected complete 1080p pictures"
        );
        // No catch-up sleep if an entire quiet interval has elapsed.
        // A scanline group already in progress can overlap the boundary.
        for (src, dst) in input
            .chunks(8 * ROW_BYTES)
            .zip(output.chunks_mut(8 * ROW_BYTES))
        {
            // The SDK's nearest Grain can be in the future. Take phase
            // against the known release boundary, with one TAI read.
            let phase = replay_mxl::publication_offset_us(released)? % 20_000;
            if phase < us {
                let before = Instant::now();
                thread::sleep(Duration::from_micros(us - phase));
                self.elapsed += before.elapsed();
                self.sleeps += 1;
            }
            for (a, b) in src
                .as_chunks::<ROW_BYTES>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<ROW_BYTES>().0)
            {
                transform.row(a, b)?;
            }
        }
        Ok(())
    }
}
