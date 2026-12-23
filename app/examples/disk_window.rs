//! Paced local storage test: eight synthetic inputs, two rotating reads.
//! One anonymous file and one registered pool. No MXL or image processing.
use anyhow::{Context, Result, ensure};
use replay_engine::{
    residency::{Delivery, READS, Request, Requirement, Residency, WRITES, Window},
    ring::Ring,
    store::Store,
};
use replay_mxl::BYTES;
use std::{
    path::Path,
    time::{Duration, Instant},
};

const CAMERAS: usize = 8;
const HISTORY: usize = 64;
const LAG: u64 = 12;
const SLOTS: usize = 48;
const PERIOD: Duration = Duration::from_millis(20);
const RESERVE: u64 = 20_000_000_000;

fn pair(tick: u64) -> [usize; 2] {
    let a = (tick / 25 % 4) as usize * 2;
    [a, a + 1]
}

// Stamp every block to detect a misplaced or partially stale transfer.
fn stamp(camera: usize, source: u64, block: usize) -> [u8; 8] {
    ((source << 32) | ((camera as u64) << 24) | block as u64).to_le_bytes()
}

#[derive(Clone, Copy)]
struct Transfer {
    camera: usize,
    request: Request,
    started: Instant,
    completed: Option<Instant>,
}

struct Trial {
    ring: Ring,
    store: Store,
    flows: [Residency; CAMERAS],
    writes: usize,
    // Logical per-Flow read buffers share the remaining physical slots.
    // Keep completed reads until their delivery window expires.
    slots: [Option<Transfer>; SLOTS],
    pending: usize,
    write_us: Vec<u128>,
    read_us: Vec<u128>,
    submitted_us: Vec<u128>,
    inflight_writes: Vec<usize>,
    gaps: Vec<(u64, usize)>,
    misses: Vec<(u64, usize)>,
    miss_states: Vec<&'static str>,
    late: Vec<(u64, usize, u128)>,
    verified: usize,
}

impl Trial {
    fn new(root: &Path, turns: usize, writes: usize) -> Result<Self> {
        ensure!(root.is_dir(), "expected an existing recording directory");
        let store = Store::open(root, CAMERAS * HISTORY, BYTES, 3_000_000_000, RESERVE)?;
        let mut ring = Ring::new(store.file()?, SLOTS, BYTES)?;
        for slot in 0..CAMERAS * writes {
            ring.buffer_mut(slot).fill(0x51);
        }
        Ok(Self {
            ring,
            store,
            flows: std::array::from_fn(|_| Residency::with_buffers(HISTORY, writes, READS)),
            writes,
            slots: [None; SLOTS],
            pending: 0,
            write_us: Vec::with_capacity(turns * CAMERAS),
            read_us: Vec::with_capacity(turns * 2),
            submitted_us: Vec::with_capacity(turns),
            inflight_writes: Vec::with_capacity(turns),
            gaps: Vec::with_capacity(turns * CAMERAS),
            misses: Vec::with_capacity(turns * 2),
            miss_states: Vec::with_capacity(turns * 2),
            late: Vec::with_capacity(turns * 2),
            verified: 0,
        })
    }

    fn start(&mut self, slot: usize, camera: usize, request: Request) -> Result<()> {
        ensure!(self.slots[slot].is_none(), "physical slot still held");
        let offset = ((request.disk * CAMERAS + camera) * BYTES) as u64;
        self.slots[slot] = Some(Transfer {
            camera,
            request,
            started: Instant::now(),
            completed: None,
        });
        self.ring.start(slot, offset, request.window.is_none())?;
        self.pending += 1;
        Ok(())
    }

    fn service(&mut self) -> Result<()> {
        let mut error = None;
        self.ring.poll(&mut |slot, result| {
            self.pending -= 1;
            let op = self.slots[slot].unwrap();
            let now = Instant::now();
            let us = now.duration_since(op.started).as_micros();
            let req = self.flows[op.camera].complete(op.request.buffer, result.is_ok());
            assert_eq!(req.source, op.request.source);
            if req.window.is_none() {
                self.write_us.push(us);
                self.slots[slot] = None;
            } else {
                self.read_us.push(us);
                if self.flows[op.camera].ready(req.source).is_none() {
                    self.slots[slot] = None;
                } else {
                    self.slots[slot].as_mut().unwrap().completed = Some(now);
                }
            }
            if let Err(e) = result {
                error = Some(e);
            }
        })?;
        if let Some(e) = error {
            return Err(e.into());
        }
        Ok(())
    }

    fn wait_until(&mut self, end: Instant) -> Result<()> {
        self.service()?;
        while self.pending > 0 && Instant::now() < end {
            self.ring
                .wait_io(end.saturating_duration_since(Instant::now()))?;
            self.service()?;
        }
        Ok(())
    }

    fn deliver(&mut self, tick: u64, due: Instant) -> Result<()> {
        let Some(source) = tick.checked_sub(LAG) else {
            return Ok(());
        };
        for camera in pair(tick) {
            let Some(buffer) = self.flows[camera].ready(source) else {
                let state = match self.flows[camera].delivery(source) {
                    Delivery::Missing => {
                        ensure!(
                            self.gaps.binary_search(&(source, camera)).is_ok(),
                            "lost admitted capture"
                        );
                        "capture_gap"
                    }
                    Delivery::Writing => "writing",
                    Delivery::Recorded => "not_dispatched",
                    Delivery::Reading => "reading",
                    other => anyhow::bail!("unexpected delivery {other:?} at {camera}/{source}"),
                };
                self.miss_states.push(state);
                self.misses.push((source, camera));
                continue;
            };
            let slot = self
                .slots
                .iter()
                .position(|s| {
                    s.is_some_and(|op| {
                        op.camera == camera
                            && op.request.buffer == buffer
                            && op.request.source == source
                    })
                })
                .context("missing physical read slot")?;
            if let Some(delay) = self.slots[slot]
                .unwrap()
                .completed
                .context("unobserved read")?
                .checked_duration_since(due)
            {
                self.late.push((source, camera, delay.as_micros()));
            }
            for (block, bytes) in self
                .ring
                .buffer(slot)
                .as_chunks::<4096>()
                .0
                .iter()
                .enumerate()
            {
                ensure!(
                    bytes[..8] == stamp(camera, source, block),
                    "wrong read at {camera}/{source}/{block}"
                );
            }
            self.verified += 1;
            self.slots[slot] = None;
        }
        Ok(())
    }

    fn plan(&mut self, tick: u64, end: u64, lead: u64) -> Result<()> {
        // The current pair has already been consumed. Expire it before
        // admitting the next pair, including across a camera change.
        for (camera, flow) in self.flows.iter_mut().enumerate() {
            let mut plan = [Requirement {
                source: 0,
                window: Window {
                    earliest: 0,
                    deadline: None,
                    expiry: 0,
                },
            }; 6];
            let mut n = 0;
            for due in (tick + 1).max(LAG)..(tick + lead + 1).min(end) {
                if pair(due).contains(&camera) {
                    plan[n] = Requirement {
                        source: due - LAG,
                        window: Window {
                            earliest: due - lead,
                            deadline: Some(due),
                            expiry: due + 1,
                        },
                    };
                    n += 1;
                }
            }
            flow.replace(&plan[..n]).map_err(anyhow::Error::msg)?;
        }
        for slot in CAMERAS * self.writes..SLOTS {
            if self.slots[slot].is_some() {
                continue;
            }
            let next = self
                .flows
                .iter()
                .enumerate()
                .filter_map(|(camera, f)| Some((f.next_prefetch()?.source, camera)))
                .min();
            let Some((_, camera)) = next else { break };
            let req = self.flows[camera]
                .prefetch()
                .context("lost read candidate")?;
            self.start(slot, camera, req)?;
        }
        self.service()
    }

    fn capture(&mut self, tick: u64) -> Result<()> {
        self.inflight_writes
            .push(self.slots[..CAMERAS * self.writes].iter().flatten().count());
        for camera in 0..CAMERAS {
            let Some(req) = self.flows[camera].capture(tick) else {
                self.gaps.push((tick, camera));
                continue;
            };
            let slot = camera * self.writes + req.buffer;
            for (block, bytes) in self
                .ring
                .buffer_mut(slot)
                .as_chunks_mut::<4096>()
                .0
                .iter_mut()
                .enumerate()
            {
                bytes[..8].copy_from_slice(&stamp(camera, tick, block));
            }
            self.start(slot, camera, req)?;
        }
        self.service()
    }

    fn run(&mut self, turns: u32, lead: u64) -> Result<bool> {
        let base = Instant::now();
        for turn in 0..turns {
            let due = base + PERIOD * turn;
            self.wait_until(due)?;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            self.service()?;
            let tick = u64::from(turn);
            for f in &mut self.flows {
                f.advance_to(tick)
            }
            if lead > 0 {
                self.deliver(tick, due)?;
                self.plan(tick, u64::from(turns), lead)?;
            }
            if turn.is_multiple_of(50) {
                self.store.check_reserve()?;
            }
            self.capture(tick)?;
            self.submitted_us.push(due.elapsed().as_micros());
        }
        let tail = Instant::now();
        self.wait_until(tail + Duration::from_secs(1))?;
        let drained = Instant::now();
        ensure!(self.pending == 0, "drain timeout");
        self.store.check_reserve()?;
        for flow in &self.flows {
            flow.assert_consistent()
        }
        self.report(
            turns,
            lead,
            drained.duration_since(base),
            drained.duration_since(tail),
        )
    }

    fn report(&self, turns: u32, lead: u64, elapsed: Duration, drain: Duration) -> Result<bool> {
        let deliveries = if lead == 0 {
            0
        } else {
            2 * (turns as usize - usize::try_from(LAG)?)
        };
        ensure!(
            self.verified + self.misses.len() == deliveries
                && self.read_us.len()
                    == self.verified
                        + self
                            .miss_states
                            .iter()
                            .filter(|&&state| state == "reading")
                            .count()
                && self.slots.iter().all(Option::is_none)
                && self.write_us.len() + self.gaps.len() == CAMERAS * turns as usize,
            "unaccounted transfers"
        );
        let clean = self.gaps.is_empty()
            && self.misses.is_empty()
            && self.late.is_empty()
            && self.submitted_us.iter().all(|&us| us < PERIOD.as_micros());
        println!(
            "{}",
            serde_json::json!({
                "schema":"replay-disk-window-1","synthetic":true,"clean":clean,"turns":turns,
                "cameras":CAMERAS,"history":HISTORY,"lead":lead,"lag":LAG,
                "writes_per_camera":self.writes,"read_slots":SLOTS-CAMERAS*self.writes,
                "inflight_before_capture":self.inflight_writes,
                "drain_us":drain.as_micros(),
                "elapsed_us":elapsed.as_micros(),
                "registered_bytes":Ring::pool_bytes(SLOTS,BYTES)?,
                "minimum_free":self.store.space().minimum_available_bytes,
                "btrfs_nocow":self.store.space().btrfs_nocow,
                "late_reads":self.late,
                "miss_states":self.miss_states,
                "timely":self.verified-self.late.len(),
                "write_us":self.write_us,"read_us":self.read_us,"submit_us":self.submitted_us,
                "gaps":self.gaps,"misses":self.misses,"verified":self.verified,
                "evictions":self.flows.each_ref().map(Residency::evicted)
            })
        );
        Ok(clean)
    }
}

fn check(turns: u32, lead: u64, writes: usize) -> Result<()> {
    ensure!(
        (50..=250).contains(&turns) && (WRITES..=5).contains(&writes) && lead <= 6,
        "choose 50–250 turns, 0–6 ticks of read lead and 4–5 writes per camera"
    );
    ensure!(
        CAMERAS * writes + 2 * usize::try_from(lead)? <= SLOTS,
        "read window exceeds shared pool"
    );
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [root, turns, lead, writes] = args.as_slice() else {
        anyhow::bail!("disk_window DIRECTORY TURNS LEAD WRITES_PER_CAMERA (lead 0: capture only)")
    };
    let turns = turns.to_str().context("turns")?.parse::<u32>()?;
    let lead = lead.to_str().context("lead")?.parse::<u64>()?;
    let writes = writes.to_str().context("writes")?.parse()?;
    check(turns, lead, writes)?;
    let mut trial = Trial::new(Path::new(root), turns as usize, writes)?;
    ensure!(trial.run(turns, lead)?, "storage deadline missed");
    Ok(())
}

#[test]
fn two_bus_windows_must_fit_after_all_capture_reservations() {
    assert!(check(100, 6, 4).is_ok());
    assert!(check(100, 4, 5).is_ok());
    assert!(check(100, 5, 5).is_err());
    assert!(check(100, 0, 5).is_ok());
}
