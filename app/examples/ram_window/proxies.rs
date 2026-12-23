//! Independent proxy processing at source time. The fixture either
//! regenerates the source or borrows the publisher's immutable bank.
use super::handoff::{self, Inbox, Offer};
use super::{Camera, RunQueue, pair};
use anyhow::{Result, ensure};
use replay_mxl::{PROXY_BYTES, ProxyReader, ProxyWriter, publication_offset_us, until};
use replay_processing::v210::small_frame;
use std::{path::Path, thread};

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
        queue: &RunQueue,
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
        publish(
            index,
            frame,
            &mut self.small,
            &mut self.writer,
            observation,
            queue,
        )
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
    pub last: Batch,
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(super) struct Batch {
    first: usize,
    check_us: u64,
    encode_us: u64,
    encode_cpu_us: u64,
    sample_runqueue_us: Option<u32>,
    encode_runqueue_us: Option<u32>,
}

impl Desk {
    // Combine in camera order. On a tie retain the first complete
    // timing observation, never maxima from different shards.
    pub fn merge(&mut self, row: Self) {
        if row.finish > self.finish
            || (row.finish == self.finish && row.last.first < self.last.first)
        {
            self.finish = row.finish;
            self.last = row.last;
        }
        self.gaps |= row.gaps;
        self.slice_rechecks |= row.slice_rechecks;
        self.bytes += row.bytes;
    }
}

pub(super) fn slowest(rows: &[Desk]) -> serde_json::Value {
    let mut order: Vec<_> = (0..rows.len()).collect();
    order.sort_unstable_by_key(|&i| (std::cmp::Reverse(rows[i].finish), i));
    order.truncate(KEEP);
    serde_json::json!(
        order
            .into_iter()
            .map(|i| (i, rows[i].last))
            .collect::<Vec<_>>()
    )
}

pub(super) const KEEP: usize = 32;

#[test]
fn last_group_keeps_its_own_start_and_cpu_while_all_payloads_count() {
    let mut row = Desk::default();
    for (first, check_us, finish, cpu) in [
        (0, 3100, 4000, 800),
        (2, 2400, 6000, 200),
        (4, 3500, 6000, 1400),
    ] {
        row.merge(Desk {
            finish,
            bytes: 500,
            gaps: 1 << first,
            slice_rechecks: 2 << first,
            last: Batch {
                first,
                check_us,
                encode_us: finish - cpu,
                encode_cpu_us: cpu,
                ..Batch::default()
            },
        });
    }
    assert_eq!((row.bytes, row.gaps, row.slice_rechecks), (1500, 21, 42));
    assert_eq!(
        (row.last.first, row.last.check_us, row.last.encode_cpu_us),
        (2, 2400, 200)
    );
    let mut rows = [row; 40];
    rows[39].finish += 1;
    let evidence = slowest(&rows);
    assert_eq!(evidence.as_array().unwrap().len(), KEEP);
    assert_eq!(evidence[0][0], 39);
    assert_eq!(evidence[31][0], 30);
}

#[derive(Default, Clone, Copy, serde::Serialize)]
struct Production {
    render_start_us: u64,
    render_cpu_us: u64,
    render_wait_us: Option<u32>,
    publish_start_us: u64,
    published_us: u64,
}

#[derive(serde::Serialize)]
pub(super) struct Miss {
    pub source: usize,
    pub camera: usize,
    check_us: u64,
    miss_us: u64,
    sampler: SamplerTiming,
    status: replay_mxl::ProxySample,
    #[serde(flatten)]
    production: Option<Production>,
}

// Only the same sampling thread can carry JPEG work into this check.
// The slowest group reported for the previous turn may be unrelated.
#[derive(Clone, Copy, Default, serde::Serialize)]
struct SamplerTiming {
    previous_finish_us: Option<u64>,
    first_check_us: u64,
    between_runqueue_us: Option<u32>,
}

pub(super) struct Evidence {
    pub delayed: Option<Delayed>,
    pub samples: super::samples::Samples,
    pub expired: Vec<u8>,
    pub offsets: Vec<u64>,
    pub rows: Vec<Desk>,
    pub misses: Vec<Miss>,
}

// Preserve the selected worker even when another camera finishes last.
#[derive(serde::Serialize)]
pub(super) struct Delayed {
    camera: usize,
    source: usize,
    production: Option<Production>,
    check_us: u64,
    finish_us: u64,
}

impl Feed {
    fn delayed(
        &self,
        first: usize,
        production: &[Production],
        rows: &[Desk],
        offsets: &[u64],
    ) -> Option<Delayed> {
        let Self::Shared(inbox) = self else {
            return None;
        };
        let slip = inbox
            .slip
            .filter(|s| s.camera == first && s.start_us.is_some())?;
        // This experiment requires eight independent workers and sampling.
        let i = slip.source;
        Some(Delayed {
            camera: first,
            source: i,
            production: (offsets[i] != 0).then_some(production[i]),
            check_us: rows[i].last.check_us,
            finish_us: rows[i].finish,
        })
    }
}

fn publish(
    index: u64,
    frame: &[u8],
    small: &mut [u8],
    writer: &mut ProxyWriter,
    mut observation: Option<&mut Production>,
    queue: &RunQueue,
) -> Result<()> {
    let (cpu_start, wait) = if let Some(t) = observation.as_deref_mut() {
        t.render_start_us = publication_offset_us(index)?;
        (super::thread_us(), queue.sample())
    } else {
        (0, None)
    };
    small_frame(frame, small)?;
    if let Some(t) = observation.as_deref_mut() {
        t.render_wait_us = queue.elapsed_us(wait);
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
fn encode_batch(
    inputs: &[(ProxyReader, Vec<u8>)],
    row: &mut Desk,
    samples: &mut super::samples::Samples,
    tick: usize,
    rgb: &mut Vec<u8>,
    jpeg: &mut Vec<u8>,
) -> Result<()> {
    for (i, (_, buf)) in inputs.iter().enumerate() {
        let camera = row.last.first + i;
        if row.gaps & (1 << camera) == 0 {
            replay_app::proxy::encode_into(buf, rgb, jpeg)?;
            row.bytes += jpeg.len();
            samples.retain(tick, camera, jpeg);
        }
    }
    Ok(())
}

#[cfg(feature = "bridge")]
fn sample(
    domain: &Path,
    first: usize,
    width: usize,
    go: super::Start,
    (phase, end): (u64, u64),
    (rows, misses, samples): (&mut [Desk], &mut Vec<Miss>, &mut super::samples::Samples),
) -> Result<()> {
    let mut inputs = (first..first + width)
        .map(|id| Ok((ProxyReader::new(domain, pair(id)?)?, vec![0; PROXY_BYTES])))
        .collect::<Result<Vec<_>>>()?;
    let mut rgb = Vec::new();
    let mut jpeg = Vec::new();
    let queue = super::RunQueue::open();
    // Put reader setup and the first destination allocation inside setup_us.
    // The warm-up JPEG is never counted as a delivery.
    replay_app::proxy::encode_into(&inputs[0].1, &mut rgb, &mut jpeg)?;
    let base = go.ready()?;
    let mut previous_finish_us = None;
    let mut previous_queue = None;
    for (tick, row) in rows.iter_mut().enumerate() {
        let index = base + tick as u64;
        super::wake(index, phase)?;
        let between_runqueue_us = queue.elapsed_us(previous_queue);
        let mut start = None;
        // Take every local sample before doing any JPEG work. A miss
        // must not get extra time from another camera's encoder.
        for (i, (reader, buf)) in inputs.iter_mut().enumerate() {
            let check_us = publication_offset_us(index)?;
            if i == 0 {
                row.last.first = first;
                row.last.check_us = check_us;
                start = queue.sample();
            }
            let budget = if end == phase {
                0
            } else {
                // Scheduler observation consumes the same sampling budget,
                // even when the diagnostic read fails.
                end.saturating_sub(publication_offset_us(index)?)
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
                        sampler: SamplerTiming {
                            previous_finish_us,
                            first_check_us: row.last.check_us,
                            between_runqueue_us,
                        },
                        production: None,
                    });
                }
            }
        }
        row.last.sample_runqueue_us = queue.elapsed_us(start);
        row.last.encode_us = publication_offset_us(index)?;
        let start = queue.sample();
        let cpu = super::thread_us();
        encode_batch(&inputs, row, samples, tick, &mut rgb, &mut jpeg)?;
        samples.finish_tick(tick);
        row.last.encode_cpu_us = super::thread_us().saturating_sub(cpu);
        row.last.encode_runqueue_us = queue.elapsed_us(start);
        row.finish = publication_offset_us(index)?;
        previous_finish_us = Some(row.finish);
        previous_queue = queue.sample();
    }
    samples.verify_snapshot()?;
    Ok(())
}

pub(super) enum Feed {
    Shared(Inbox),
    Clips(Vec<super::Source>),
    Bars,
}

impl Feed {
    fn skip(
        &self,
        offer: Option<&Offer>,
        index: u64,
        first: usize,
        width: usize,
        expired: &mut u8,
    ) -> Result<bool> {
        if !matches!(self, Self::Shared(_)) {
            return Ok(false);
        }
        if offer.is_none() {
            return Ok(true);
        }
        if publication_offset_us(index)? >= 20_000 {
            *expired = handoff::mask(first, width);
            return Ok(true);
        }
        Ok(false)
    }
    pub fn inject(&mut self, slip: Option<handoff::Slip>) {
        if let Self::Shared(inbox) = self {
            inbox.slip = slip;
        }
    }
    fn receive(
        &mut self,
        first: usize,
        width: usize,
        tick: usize,
        index: u64,
    ) -> Result<Option<Offer>> {
        if let Self::Shared(inbox) = self {
            let frames = inbox.receive(index, first, width)?;
            if frames.is_some()
                && let Some(slip) = inbox.slip
                && (first, tick) == (slip.camera, slip.source)
            {
                if let Some(start) = slip.start_us {
                    super::wake(index, start)?;
                } else {
                    thread::sleep(until(index + slip.ticks)?);
                }
            }
            return Ok(frames);
        }
        thread::sleep(until(index)?);
        let Self::Clips(banks) = self else {
            return Ok(None);
        };
        let n = banks.len();
        let bank = &mut banks[tick % n];
        for (i, frame) in bank.iter_mut().enumerate() {
            let frame = std::sync::Arc::get_mut(frame)
                .ok_or_else(|| anyhow::anyhow!("proxy fixture still borrowed"))?;
            Camera::stamp(frame, tick, first + i);
        }
        Ok(Some(Offer::new(index, first, bank)))
    }
}

pub(super) type Sampler = ((u64, u64), super::Start, super::samples::Samples);

pub(super) fn run(
    domain: &Path,
    first: usize,
    width: usize,
    count: usize,
    go: super::Start,
    desk: Option<Sampler>,
    mut source: Feed,
) -> Result<Evidence> {
    let mut angles = (first..first + width)
        .map(|id| Angle::open(domain, id, !matches!(source, Feed::Bars)))
        .collect::<Result<Vec<_>>>()?;
    let mut got = vec![0; PROXY_BYTES];
    let mut offsets = vec![0; count];
    let mut expired = vec![0; count];
    let mut production =
        vec![Production::default(); if desk.is_some() { count * width } else { 0 }];
    let mut misses = Vec::<Miss>::with_capacity(KEEP);
    let queue = RunQueue::open();
    let mut rows = vec![Desk::default(); if desk.is_some() { count } else { 0 }];
    let mut samples = super::samples::Samples::default();
    thread::scope(|scope| -> Result<()> {
        #[cfg(feature = "bridge")]
        let consumer = desk.map(|(phase, start, targets)| {
            samples = targets;
            let output = (rows.as_mut_slice(), &mut misses, &mut samples);
            scope.spawn(move || sample(domain, first, width, start, phase, output))
        });
        #[cfg(not(feature = "bridge"))]
        let _ = (scope, &mut rows, &mut samples, desk);
        let base = go.ready()?;
        for (tick, finish) in offsets.iter_mut().enumerate() {
            let index = base + tick as u64;
            let frames = source.receive(first, width, tick, index)?;
            if source.skip(frames.as_ref(), index, first, width, &mut expired[tick])? {
                continue;
            }
            for (i, angle) in angles.iter_mut().enumerate() {
                let observation = production.get_mut(tick * width + i);
                angle.produce(
                    index,
                    tick,
                    frames.as_ref().map(|bank| bank.frame(i)),
                    observation,
                    &queue,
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
        if offsets[miss.source] != 0 {
            miss.production = Some(production[miss.source * width + (miss.camera - first)]);
        }
    }
    Ok(Evidence {
        delayed: source.delayed(first, &production, &rows, &offsets),
        samples,
        expired,
        offsets,
        rows,
        misses,
    })
}
