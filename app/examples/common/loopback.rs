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
    pub target_us: u64,
    pub prepare_early: bool,
    preparation: Vec<Option<(u64, u64)>>,
    staged: bool,
    pending: Vec<u8>,
    black: Vec<usize>,
    offsets: Vec<Option<u64>>,
}

// Allocate the private Flow and picture buffers before the capture
// clock is armed. No Grain is published until the first presentation.
pub(super) struct Ready {
    reader: Reader,
    writer: Writer,
    domain: tempfile::TempDir,
    flow: FlowId,
    frames: usize,
    pending: Vec<u8>,
}

impl Ready {
    pub fn new(frames: usize, prefault: bool) -> Result<Self> {
        let domain = tempfile::tempdir_in("/dev/shm")?;
        replay_app::shm::Budget::session(&File::open(domain.path())?)?.check()?;
        std::fs::write(
            domain.path().join("options.json"),
            r#"{"urn:x-mxl:option:history_duration/v1.0":80000000}"#,
        )?;
        let flow = FlowId::parse(std::fs::read_to_string("/proc/sys/kernel/random/uuid")?.trim())?;
        let mut writer = Writer::new(domain.path(), flow.text())?;
        if prefault {
            writer.prefault_fresh_history()?;
        }
        let reader = Reader::new(domain.path(), flow.text())?;
        ensure!(reader.history() == 4, "expected four-Grain history");
        Ok(Self {
            reader,
            writer,
            domain,
            flow,
            frames,
            pending: vec![0xff; FRAME_BYTES],
        })
    }

    pub fn start(self, preroll: u64, epoch: Option<u64>) -> Result<Loopback> {
        let Self {
            reader,
            writer,
            domain,
            flow,
            frames,
            pending,
        } = self;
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
        Ok(Loopback {
            reader,
            writer,
            _domain: domain,
            flow,
            first,
            start: Instant::now() + wait,
            target_us: 0,
            prepare_early: false,
            preparation: Vec::with_capacity(frames),
            staged: false,
            pending,
            black: Vec::with_capacity(frames),
            offsets: Vec::with_capacity(frames),
        })
    }
}

impl Loopback {
    pub fn stage(&mut self, i: usize, pixels: Option<&mut Vec<u8>>) -> Result<()> {
        ensure!(self.offsets.len() == i, "out-of-order private handoff");
        ensure!(!self.staged, "duplicate private handoff");
        if let Some(pixels) = pixels {
            ensure!(pixels.len() == FRAME_BYTES, "wrong programme picture size");
            std::mem::swap(&mut self.pending, pixels);
        } else {
            replay_processing::v210::black(&mut self.pending)?;
            self.black.push(i);
        }
        self.staged = true;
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
        spare: Option<&mut [u8]>,
    ) -> Result<(u64, Option<u64>)> {
        ensure!(
            spare.as_ref().is_none_or(|s| s.len() == FRAME_BYTES),
            "wrong readback spare size"
        );
        ensure!(self.offsets.len() == i, "out-of-order MXL publication");
        // Recycled and prefaulted buffers never constitute a decision.
        // An expired tick also consumes its private handoff.
        ensure!(self.staged, "missing private handoff");
        self.staged = false;
        let index = self.first + i as u64;
        // Open at most one future slot, after private handoff. Only
        // this isolated four-slot Flow allows the extra reservation.
        let prepared = if self.prepare_early {
            let start = publication_offset_us(index - 1)?;
            if start < 20_000 {
                let pending = self.writer.prepare(index, &self.pending)?;
                let finish = publication_offset_us(index - 1)?;
                ensure!(start <= finish, "TAI moved backwards during Programme copy");
                self.preparation.push(Some((start, finish)));
                Some(pending)
            } else {
                self.preparation.push(None);
                None
            }
        } else {
            None
        };
        if self.target_us != 0 {
            let remaining = Duration::from_micros(20_000 - self.target_us % 20_000);
            thread::sleep(until(index + 1 + self.target_us / 20_000)?.saturating_sub(remaining));
        }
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
        match prepared {
            Some(pending) => pending.commit()?,
            None => {
                drop(prepared);
                self.writer.publish(index, &self.pending)?;
            }
        }
        self.offsets.push(Some(publication_offset_us(index)?));
        if let Some(spare) = spare {
            ensure!(
                self.reader.try_read(index, spare)? && spare == self.pending,
                "MXL readback mismatch at {index}"
            );
        } else {
            self.reader.verify(index, &self.pending)?;
        }
        Ok((attempt, Some(publication_offset_us(index)?)))
    }

    pub fn report(&self) -> Value {
        let mut times: Vec<_> = self.offsets.iter().flatten().copied().collect();
        times.sort_unstable();
        let n = times.len();
        let late = times.iter().filter(|&&us| us >= 20_000).count();
        json!({"flow":self.flow,"first":self.first,"offset_us":self.offsets,
            "early_copy_us":self.prepare_early.then_some(&self.preparation),
            "black_staged":self.black,"read_back":n,"late":late,"skipped":self.offsets.len()-n,
            "p95_us":(n>0).then(||times[(n*95).div_ceil(100)-1]),"max_us":times.last(),
            "clean":late==0 && n==self.offsets.len() && self.black.is_empty()})
    }
}

#[test]
fn expired_early_output_consumes_handoff_without_opening_a_grain() {
    let mut output = Ready::new(1, true).unwrap().start(3, None).unwrap();
    output.first = now() - 2;
    output.prepare_early = true;
    let mut pixels = vec![7; FRAME_BYTES];
    output.stage(0, Some(&mut pixels)).unwrap();
    let (attempt, checked) = output.publish(0).unwrap();
    assert!(attempt >= 20_000 && checked.is_none());
    assert!(!output.staged);
    assert_eq!(output.preparation, [None]);
    assert_eq!(output.offsets, [None]);
    assert!(!output.reader.try_read(output.first, &mut pixels).unwrap());
}

#[test]
fn prepared_programme_buffers_cannot_be_published_without_a_handoff() {
    let prepared = Ready::new(2, true).unwrap();
    let path = prepared.domain.path().to_path_buf();
    let mut output = prepared.start(3, None).unwrap();
    assert_eq!(
        output.publish(0).unwrap_err().to_string(),
        "missing private handoff"
    );
    assert!(output.stage(0, Some(&mut Vec::new())).is_err());
    assert!(!output.staged);
    output.stage(0, None).unwrap();
    let mut pixels = vec![7; FRAME_BYTES];
    assert!(output.stage(0, Some(&mut pixels)).is_err());
    assert_eq!(pixels[0], 7);
    assert_eq!(output.black, [0]);
    assert!(output.publish(1).is_err());
    assert!(output.staged);
    drop(output);
    assert!(!path.exists());
}
