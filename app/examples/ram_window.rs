//! Local byte-copy experiment, not a recorder backend. Eight synthetic
//! inputs, two rotating reads, a deliberately short volatile history.
use anyhow::{Result, ensure};
use replay_mxl::BYTES;
use std::{
    hint::black_box,
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

const CAMERAS: usize = 8;
const SLOTS: usize = 16;
const DELAY: usize = 12;
const PERIOD: Duration = Duration::from_millis(20);

struct Camera {
    id: usize,
    input: Vec<u8>,
    ring: Vec<u8>,
    output: Vec<u8>,
    reads: usize,
    invalid: usize,
}

impl Camera {
    fn new(id: usize) -> Self {
        let mut input = vec![0; BYTES];
        for (i, v) in input.iter_mut().enumerate() {
            *v = (i.wrapping_mul(71) ^ id).to_le_bytes()[0];
        }
        Self {
            id,
            input,
            ring: vec![0xff; SLOTS * BYTES],
            output: vec![0xff; BYTES],
            reads: 0,
            invalid: 0,
        }
    }
    fn copy(&mut self, tick: usize) {
        let stamp = (tick * CAMERAS + self.id).to_ne_bytes();
        let n = stamp.len();
        self.input[..n].copy_from_slice(&stamp);
        self.input[BYTES - n..].copy_from_slice(&stamp);
        let at = tick % SLOTS * BYTES;
        self.ring[at..at + BYTES].copy_from_slice(black_box(&self.input));
        if tick >= DELAY && self.id / 2 == (tick / 25) % (CAMERAS / 2) {
            let source = tick - DELAY;
            let at = source % SLOTS * BYTES;
            self.output.copy_from_slice(&self.ring[at..at + BYTES]);
            let expected = (source * CAMERAS + self.id).to_ne_bytes();
            let got = black_box(&self.output);
            self.invalid += usize::from(got[..n] != expected || got[BYTES - n..] != expected);
            self.reads += 1;
        }
    }
    fn verify(&self, end: usize) {
        assert_eq!(self.invalid, 0);
        for tick in end - SLOTS..end {
            let at = tick % SLOTS * BYTES;
            let expected = (tick * CAMERAS + self.id).to_ne_bytes();
            let n = expected.len();
            let got = &self.ring[at..at + BYTES];
            assert_eq!(&got[..n], &expected);
            assert_eq!(&got[BYTES - n..], &expected);
            assert!(got[n..BYTES - n] == self.input[n..BYTES - n]);
        }
    }
}

fn trial(cameras: &mut [Camera], workers: usize, count: usize) -> Result<()> {
    let start = Barrier::new(workers + 1);
    let done = Barrier::new(workers + 1);
    let mut finish = Vec::with_capacity(count);
    let mut work = Vec::with_capacity(count);
    let mut misses = Vec::with_capacity(count);
    thread::scope(|scope| {
        for shard in cameras.chunks_mut(CAMERAS / workers) {
            scope.spawn(|| {
                for tick in 0..SLOTS + count {
                    start.wait();
                    for camera in shard.iter_mut() {
                        camera.copy(tick);
                    }
                    done.wait();
                }
            });
        }
        for _ in 0..SLOTS {
            start.wait();
            done.wait();
        }
        let mut due = Instant::now() + PERIOD;
        for i in 0..count {
            thread::sleep(due.saturating_duration_since(Instant::now()));
            let begin = Instant::now();
            start.wait();
            done.wait();
            let end = Instant::now();
            work.push((end - begin).as_micros());
            finish.push((end - due).as_micros());
            due += PERIOD;
            if end >= due {
                misses.push(i);
            }
        }
    });
    for camera in cameras.iter() {
        camera.verify(SLOTS + count);
    }
    let reads: usize = cameras.iter().map(|c| c.reads).sum();
    ensure!(reads == 2 * (count + SLOTS - DELAY), "incorrect read count");
    work.sort_unstable();
    finish.sort_unstable();
    let p95 = (95 * count).div_ceil(100) - 1;
    println!(
        "{}",
        serde_json::json!({
            "synthetic":true,"workers":workers,"frames":count,"slots_per_input":SLOTS,
            "bytes_per_turn":(CAMERAS+2)*BYTES,"late_turns":misses,
            "work_us":{"median":work[count/2],"p95":work[p95],"max":work[count-1]},
            "finish_us":{"median":finish[count/2],"p95":finish[p95],"max":finish[count-1]},
        })
    );
    Ok(())
}

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [workers, count] = args.as_slice() else {
        anyhow::bail!("usage: ram_window WORKERS TURNS")
    };
    let workers = workers.parse()?;
    let count = count.parse()?;
    ensure!(
        matches!(workers, 1 | 2 | 4 | 8) && (100..=3000).contains(&count),
        "expected 1/2/4/8 workers and 100–3000 turns"
    );
    let mut cameras = (0..CAMERAS).map(Camera::new).collect::<Vec<_>>();
    trial(&mut cameras, workers, count)
}
