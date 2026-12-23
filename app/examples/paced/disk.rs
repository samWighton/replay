//! Pre-record both angles into an anonymous direct-I/O ring. Only the
//! selected production Grain crosses into worker-owned memory at dispatch.
use super::{A, B, Clip, FRAME_BYTES, Plan};
use anyhow::{Context, Result, ensure};
use replay_engine::{
    residency::{READS, Requirement, Residency, WRITES},
    ring::Ring,
    store::Store,
};
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, Instant},
};

const SLOTS: usize = WRITES + READS;
const RESERVE: u64 = 20_000_000_000;
// Synthetic inbound delay: selected HQ arrives one second before air.
const ARRIVAL: u64 = 450;
const HISTORY: usize = 64;

pub struct Source<'a> {
    pub depth: usize,
    pub root: &'a Path,
    pub rolling: bool,
}

struct Ingest {
    first: u64,
    masks: Vec<u8>,
    submit_us: Vec<u64>,
    evictions: [usize; 2],
}

pub struct Disk {
    ring: Ring,
    store: Store,
    cameras: [Residency; 2],
    demands: [Vec<Requirement>; 2],
    pending: usize,
    reads: [usize; 2],
    pressure: usize,
    not_ready: Vec<usize>,
    copied: usize,
    peak_copy_us: u128,
    ingest: Option<Ingest>,
}

fn angle(p: Plan) -> usize {
    assert!(p.production.flow == A.production || p.production.flow == B.production);
    usize::from(p.production.flow == B.production)
}

fn offset(camera: usize, disk: usize) -> u64 {
    ((2 * disk + camera) * FRAME_BYTES) as u64
}

impl Disk {
    pub fn record(source: Source<'_>, inputs: &[Clip; 2], plans: &[Plan]) -> Result<Self> {
        let Source { root, rolling, .. } = source;
        let frames = plans.len();
        ensure!(
            frames <= 200 && root.is_dir(),
            "use an existing recording directory and at most 200 handoffs"
        );
        // Preserve the same write reserve as a running recorder.
        let first = plans[0]
            .earliest
            .checked_sub(ARRIVAL)
            .context("insufficient HQ preroll")?;
        let prefill = if rolling {
            usize::try_from(first)?
        } else {
            frames
        };
        let capacity = if rolling { HISTORY } else { frames + WRITES };
        let store = Store::open(root, 2 * capacity, FRAME_BYTES, 2_300_000_000, RESERVE)?;
        let mut disk = Self {
            ring: Ring::new(store.file()?, 2 * SLOTS, FRAME_BYTES)?,
            store,
            cameras: std::array::from_fn(|_| Residency::new(capacity)),
            demands: std::array::from_fn(|_| Vec::with_capacity(frames)),
            pending: 0,
            reads: [0; 2],
            pressure: 0,
            not_ready: Vec::with_capacity(frames),
            copied: 0,
            peak_copy_us: 0,
            ingest: rolling.then(|| Ingest {
                first,
                masks: Vec::with_capacity(frames + 50),
                submit_us: Vec::with_capacity(frames + 50),
                evictions: [0; 2],
            }),
        };
        for i in 0..prefill {
            ensure!(disk.capture(i, inputs)? == 0, "prefill refused");
            if (i + 1) % WRITES == 0 || i + 1 == prefill {
                disk.drain()?;
                disk.store.check_reserve()?;
            }
        }
        Ok(disk)
    }

    fn capture(&mut self, i: usize, inputs: &[Clip; 2]) -> Result<u8> {
        let mut gaps = 0;
        for (camera, clip) in inputs.iter().enumerate() {
            let Some((req, evicted)) = self.cameras[camera].capture_with_eviction(i as u64) else {
                gaps |= 1 << camera;
                continue;
            };
            if let Some(ingest) = &mut self.ingest {
                ingest.evictions[camera] += usize::from(evicted.is_some());
            }
            let slot = camera * SLOTS + req.buffer;
            self.ring
                .buffer_mut(slot)
                .copy_from_slice(&clip[i % clip.len()]);
            self.ring.start(slot, offset(camera, req.disk), true)?;
            self.pending += 1;
        }
        Ok(gaps)
    }

    fn poll(&mut self) -> Result<()> {
        let mut error = None;
        self.ring.poll(&mut |slot, result| {
            self.pending -= 1;
            self.cameras[slot / SLOTS].complete(slot % SLOTS, result.is_ok());
            if let Err(e) = result {
                error = Some(e);
            }
        })?;
        if let Some(e) = error {
            return Err(e.into());
        }
        Ok(())
    }

    fn drain(&mut self) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(2);
        self.poll()?;
        while self.pending > 0 {
            let left = end
                .checked_duration_since(Instant::now())
                .context("disk drain timeout")?;
            self.ring.wait_io(left)?;
            self.poll()?;
        }
        Ok(())
    }

    pub fn advance(&mut self, tick: u64, inputs: &[Clip; 2], due: Instant) -> Result<()> {
        for c in &mut self.cameras {
            c.advance_to(tick);
        }
        self.poll()?;
        if self.ingest.is_some() {
            let i = usize::try_from(tick - ARRIVAL)?;
            if i.is_multiple_of(50) {
                self.store.check_reserve()?;
            }
            let mask = self.capture(i, inputs)?;
            self.poll()?;
            let ingest = self.ingest.as_mut().unwrap();
            ingest.masks.push(mask);
            ingest
                .submit_us
                .push(u64::try_from(due.elapsed().as_micros())?);
        }
        Ok(())
    }

    pub fn submit(
        &mut self,
        tick: u64,
        plans: &[Plan],
        sent: &[bool],
        private: &super::private::Inputs,
    ) -> Result<()> {
        for list in &mut self.demands {
            list.clear();
        }
        for (&p, &started) in plans.iter().zip(sent) {
            if private.pinned(p) {
                continue;
            }
            if !started && tick == p.delivery && !self.ready(p) {
                self.not_ready
                    .push(usize::try_from(p.production.timestamp)?);
            }
            // A rolling ring protects only arrived media. Future pictures
            // cannot consume the capacity needed to admit this tick.
            if !started
                && tick < p.delivery
                && (self.ingest.is_none() || p.production.timestamp <= tick - ARRIVAL)
            {
                let mut req = p.demand();
                req.window.expiry = p.delivery + 1;
                self.demands[angle(p)].push(req);
            }
        }
        let [a, b] = &mut self.cameras;
        Residency::replace_pair(a, &self.demands[0], b, &self.demands[1])
            .map_err(anyhow::Error::msg)?;
        let mut pressure = false;
        for (i, c) in self.cameras.iter_mut().enumerate() {
            while let Some(req) = c.prefetch() {
                self.ring
                    .start(i * SLOTS + req.buffer, offset(i, req.disk), false)?;
                self.reads[i] += 1;
                self.pending += 1;
            }
            pressure |= c.next_recorded_read().is_some();
        }
        self.pressure += usize::from(pressure);
        self.poll()
    }

    fn slot(&self, p: Plan) -> Option<usize> {
        let i = angle(p);
        self.cameras[i]
            .ready(p.production.timestamp)
            .map(|s| i * SLOTS + s)
    }

    pub fn ready(&self, p: Plan) -> bool {
        self.slot(p).is_some()
    }

    pub fn copy(&mut self, p: Plan, dst: &mut [u8]) -> Result<()> {
        let slot = self.slot(p).context("input no longer resident")?;
        let start = Instant::now();
        dst.copy_from_slice(self.ring.buffer(slot));
        self.peak_copy_us = self.peak_copy_us.max(start.elapsed().as_micros());
        self.copied += 1;
        Ok(())
    }

    pub fn copies(&self) -> usize {
        self.copied
    }

    pub fn finish(&mut self) -> Result<serde_json::Value> {
        self.drain()?;
        self.store.check_reserve()?;
        for c in &self.cameras {
            c.assert_consistent();
        }
        let rolling = self.ingest.as_ref().map(|r| {
            json!({
                "first_source":r.first,"arrival_ticks":ARRIVAL,"history":HISTORY,
            "gap_masks":r.masks,"evictions":r.evictions,"submit_us":r.submit_us,
            "clean":r.masks.iter().all(|&m|m==0) && r.submit_us.iter().all(|&us|us<20_000)
            })
        });
        Ok(
            json!({"recording_bytes":self.store.space().recording_bytes,"rolling":rolling,
            "reads":self.reads,"pressure_ticks":self.pressure,"input_copies":self.copied,
            "unready_at_delivery":self.not_ready,
            "peak_copy_us":self.peak_copy_us,"read_slots_per_angle":READS}),
        )
    }
}
