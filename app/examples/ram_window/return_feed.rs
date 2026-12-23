//! Sample programme on its own clock, independently of the publisher's
//! immediate readback. Time through JPEG availability, then check pixels.
use super::super::samples::{Comparison, InsertReturns, Observation, PREVIEW_CAP};
use super::loopback::Loopback;
#[path = "return_cost.rs"]
mod return_cost;
#[path = "return_images.rs"]
mod return_images;
use super::{BYTES, CAMERAS, Camera, DELAY, Looks, Mode, ROW_BYTES};
use anyhow::{Result, ensure};
use replay_mxl::{ProxySample, Reader, publication_offset_us};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn clean(r: &Value) -> bool {
    r["clean"] == true && r.get("monitor").is_none_or(|m| m["clean"] == true)
}

pub(super) fn watch(
    output: &mut Loopback,
    monitor: Option<(Ready, &Looks)>,
    frames: usize,
    play: impl FnOnce(&mut Loopback, Option<&Monitor>) -> Result<Value>,
) -> Result<Value> {
    let Some((Ready { monitor, buffers }, looks)) = monitor else {
        return play(output, None);
    };
    let domain = output._domain.path().to_owned();
    let first = output.first;
    let flow = output.flow;
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let observer = scope
            .spawn(|| monitor.sample((&domain, flow.text()), first, frames, looks, &stop, buffers));
        let result = play(output, Some(&monitor));
        if result.is_err() {
            stop.store(true, Ordering::Relaxed);
        }
        let rows = observer
            .join()
            .map_err(|_| anyhow::anyhow!("programme monitor panicked"))?;
        let mut report = result?;
        rows?.attach(&mut report)?;
        Ok(report)
    })
}

#[cfg(feature = "bridge")]
use replay_app::proxy::encode_into;

#[cfg(not(feature = "bridge"))]
fn encode_into(_: &[u8], _: &mut Vec<u8>, _: &mut Vec<u8>) -> Result<()> {
    anyhow::bail!("programme return requires bridge")
}

// All offsets are measured from presentation, not from the observer wake.
// No picture means no JPEG or byte charge.
type Turn = (u64, u64, Option<u64>, usize);
type Replay = (u64, Vec<(u64, usize, usize)>);

pub(super) struct Evidence {
    images: Option<return_images::Images>,
    // Exact output Grains and the camera/fixture index verified on receipt.
    replay: Option<Replay>,
    costs: return_cost::Accounting,
    wait_until: u64,
    rechecks: Vec<usize>,
    misses: Vec<(usize, Option<ProxySample>)>,
    miss_costs: Vec<return_cost::Read>,
    rows: Vec<Turn>,
    black: Vec<usize>,
    phase: u64,
}

impl Evidence {
    fn new(looks: &Looks, first: u64, frames: usize, monitor: &Monitor) -> Self {
        Self {
            images: None,
            replay: looks.base.replay.map(|r| {
                (
                    first + r.presentation().start,
                    Vec::with_capacity(r.presentation().count()),
                )
            }),
            costs: return_cost::Accounting::new(frames),
            wait_until: monitor.wait_until,
            rechecks: Vec::with_capacity(frames),
            misses: Vec::with_capacity(32),
            miss_costs: Vec::with_capacity(32),
            phase: monitor.phase,
            rows: Vec::with_capacity(frames),
            black: Vec::with_capacity(frames),
        }
    }
    pub fn attach(self, output: &mut Value) -> Result<()> {
        let staged: Vec<usize> = serde_json::from_value(output["black_staged"].clone())?;
        let received = self.rows.iter().filter(|r| r.2.is_some()).count();
        let late = self
            .rows
            .iter()
            .filter(|r| r.2.is_some_and(|t| t >= 20_000))
            .count();
        for (i, row) in self.rows.iter().enumerate() {
            if row.2.is_some() {
                ensure!(
                    !output["offset_us"][i].is_null()
                        && staged.binary_search(&i).is_ok() == self.black.binary_search(&i).is_ok(),
                    "unexpected return at {i}"
                );
            }
        }
        let clean = received == self.rows.len() && late == 0;
        let slowest = self.costs.slowest(&self.rows);
        output["monitor"] = json!({"phase_us":self.phase,"turn_us":self.rows,"received":received,"late":late,"black":self.black,"clean":clean,"slowest":slowest,
            "wait_until_us":self.wait_until,"slice_rechecks":self.rechecks,"miss_checks":self.misses,
            "miss_costs":self.miss_costs,
            "replay":self.replay});
        if let Some(images) = self.images {
            output["monitor"]["images"] = images.report();
        }
        Ok(())
    }
}

pub(super) struct Ready {
    monitor: Monitor,
    buffers: Buffers,
}

struct Buffers {
    frame: Vec<u8>,
    black: Vec<u8>,
    rgb: Vec<u8>,
    jpeg: Vec<u8>,
    images: Option<return_images::Images>,
}

impl Ready {
    pub fn new(
        mode: Mode<'_>,
        timing: (u64, u64),
        frames: usize,
        replay: Option<replay_pipeline::Insert>,
    ) -> Result<Self> {
        let monitor = Monitor::new(mode, timing, frames)?;
        let mut black = vec![0; BYTES];
        replay_processing::v210::black(&mut black)?;
        let mut rgb = Vec::new();
        let mut jpeg = Vec::new();
        encode_into(&black, &mut rgb, &mut jpeg)?;
        let buffers = Buffers {
            frame: vec![0xff; BYTES],
            black,
            rgb,
            jpeg,
            images: replay.map(return_images::Images::new),
        };
        Ok(Self { monitor, buffers })
    }
}

pub(super) struct Monitor {
    wait_until: u64,
    phase: u64,
    substitutions: Vec<AtomicBool>,
    edges: Vec<Vec<[Vec<u8>; 2]>>,
}

struct Feedback<'a> {
    pair: &'a Comparison,
    ordinal: u64,
    buffer: Vec<u8>,
    timeline: std::ops::Range<u64>,
    returns: InsertReturns,
}

impl<'a> Feedback<'a> {
    fn new(looks: &'a Looks, first: u64) -> Option<Self> {
        let gate = looks.base.gate.as_ref()?;
        let timeline = looks.base.replay?.presentation();
        Some(Self {
            pair: gate.comparison.as_deref()?,
            ordinal: gate.first_change(),
            buffer: vec![0xff; PREVIEW_CAP],
            returns: InsertReturns {
                first: first + timeline.start,
                rows: Vec::with_capacity(timeline.clone().count()),
            },
            timeline,
        })
    }
    fn record(
        &mut self,
        grain: u64,
        verified: Option<(usize, usize)>,
        sample: Option<(u64, &[u8])>,
    ) {
        self.returns
            .rows
            .push((sample.map(|s| s.0), verified.map(|v| v.0)));
        let ordinal = grain - self.returns.first + self.timeline.start;
        if ordinal + 1 == self.timeline.end {
            let _ = self.pair.insert.set(InsertReturns {
                first: self.returns.first,
                rows: std::mem::take(&mut self.returns.rows),
            });
        }
        if ordinal != self.ordinal {
            return;
        }
        let mut jpeg = std::mem::take(&mut self.buffer);
        jpeg.clear();
        if let Some((_, bytes)) = sample
            && bytes.len() <= PREVIEW_CAP
        {
            jpeg.extend_from_slice(bytes);
        }
        let _ = self.pair.observed.set(Observation {
            grain,
            verified,
            finish_us: sample.map(|s| s.0),
            jpeg,
        });
    }
}

impl Monitor {
    fn observe(
        &self,
        reader: &mut Reader,
        index: u64,
        start: u64,
        frame: &mut [u8],
    ) -> Result<Option<replay_mxl::ProxyObservation>> {
        if start >= 20_000 {
            return Ok(None);
        }
        let budget = std::time::Duration::from_micros(
            self.wait_until
                .saturating_sub(publication_offset_us(index)?),
        );
        Ok(Some(reader.observe_monitor_for(index, frame, budget)?))
    }

    // A legitimate grade can itself be black. Use the handoff decision
    // to select an expectation, never to trigger or delay the sample.
    pub fn mark(&self, source: usize, black: bool) {
        self.substitutions[source].store(black, Ordering::Release);
    }
    fn sample(
        &self,
        (domain, flow): (&Path, &str),
        first: u64,
        frames: usize,
        looks: &Looks,
        stop: &AtomicBool,
        buffers: Buffers,
    ) -> Result<Evidence> {
        let mut reader = Reader::new(domain, flow)?;
        let Buffers {
            mut frame,
            black,
            mut rgb,
            mut jpeg,
            images,
        } = buffers;
        // Warm the observer thread's encoder before its first timed sample.
        encode_into(&black, &mut rgb, &mut jpeg)?;
        let mut evidence = Evidence::new(looks, first, frames, self);
        evidence.images = images;
        let mut feedback = Feedback::new(looks, first);
        for i in 0..frames {
            let index = first + i as u64;
            if stop.load(Ordering::Relaxed) {
                anyhow::bail!("programme stopped");
            }
            super::super::wake(index, self.phase)?;
            let start = publication_offset_us(index)?;
            let before = evidence.costs.sample();
            let observation = self.observe(&mut reader, index, start, &mut frame)?;
            let cost = evidence.costs.elapsed(i, before);
            let read = publication_offset_us(index)?;
            if observation.is_some_and(|o| o.rechecked_slices) {
                evidence.rechecks.push(i);
            }
            let status = observation.map(|o| o.status);
            let reply = feedback
                .as_mut()
                .filter(|f| f.timeline.contains(&(i as u64)));
            if status != Some(ProxySample::Complete) {
                if evidence.misses.len() < 32 {
                    evidence.misses.push((i, status));
                    evidence.miss_costs.push(cost);
                }
                evidence.rows.push((start, read, None, 0));
                if let Some(f) = reply {
                    f.record(index, None, None);
                }
                continue;
            }
            evidence
                .costs
                .encode(cost, || encode_into(&frame, &mut rgb, &mut jpeg))?;
            let finish = publication_offset_us(index)?;
            evidence.rows.push((start, read, Some(finish), jpeg.len()));
            let verified = if self.substitutions[i].load(Ordering::Acquire) {
                ensure!(frame == black, "wrong black return at {i}");
                evidence.black.push(i);
                None
            } else {
                let (camera, media) = self.verify(looks, i, &frame)?;
                if media != i
                    && let Some((_, rows)) = &mut evidence.replay
                {
                    rows.push((index, camera, media));
                }
                Some((camera, media))
            };
            if let Some(f) = reply {
                f.record(index, verified, Some((finish, &jpeg)));
            }
            if let Some(images) = &mut evidence.images {
                images.keep(i, &mut jpeg);
            }
        }
        Ok(evidence)
    }
    pub fn new(mode: Mode<'_>, (phase, wait_until): (u64, u64), frames: usize) -> Result<Self> {
        ensure!(cfg!(feature = "bridge"), "programme return requires bridge");
        let mut edges = Vec::with_capacity(CAMERAS);
        for id in 0..CAMERAS {
            edges.push(mode.fixture_reader(id)?.edges()?);
        }
        Ok(Self {
            phase,
            wait_until,
            edges,
            substitutions: (0..frames).map(|_| AtomicBool::new(false)).collect(),
        })
    }

    fn verify(&self, looks: &Looks, source: usize, frame: &[u8]) -> Result<(usize, usize)> {
        let (reference, _) = looks.select(source);
        let camera = reference.rotation().camera(source + DELAY);
        let media = reference
            .replay
            .and_then(|r| r.timestamp(source as u64))
            .map(usize::try_from)
            .transpose()?
            .unwrap_or(source);
        let (picture, expected) = reference.outputs.get(camera, media)?;
        ensure!(
            crate::rows::matches(frame, expected, ROW_BYTES),
            "wrong return body at {source}"
        );
        let stamp = Camera::tag(media, camera);
        let mut row = [0; ROW_BYTES];
        let mut expected = [0; ROW_BYTES];
        for (j, at) in [0, BYTES - ROW_BYTES].into_iter().enumerate() {
            row.copy_from_slice(&self.edges[camera][picture][j]);
            let start = j * (ROW_BYTES - stamp.len());
            row[start..start + stamp.len()].copy_from_slice(&stamp);
            reference.transform.row(&row, &mut expected)?;
            ensure!(
                frame[at..at + ROW_BYTES] == expected,
                "wrong return edge at {source}"
            );
        }
        Ok((camera, media))
    }
}
