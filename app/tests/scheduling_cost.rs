//! Opt-in release measurement. See research/scheduling-cost.md for scope.
use replay_app::schedule::{Bus, Clip, Output, Schedule, Speed, Switcher};
use replay_engine::residency::{MAX_FRAMES, READS, WRITES};
use std::hint::black_box;
use std::time::{Duration, Instant};

const CYCLE: u64 = 32;
const TURNS: usize = 4096;

fn edit(pair: &mut [Schedule; 2], switcher: &mut Switcher, tick: u64) {
    switcher.take(tick).unwrap();
    let mark = Schedule::mark(pair, 24, CYCLE).unwrap();
    let first = Clip {
        start: mark.start,
        end: mark.start + 12,
        at: tick + 3,
        speed: Speed::Normal,
    };
    let second = Clip {
        start: first.end,
        end: mark.end,
        at: first.at + 12,
        speed: Speed::Normal,
    };
    Schedule::sequence(pair, Bus::Programme, &[(0, first), (1, second)]).unwrap();
    Schedule::instant(pair, Bus::Preview, 0, 12, Speed::Half).unwrap();
    Schedule::roll(pair, Bus::Programme, second.at, second.at + 2).unwrap();
}

fn turn(pair: &mut [Schedule; 2], switcher: &mut Switcher, editing: bool) {
    let tick = pair[0].next();
    if editing {
        edit(pair, switcher, tick);
    }
    for s in &mut *pair {
        for _ in 0..READS {
            let Some(read) = s.storage.prefetch() else {
                break;
            };
            s.storage.complete(read.buffer, true);
        }
    }
    for bus in Bus::ALL {
        let (_, output) = black_box(switcher.select(pair, bus));
        if tick >= switcher.delay() as u64 {
            assert!(matches!(output, Output::Frame { .. }), "{tick}: {output:?}");
        }
    }
    for s in &mut *pair {
        s.advance();
    }
    for s in pair {
        let write = s.storage.capture(tick).unwrap();
        s.storage.complete(write.buffer, true);
    }
}

fn report(label: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    let n = samples.len();
    let us = |d: Duration| d.as_secs_f64() * 1e6;
    let percentile = |p: usize| us(samples[(p * n).div_ceil(100) - 1]);
    println!(
        "{label} n={n} us/turn mean={:.2} p50={:.2} p95={:.2} p99={:.2} max={:.2}",
        us(samples.iter().sum()) / n as f64,
        percentile(50),
        percentile(95),
        percentile(99),
        percentile(100),
    );
}

fn run(start: Instant, frames: usize, delay: usize, mixed: bool) {
    let mut pair = [(); 2].map(|_| Schedule::delayed(frames, delay).unwrap());
    let mut switcher = Switcher::new(delay);
    let mut steady = Vec::with_capacity(TURNS);
    let mut bursts = Vec::with_capacity(TURNS);
    let mut step = |editing: bool| {
        assert!(start.elapsed() < Duration::from_secs(20), "run too slow");
        let before = Instant::now();
        turn(&mut pair, &mut switcher, editing);
        before.elapsed()
    };
    for _ in 0..frames {
        step(false);
    }
    for i in 0..4 * CYCLE {
        step(mixed && i.is_multiple_of(CYCLE));
    }
    for i in 0..TURNS {
        let editing = mixed && (i as u64).is_multiple_of(CYCLE);
        let elapsed = step(editing);
        if editing {
            bursts.push(elapsed);
        } else {
            steady.push(elapsed);
        }
    }
    for s in pair {
        assert_eq!(s.storage.stored(), frames);
        s.storage.assert_consistent();
    }
    println!("frames/camera={frames} delay={delay} mixed={mixed}");
    report("no edit", &mut steady);
    if mixed {
        report("edit burst", &mut bursts);
    }
}

#[test]
#[ignore = "manual release measurement, see research/scheduling-cost.md"]
fn dual_scheduling_cost() -> Result<(), &'static str> {
    if cfg!(debug_assertions) {
        return Err("use --release");
    }
    let start = Instant::now();
    run(start, 300, 12, false);
    run(start, MAX_FRAMES, 12, false);
    run(start, MAX_FRAMES, MAX_FRAMES - WRITES, false);
    run(start, MAX_FRAMES, 1500, true);
    Ok(())
}
