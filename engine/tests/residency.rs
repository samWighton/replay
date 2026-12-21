use replay_engine::residency::{MAX_FRAMES, Requirement, Residency, WRITES, Window};

fn need(source: u64, earliest: u64, deadline: Option<u64>, expiry: u64) -> Requirement {
    Requirement {
        source,
        window: Window {
            earliest,
            deadline,
            expiry,
        },
    }
}

fn record(store: &mut Residency, source: u64) {
    let write = store.capture(source).unwrap();
    store.complete(write.buffer, true);
}

#[test]
fn sparse_backfill_and_deadlines_are_independent_of_source_order() {
    let mut store = Residency::new(WRITES + 4);
    store
        .replace(&[
            need(0, 0, None, 10),
            need(1, 0, Some(6), 10),
            need(2, 0, Some(1), 7),
            need(3, 4, Some(4), 8),
        ])
        .unwrap();
    assert!(store.prefetch().is_none());
    record(&mut store, 0);
    record(&mut store, 1);
    let gap = store.capture(2).unwrap();
    record(&mut store, 3);
    let first = store.prefetch().unwrap();
    assert_eq!(first.source, 1);
    store.advance_to(3);
    store.complete(gap.buffer, true);
    let late = store.prefetch().unwrap();
    assert_eq!(late.source, 2);
    store.complete(late.buffer, true);
    assert_eq!(store.ready(2), Some(late.buffer));
    assert_eq!(store.prefetch().unwrap().source, 0);
    assert!(store.prefetch().is_none());
    store.advance_to(4);
    assert_eq!(store.prefetch().unwrap().source, 3);
    store.advance_to(7);
    assert_eq!(store.ready(2), None);
}

#[test]
fn overlapping_revisions_share_one_delivery_and_rejection_is_atomic() {
    let mut store = Residency::new(WRITES + 1);
    record(&mut store, 0);
    let a = need(0, 0, Some(4), 5);
    let b = need(0, 1, Some(2), 8);
    store.replace(&[a]).unwrap();
    let read = store.prefetch().unwrap();
    store.replace(&[b, a]).unwrap();
    let completed = store.complete(read.buffer, true);
    assert_eq!(
        completed.window,
        Some(Window {
            earliest: 0,
            deadline: Some(2),
            expiry: 8
        })
    );
    store.advance_to(2);
    store.replace(&[b]).unwrap();
    assert!(store.replace(&[a, need(1, 0, None, 5)]).is_err());
    assert!(store.replace(&[a, need(0, 8, None, 7)]).is_err());
    assert!(store.replace(&[need(0, 0, Some(3), 3)]).is_err());
    assert!(store.replace(&vec![a; MAX_FRAMES + 1]).is_err());
    store.advance_to(6);
    for source in 1..10 {
        record(&mut store, source)
    }
    assert!(store.contains(0));
    assert_eq!(store.ready(0), Some(read.buffer));
    assert!(store.prefetch().is_none());
    store.advance_to(8);
    assert_eq!(store.ready(0), None);
    record(&mut store, 10);
    assert!(!store.contains(0));
}

#[test]
fn disjoint_uses_release_memory_in_the_gap_but_keep_the_recording() {
    let mut store = Residency::new(WRITES + 1);
    record(&mut store, 0);
    store
        .replace(&[need(0, 10, None, 12), need(0, 0, None, 2)])
        .unwrap();
    let r = store.prefetch().unwrap();
    store.complete(r.buffer, true);
    store.advance_to(2);
    assert_eq!(store.ready(0), None);
    assert!(store.prefetch().is_none());
    for i in 1..10 {
        record(&mut store, i)
    }
    store.advance_to(10);
    assert_eq!(store.prefetch().unwrap().source, 0);
}

#[test]
fn cancellation_releases_ready_buffers_but_waits_for_kernel_ownership() {
    let mut store = Residency::new(WRITES + 2);
    record(&mut store, 0);
    record(&mut store, 1);
    let plan = [need(0, 0, None, 5), need(1, 0, None, 5)];
    store.replace(&plan).unwrap();
    let pending = store.prefetch().unwrap();
    let ready = store.prefetch().unwrap();
    store.complete(ready.buffer, true);
    store.replace(&[]).unwrap();
    assert_eq!(store.inflight(), 1);
    assert_eq!(store.ready(1), None);
    for source in 2..12 {
        record(&mut store, source)
    }
    assert!(store.contains(0));
    assert!(!store.contains(1));
    store.replace(&plan).unwrap();
    assert!(store.prefetch().is_none());
    store.complete(pending.buffer, true);
    assert_eq!(store.ready(0), None);
    assert_eq!(store.prefetch().unwrap().source, 0);
}

#[test]
fn exhaustive_revisions_with_partial_completions() {
    // Each bit represents a Grain. Only uninterrupted demand can keep the
    // original delivery, regardless of when the kernel returns its buffer.
    let mut store = Residency::new(WRITES + 3);
    for source in 0..3 {
        record(&mut store, source)
    }
    let snapshot = |mask: u8| {
        (0..3)
            .filter(|&s| mask & (1 << s) != 0)
            .map(|s| need(s, 0, None, 10))
            .collect::<Vec<_>>()
    };
    for original in 0..8u8 {
        for early in 0..8u8 {
            for revision in 0..8u8 {
                for final_set in 0..8u8 {
                    store.replace(&snapshot(original)).unwrap();
                    let mut pending = Vec::new();
                    while let Some(r) = store.prefetch() {
                        if early & (1 << r.source) != 0 {
                            store.complete(r.buffer, true);
                        } else {
                            pending.push(r)
                        }
                    }
                    store.replace(&snapshot(revision)).unwrap();
                    store.replace(&snapshot(final_set)).unwrap();
                    for r in pending.into_iter().rev() {
                        store.complete(r.buffer, true);
                    }
                    let retained = original & revision & final_set;
                    for s in 0..3 {
                        assert_eq!(
                            store.ready(s).is_some(),
                            retained & (1 << s) != 0,
                            "original={original} early={early} revision={revision} final={final_set} source={s}"
                        );
                    }
                    let mut missing = final_set & !retained;
                    while let Some(r) = store.prefetch() {
                        assert_ne!(missing & (1 << r.source), 0);
                        missing &= !(1 << r.source);
                        store.complete(r.buffer, true);
                    }
                    assert_eq!(missing, 0);
                    store.replace(&[]).unwrap();
                }
            }
        }
    }
}
