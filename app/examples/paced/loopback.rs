//! One temporary programme Flow. Rendered pixels cross a real MXL boundary
//! only on their presentation tick, one period after private handoff.
use super::{FRAME_BYTES, PERIOD, Pixels};
use anyhow::{Result, ensure};
use replay_mxl::{FlowId, Reader, Writer, now, publication_offset_us, until};
use serde_json::{Value, json};
use std::{fs::File, thread, time::Instant};

pub(super) struct Loopback {
    reader: Reader,
    writer: Writer,
    _domain: tempfile::TempDir,
    flow: FlowId,
    first: u64,
    pub start: Instant,
    pending: Pixels,
    received: Pixels,
    black: Vec<usize>,
    offsets: Vec<Option<u64>>,
}

impl Loopback {
    pub fn new(preroll: u64, frames: usize) -> Result<Self> {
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
            (1..=replay_mxl::MAX_CLOCK_INDEX - 4096).contains(&current),
            "invalid TAI clock"
        );
        // Leave time for the proxy lanes to load their independent inputs.
        let epoch = current + 12;
        let wait = until(epoch)?;
        ensure!(wait <= PERIOD * 13, "TAI clock moved backwards");
        Ok(Self {
            reader,
            writer,
            _domain: domain,
            flow,
            first: epoch + preroll + 1,
            start: Instant::now() + wait,
            pending: vec![0; FRAME_BYTES],
            received: vec![0; FRAME_BYTES],
            black: Vec::with_capacity(frames),
            offsets: Vec::with_capacity(frames),
        })
    }

    pub fn stage(&mut self, i: usize, pixels: Option<&[u8]>) -> Result<()> {
        ensure!(self.offsets.len() == i, "out-of-order private handoff");
        if let Some(pixels) = pixels {
            self.pending.copy_from_slice(pixels);
        } else {
            self.black.push(i);
            replay_processing::v210::black(&mut self.pending)?;
        }
        Ok(())
    }

    pub fn publish(&mut self, i: usize) -> Result<()> {
        ensure!(self.offsets.len() == i, "out-of-order MXL publication");
        let index = self.first + i as u64;
        let left = until(index)?;
        ensure!(left <= PERIOD * 2, "TAI clock moved backwards");
        if !left.is_zero() {
            thread::sleep(left);
        }
        let current = now();
        ensure!(
            (index..=replay_mxl::MAX_CLOCK_INDEX).contains(&current),
            "invalid MXL clock at output"
        );
        if current > index {
            // Never burst a backlog of expired Grains into the output.
            self.offsets.push(None);
            return Ok(());
        }
        self.writer.publish(index, &self.pending)?;
        self.offsets.push(Some(publication_offset_us(index)?));
        ensure!(
            self.reader.try_read(index, &mut self.received)? && self.received == self.pending,
            "MXL readback mismatch at {index}"
        );
        Ok(())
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
