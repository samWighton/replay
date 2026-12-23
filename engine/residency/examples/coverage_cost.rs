//! Compare full control-page range scans with and without a snapshot.
use replay_residency::{MAX_FRAMES, Residency};
use std::{hint::black_box, ops::Range, time::Instant};

fn store(run: u64, offset: u64) -> Residency {
    let mut store = Residency::new(MAX_FRAMES);
    for i in 0..MAX_FRAMES as u64 {
        let req = store.capture(i + i / run + offset).unwrap();
        store.complete(req.buffer, true);
    }
    store
}

fn digest(ranges: impl Iterator<Item = Range<u64>>) -> u64 {
    ranges.fold(0_u64, |s, r| {
        s.rotate_left(7) ^ r.start ^ r.end.rotate_left(32)
    })
}

fn cost(mut sample: impl FnMut() -> u64) -> u128 {
    let mut elapsed = [0; 31];
    for ns in &mut elapsed {
        let start = Instant::now();
        for _ in 0..100 {
            black_box(sample());
        }
        *ns = start.elapsed().as_nanos() / 100;
    }
    elapsed.sort_unstable();
    elapsed[15]
}

fn main() {
    for run in [1800, 900, 50, 4, 1] {
        let a = store(run, 0);
        let b = store(run, 1);
        for common in [false, true] {
            let snapshot = || {
                let a = black_box(&a);
                if common {
                    digest(a.common(black_box(&b), 0..u64::MAX, &mut [[0; MAX_FRAMES]; 2]))
                } else {
                    digest(a.available(0..u64::MAX, &mut [0; MAX_FRAMES]))
                }
            };
            let direct = || {
                let a = black_box(&a);
                if common {
                    digest(a.common_coverage(black_box(&b), 0..u64::MAX))
                } else {
                    digest(a.coverage(0..u64::MAX))
                }
            };
            assert_eq!(snapshot(), direct());
            let adaptive = || {
                if black_box(&a).fragmented(0..u64::MAX)
                    || common && black_box(&b).fragmented(0..u64::MAX)
                {
                    snapshot()
                } else {
                    direct()
                }
            };
            assert_eq!(snapshot(), adaptive());
            println!(
                "run={run} common={common} snapshot_ns={} direct_ns={} adaptive_ns={} digest={:016x}",
                cost(snapshot),
                cost(direct),
                cost(adaptive),
                direct()
            );
        }
    }
}
