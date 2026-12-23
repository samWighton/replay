//! Independent proxy processing at source time. The fixture either
//! regenerates the source or borrows the publisher's immutable bank.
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
    fn open(domain: &Path, id: usize, shared: bool) -> Result<Self> {
        let pair = pair(id)?;
        let writer = ProxyWriter::new(domain, pair)?;
        Ok(Self {
            id,
            full: if shared {
                Vec::new()
            } else {
                Camera::pattern(id)
            },
            small: vec![0; PROXY_BYTES],
            reader: ProxyReader::new(domain, pair)?,
            writer,
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Desk {
    pub gaps: u8,
    pub finish: u64,
    pub bytes: usize,
}

#[cfg(feature = "bridge")]
fn sample(
    domain: &Path,
    first: usize,
    width: usize,
    base: u64,
    (phase, end): (u64, u64),
    rows: &mut [Desk],
) -> Result<()> {
    let mut inputs = (first..first + width)
        .map(|id| Ok((ProxyReader::new(domain, pair(id)?)?, vec![0; PROXY_BYTES])))
        .collect::<Result<Vec<_>>>()?;
    let mut rgb = Vec::new();
    for (tick, row) in rows.iter_mut().enumerate() {
        let index = base + tick as u64;
        super::wake(index, phase)?;
        // Take every local sample before doing any JPEG work. A miss
        // must not get extra time from another camera's encoder.
        for (i, (reader, buf)) in inputs.iter_mut().enumerate() {
            let budget = if end == phase {
                0
            } else {
                end.saturating_sub(publication_offset_us(index)?)
            };
            if !reader.read_for(index, buf, std::time::Duration::from_micros(budget))? {
                row.gaps |= 1 << (first + i);
            }
        }
        for (i, (_, buf)) in inputs.iter().enumerate() {
            if row.gaps & (1 << (first + i)) == 0 {
                row.bytes += replay_app::proxy::encode(buf, &mut rgb)?.len();
            }
        }
        row.finish = publication_offset_us(index)?;
    }
    Ok(())
}

pub(super) fn run(
    domain: &Path,
    first: usize,
    width: usize,
    count: usize,
    go: Receiver<u64>,
    desk: Option<(u64, u64)>,
    source: Option<Receiver<(u64, super::Source)>>,
) -> Result<(Vec<u64>, Vec<Desk>)> {
    let mut angles = (first..first + width)
        .map(|id| Angle::open(domain, id, source.is_some()))
        .collect::<Result<Vec<_>>>()?;
    let mut got = vec![0; PROXY_BYTES];
    let mut offsets = vec![0; count];
    let base = go.recv()?;
    let mut rows = vec![Desk::default(); if desk.is_some() { count } else { 0 }];
    thread::scope(|scope| -> Result<()> {
        #[cfg(feature = "bridge")]
        let consumer = desk.map(|phase| {
            let output = &mut rows;
            scope.spawn(move || sample(domain, first, width, base, phase, output))
        });
        #[cfg(not(feature = "bridge"))]
        let _ = (scope, &mut rows);
        for (tick, finish) in offsets.iter_mut().enumerate() {
            let index = base + tick as u64;
            let frames = if let Some(rx) = &source {
                let (grain, frames) = rx.recv()?;
                ensure!(
                    grain == index && frames.len() == width,
                    "wrong shared source at {index}"
                );
                Some(frames)
            } else {
                thread::sleep(until(index)?);
                None
            };
            for (i, angle) in angles.iter_mut().enumerate() {
                let frame = if let Some(bank) = &frames {
                    let stamp = Camera::tag(tick, angle.id);
                    ensure!(
                        bank[i].starts_with(&stamp) && bank[i].ends_with(&stamp),
                        "wrong proxy source at {index}"
                    );
                    &bank[i]
                } else {
                    Camera::stamp(&mut angle.full, tick, angle.id);
                    &angle.full
                };
                small_frame(frame, &mut angle.small)?;
                angle.writer.publish(index, &angle.small)?;
            }
            drop(frames);
            for angle in &mut angles {
                ensure!(
                    angle.reader.try_read(index, &mut got)? && got == angle.small,
                    "proxy {} mismatch at {index}",
                    angle.id
                );
            }
            *finish = publication_offset_us(index)?;
        }
        #[cfg(feature = "bridge")]
        if let Some(worker) = consumer {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("desk worker panicked"))??;
        }
        Ok(())
    })?;
    Ok((offsets, rows))
}
