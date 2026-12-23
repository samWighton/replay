//! One temporary programme Flow. Rendered pixels cross a real MXL boundary
//! only on their presentation tick, one period after private handoff.
use anyhow::{Result, ensure};
use replay_mxl::BYTES as FRAME_BYTES;
use replay_mxl::{FlowId, Reader, Writer, now, publication_offset_us, until};
use serde_json::{Value, json};
use std::{
    fs::File,
    thread,
    time::{Duration, Instant},
};

const PERIOD: Duration = Duration::from_millis(20);

pub(super) struct Loopback {
    reader: Reader,
    writer: Writer,
    pub(super) _domain: tempfile::TempDir,
    pub(super) flow: FlowId,
    pub(super) first: u64,
    pub start: Instant,
    pending: Vec<u8>,
    received: Vec<u8>,
    black: Vec<usize>,
    offsets: Vec<Option<u64>>,
}

impl Loopback {
    pub fn new(preroll: u64, frames: usize, epoch: Option<u64>) -> Result<Self> {
        let domain = tempfile::tempdir_in("/dev/shm")?;
        replay_app::shm::Budget::session(&File::open(domain.path())?)?.check()?;
        std::fs::write(
            domain.path().join("options.json"),
            r#"{"urn:x-mxl:option:history_duration/v1.0":80000000}"#,
        )?;
        let flow = FlowId::parse(std::fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim())?;
        let writer = Writer::new(domain.path(), flow.text())?;
        let reader = Reader::new(domain.path(), flow.text())?;
        ensure!(reader.history() == 4, "expected four-Grain history");
        let current = now();
        ensure!(
            (1..=replay_mxl::MAX_CLOCK_INDEX - 100).contains(&current),
            "invalid TAI clock"
        );
        // Leave time for the proxy lanes to load their independent inputs.
        let external = epoch.is_some();
        let epoch = epoch.unwrap_or(current + 12);
        ensure!(
            (current..=current + 100).contains(&epoch),
            "invalid loopback epoch"
        );
        let first = epoch
            .checked_add(preroll)
            .and_then(|v| v.checked_add(1))
            .ok_or_else(|| anyhow::anyhow!("invalid programme preroll"))?;
        ensure!(
            first
                .checked_add(frames as u64)
                .is_some_and(|end| end <= replay_mxl::MAX_CLOCK_INDEX),
            "programme extends beyond TAI clock"
        );
        let wait = until(epoch)?;
        ensure!(
            wait <= PERIOD * if external { 101 } else { 13 },
            "TAI clock moved backwards"
        );
        Ok(Self {
            reader,
            writer,
            _domain: domain,
            flow,
            first,
            start: Instant::now() + wait,
            pending: vec![0; FRAME_BYTES],
            received: vec![0; FRAME_BYTES],
            black: Vec::with_capacity(frames),
            offsets: Vec::with_capacity(frames),
        })
    }

    pub fn stage(&mut self, i: usize, pixels: Option<&mut Vec<u8>>) -> Result<()> {
        ensure!(self.offsets.len() == i, "out-of-order private handoff");
        if let Some(pixels) = pixels {
            ensure!(pixels.len() == FRAME_BYTES, "wrong programme picture size");
            std::mem::swap(&mut self.pending, pixels);
        } else {
            self.black.push(i);
            replay_processing::v210::black(&mut self.pending)?;
        }
        Ok(())
    }

    // Return the publication decision and end of byte verification,
    // both relative to presentation. The publication deadline is still
    // tested immediately after the writer returns, before readback.
    pub fn publish(&mut self, i: usize) -> Result<(u64, Option<u64>)> {
        self.publish_retaining(i, None)
    }

    /// An optional preallocated spare takes ownership of the verified
    /// receiver bytes. Never expose staging memory or an earlier read.
    pub fn publish_retaining(
        &mut self,
        i: usize,
        spare: Option<&mut Vec<u8>>,
    ) -> Result<(u64, Option<u64>)> {
        ensure!(
            spare.as_ref().is_none_or(|s| s.len() == FRAME_BYTES),
            "wrong readback spare size"
        );
        ensure!(self.offsets.len() == i, "out-of-order MXL publication");
        let index = self.first + i as u64;
        let left = until(index)?;
        ensure!(left <= PERIOD * 2, "TAI clock moved backwards");
        if !left.is_zero() {
            thread::sleep(left);
        }
        let attempt = publication_offset_us(index)?;
        ensure!(
            attempt / 20_000 <= replay_mxl::MAX_CLOCK_INDEX - index,
            "invalid MXL clock at output"
        );
        if attempt >= 20_000 {
            // Never burst a backlog of expired Grains into the output.
            self.offsets.push(None);
            return Ok((attempt, None));
        }
        self.writer.publish(index, &self.pending)?;
        self.offsets.push(Some(publication_offset_us(index)?));
        ensure!(
            self.reader.try_read(index, &mut self.received)? && self.received == self.pending,
            "MXL readback mismatch at {index}"
        );
        if let Some(spare) = spare {
            std::mem::swap(spare, &mut self.received);
        }
        Ok((attempt, Some(publication_offset_us(index)?)))
    }

    pub fn report(&self) -> Value {
        let mut times: Vec<_> = self.offsets.iter().flatten().copied().collect();
        times.sort_unstable();
        let n = times.len();
        let late = times.iter().filter(|&&us| us >= 20_000).count();
        json!({"flow":self.flow,"first":self.first,"offset_us":self.offsets,
            "black_staged":self.black,"read_back":n,"late":late,"skipped":self.offsets.len()-n,
            "p95_us":(n>0).then(||times[(n*95).div_ceil(100)-1]),"max_us":times.last(),
            "clean":late==0 && n==self.offsets.len() && self.black.is_empty()})
    }
}
