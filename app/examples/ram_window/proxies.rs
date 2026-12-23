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
    fn produce(
        &mut self,
        index: u64,
        tick: usize,
        shared: Option<&[u8]>,
        observation: Option<&mut Production>,
    ) -> Result<()> {
        let frame = if let Some(frame) = shared {
            let stamp = Camera::tag(tick, self.id);
            ensure!(
                frame.starts_with(&stamp) && frame.ends_with(&stamp),
                "wrong proxy source at {index}"
            );
            frame
        } else {
            Camera::stamp(&mut self.full, tick, self.id);
            &self.full
        };
        publish(index, frame, &mut self.small, &mut self.writer, observation)
    }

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
    pub slice_rechecks: u8,
    pub finish: u64,
    pub bytes: usize,
}

pub(super) const KEEP: usize = 32;
#[derive(Default, Clone, Copy, serde::Serialize)]
struct Production {
    render_start_us: u64,
    render_cpu_us: u64,
    publish_start_us: u64,
    published_us: u64,
}

#[derive(serde::Serialize)]
pub(super) struct Miss {
    pub source: usize,
    pub camera: usize,
    check_us: u64,
    miss_us: u64,
    status: replay_mxl::ProxySample,
    #[serde(flatten)]
    production: Production,
}

pub(super) struct Evidence {
    pub offsets: Vec<u64>,
    pub rows: Vec<Desk>,
    pub misses: Vec<Miss>,
}

fn publish(
    index: u64,
    frame: &[u8],
    small: &mut [u8],
    writer: &mut ProxyWriter,
    mut observation: Option<&mut Production>,
) -> Result<()> {
    let cpu_start = if let Some(t) = observation.as_deref_mut() {
        t.render_start_us = publication_offset_us(index)?;
        super::thread_us()
    } else {
        0
    };
    small_frame(frame, small)?;
    if let Some(t) = observation.as_deref_mut() {
        t.render_cpu_us = super::thread_us().saturating_sub(cpu_start);
        t.publish_start_us = publication_offset_us(index)?;
    }
    writer.publish(index, small)?;
    if let Some(t) = observation {
        t.published_us = publication_offset_us(index)?;
    }
    Ok(())
}

#[cfg(feature = "bridge")]
fn sample(
    domain: &Path,
    first: usize,
    width: usize,
    base: u64,
    (phase, end): (u64, u64),
    rows: &mut [Desk],
    misses: &mut Vec<Miss>,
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
            let check_us = publication_offset_us(index)?;
            let budget = if end == phase {
                0
            } else {
                end.saturating_sub(check_us)
            };
            let observed =
                reader.observe_for(index, buf, std::time::Duration::from_micros(budget))?;
            if observed.rechecked_slices {
                row.slice_rechecks |= 1 << (first + i);
            }
            let status = observed.status;
            if status != replay_mxl::ProxySample::Complete {
                row.gaps |= 1 << (first + i);
                if misses.len() < KEEP {
                    misses.push(Miss {
                        source: tick,
                        camera: first + i,
                        status,
                        check_us,
                        miss_us: publication_offset_us(index)?,
                        production: Production::default(),
                    });
                }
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

pub(super) enum Feed {
    Shared(Receiver<(u64, super::Source)>),
    Clips(Vec<super::Source>),
    Bars,
}

impl Feed {
    fn receive(
        &mut self,
        first: usize,
        width: usize,
        tick: usize,
        index: u64,
    ) -> Result<Option<super::Source>> {
        if let Self::Shared(rx) = self {
            let (grain, frames) = rx.recv()?;
            ensure!(
                grain == index && frames.len() == width,
                "wrong shared source at {index}"
            );
            return Ok(Some(frames));
        }
        thread::sleep(until(index)?);
        let Self::Clips(banks) = self else {
            return Ok(None);
        };
        let n = banks.len();
        let bank = &mut banks[tick % n];
        let frames = std::sync::Arc::get_mut(bank)
            .ok_or_else(|| anyhow::anyhow!("proxy fixture still borrowed"))?;
        for (i, frame) in frames.iter_mut().enumerate() {
            Camera::stamp(frame, tick, first + i);
        }
        Ok(Some(bank.clone()))
    }
}

pub(super) fn run(
    domain: &Path,
    first: usize,
    width: usize,
    count: usize,
    go: Receiver<u64>,
    desk: Option<(u64, u64)>,
    mut source: Feed,
) -> Result<Evidence> {
    let mut angles = (first..first + width)
        .map(|id| Angle::open(domain, id, !matches!(source, Feed::Bars)))
        .collect::<Result<Vec<_>>>()?;
    let mut got = vec![0; PROXY_BYTES];
    let mut offsets = vec![0; count];
    let mut production =
        vec![Production::default(); if desk.is_some() { count * width } else { 0 }];
    let mut misses = Vec::<Miss>::with_capacity(KEEP);
    let base = go.recv()?;
    let mut rows = vec![Desk::default(); if desk.is_some() { count } else { 0 }];
    thread::scope(|scope| -> Result<()> {
        #[cfg(feature = "bridge")]
        let consumer = desk.map(|phase| {
            let output = &mut rows;
            let evidence = &mut misses;
            scope.spawn(move || sample(domain, first, width, base, phase, output, evidence))
        });
        #[cfg(not(feature = "bridge"))]
        let _ = (scope, &mut rows);
        for (tick, finish) in offsets.iter_mut().enumerate() {
            let index = base + tick as u64;
            let frames = source.receive(first, width, tick, index)?;
            for (i, angle) in angles.iter_mut().enumerate() {
                let observation = production.get_mut(tick * width + i);
                angle.produce(
                    index,
                    tick,
                    frames.as_ref().map(|bank| bank[i].as_slice()),
                    observation,
                )?;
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
    for miss in &mut misses {
        miss.production = production[miss.source * width + (miss.camera - first)];
    }
    Ok(Evidence {
        offsets,
        rows,
        misses,
    })
}
