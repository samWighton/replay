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
}

fn angle(p: Plan) -> usize {
    assert!(p.production.flow == A.production || p.production.flow == B.production);
    usize::from(p.production.flow == B.production)
}

fn offset(camera: usize, disk: usize) -> u64 {
    ((2 * disk + camera) * FRAME_BYTES) as u64
}

impl Disk {
    pub fn record(root: &Path, inputs: &[Clip; 2], frames: usize) -> Result<Self> {
        ensure!(
            frames <= 200 && root.is_dir(),
            "use an existing recording directory and at most 200 handoffs"
        );
        // Preserve the same write reserve as a running recorder.
        let capacity = frames + WRITES;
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
        };
        for i in 0..frames {
            for (camera, clip) in inputs.iter().enumerate() {
                let req = disk.cameras[camera]
                    .capture(i as u64)
                    .context("capture refused")?;
                let slot = camera * SLOTS + req.buffer;
                disk.ring
                    .buffer_mut(slot)
                    .copy_from_slice(&clip[i % clip.len()]);
                disk.ring.start(slot, offset(camera, req.disk), true)?;
                disk.pending += 1;
            }
            if (i + 1) % WRITES == 0 || i + 1 == frames {
                disk.drain()?;
                disk.store.check_reserve()?;
            }
        }
        Ok(disk)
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

    pub fn advance(&mut self, tick: u64) -> Result<()> {
        for c in &mut self.cameras {
            c.advance_to(tick);
        }
        self.poll()
    }

    pub fn submit(&mut self, tick: u64, plans: &[Plan], sent: &[bool]) -> Result<()> {
        for list in &mut self.demands {
            list.clear();
        }
        for (&p, &started) in plans.iter().zip(sent) {
            if !started && tick == p.delivery && !self.ready(p) {
                self.not_ready
                    .push(usize::try_from(p.production.timestamp)?);
            }
            if !started && tick < p.delivery {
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

    pub fn finish(&mut self) -> Result<serde_json::Value> {
        self.drain()?;
        self.store.check_reserve()?;
        for c in &self.cameras {
            c.assert_consistent();
        }
        Ok(json!({"recording_bytes":self.store.space().recording_bytes,
            "reads":self.reads,"pressure_ticks":self.pressure,"input_copies":self.copied,
            "unready_at_delivery":self.not_ready,
            "peak_copy_us":self.peak_copy_us,"read_slots_per_angle":READS}))
    }
}
