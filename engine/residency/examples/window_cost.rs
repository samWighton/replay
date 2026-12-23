//! CPU-only dispatch and coverage cost. No storage device or frame copies.
use replay_residency::{Hold, Requirement, Residency, Window};
use std::{hint::black_box, time::Instant};

fn trial(slots: usize, delay: u64, monitor: bool) {
    let mut store = Residency::with_buffers(slots, 12, 12);
    let mut plan = Vec::with_capacity(usize::try_from(delay).unwrap());
    let mut times = Vec::with_capacity(3000);
    let mut digest = 0u64;
    let warm = slots as u64;
    for source in 0..warm + 3000 {
        let start = Instant::now();
        let tick = source + 1;
        store.advance_to(tick);
        if tick == warm {
            store
                .hold(Hold {
                    start: 1,
                    end: 11,
                    until: tick + 2000,
                })
                .unwrap();
        }
        plan.clear();
        for n in tick.saturating_sub(delay)..tick {
            let due = n + delay;
            plan.push(Requirement {
                source: n,
                window: Window {
                    earliest: due - 5,
                    deadline: Some(due),
                    expiry: due + 1,
                },
            });
        }
        store.slide(&plan).unwrap();
        let (write, evicted) = store.capture_with_eviction(source).unwrap();
        store.complete(write.buffer, true);
        digest = digest.rotate_left(7) ^ evicted.unwrap_or(0) ^ write.disk as u64;
        while let Some(read) = store.prefetch() {
            store.complete(read.buffer, true);
            digest = digest.rotate_left(11) ^ read.source;
        }
        if let Some(due) = tick.checked_sub(delay) {
            assert!(store.ready(due).is_some());
            if monitor {
                black_box(store.occupancy());
                black_box(store.recorded_suffix(due));
                black_box(store.delivery(due + 6));
                black_box(store.backlog());
            }
        }
        if source >= warm {
            times.push(start.elapsed().as_nanos());
        }
    }
    store.assert_consistent();
    times.sort_unstable();
    println!(
        "{slots} slots delay={delay} monitor={monitor} median_ns={} p95_ns={} digest={digest:016x}",
        times[1499], times[2849]
    );
}

fn main() {
    for (slots, delay) in [(80, 50), (1800, 50), (1800, 1500)] {
        for monitor in [false, true] {
            trial(slots, delay, monitor);
        }
    }
}
