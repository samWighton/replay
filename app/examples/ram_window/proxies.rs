//! Independent proxy processing at source time. The fixture regenerates
//! the same stamped source locally, so neither lane waits for the other.
use super::{Camera, pair};
use anyhow::{Result, ensure};
use replay_mxl::{PROXY_BYTES, ProxyReader, ProxyWriter, publication_offset_us, until};
use replay_processing::v210::small_frame;
use std::{path::Path, sync::mpsc::Receiver, thread};

struct Angle {
    id: usize,
    full: Vec<u8>,
    small: Vec<u8>,
    reader: ProxyReader,
    writer: ProxyWriter,
}

impl Angle {
    fn open(domain: &Path, id: usize) -> Result<Self> {
        let pair = pair(id)?;
        let writer = ProxyWriter::new(domain, pair)?;
        Ok(Self {
            id,
            full: Camera::pattern(id),
            small: vec![0; PROXY_BYTES],
            reader: ProxyReader::new(domain, pair)?,
            writer,
        })
    }
}

pub(super) fn run(
    domain: &Path,
    first: usize,
    width: usize,
    count: usize,
    go: Receiver<u64>,
) -> Result<Vec<u64>> {
    let mut angles = (first..first + width)
        .map(|id| Angle::open(domain, id))
        .collect::<Result<Vec<_>>>()?;
    let mut got = vec![0; PROXY_BYTES];
    let mut offsets = vec![0; count];
    let base = go.recv()?;
    for (tick, finish) in offsets.iter_mut().enumerate() {
        let index = base + tick as u64;
        thread::sleep(until(index)?);
        for angle in &mut angles {
            Camera::stamp(&mut angle.full, tick, angle.id);
            small_frame(&angle.full, &mut angle.small)?;
            angle.writer.publish(index, &angle.small)?;
        }
        for angle in &mut angles {
            ensure!(
                angle.reader.try_read(index, &mut got)? && got == angle.small,
                "proxy {} mismatch at {index}",
                angle.id
            );
        }
        *finish = publication_offset_us(index)?;
    }
    Ok(offsets)
}
