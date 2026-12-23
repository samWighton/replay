//! Count successful-path heap activity on the thread driving the production
//! scheduler. Keep the allocator shim out of the shipped binaries.
use replay_app::schedule::{Bus, Clip, Output, Schedule, Speed};
use replay_engine::residency::{Hold, READS};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local! {
    static ACTIVITY: Cell<usize> = const {Cell::new(0)};
}

struct Meter;

fn count() {
    // A const, destructor-free TLS counter neither allocates nor locks.
    ACTIVITY.with(|n| n.set(n.get().wrapping_add(1)));
}

// SAFETY: all layouts, pointers and ownership pass through unchanged to
// System. The default realloc and alloc_zeroed methods use these hooks too.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: same preconditions as the caller's GlobalAlloc::alloc.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        // SAFETY: the matching allocation was made by System.
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Meter = Meter;

// Only Rust allocations on the calling thread are metered. libjpeg
// manages its own C working memory independently.
#[cfg(feature = "native-jpeg")]
#[test]
fn warm_native_proxy_reuses_rust_storage_across_frame_sizes() {
    use replay_app::proxy::{encode, encode_into};
    use replay_processing::v210::{FRAME_BYTES, SMALL_BYTES};

    let small = vec![0; SMALL_BYTES];
    let full = vec![255; FRAME_BYTES];
    let mut rgb = Vec::new();
    let a = encode(&small, &mut rgb).unwrap();
    let b = encode(&full, &mut rgb).unwrap();
    assert_ne!(a, b);
    let mut jpeg = encode(&small, &mut rgb).unwrap();
    let before = ACTIVITY.get();
    for _ in 0..8 {
        encode_into(&full, &mut rgb, &mut jpeg).unwrap();
        assert_eq!(jpeg, b);
        encode_into(&small, &mut rgb, &mut jpeg).unwrap();
        assert_eq!(jpeg, a);
    }
    assert_eq!(ACTIVITY.get(), before);
    assert!(encode_into(&small[1..], &mut rgb, &mut jpeg).is_err());
    assert!(jpeg.is_empty());
}

fn edit(pair: &mut [Schedule; 2], at: u64) {
    // Each cycle covers 32 programme ticks. Use the previous cycle's
    // recordings, with a shared half-speed preview and a temporary booking.
    let start = at - 32;
    let clip = |offset, len| Clip {
        start: start + offset,
        end: start + offset + len,
        at: at + offset,
        speed: Speed::Normal,
    };
    pair[0].book(clip(24, 8)).unwrap();
    Schedule::sequence(pair, Bus::Programme, &[(0, clip(0, 12)), (1, clip(12, 12))]).unwrap();
    pair[0]
        .book_on(
            Bus::Preview,
            Clip {
                speed: Speed::Half,
                ..clip(0, 16)
            },
        )
        .unwrap();
    pair[1]
        .book_on(
            Bus::Preview,
            Clip {
                at: at + 32,
                ..clip(4, 6)
            },
        )
        .unwrap();
    pair[1].cancel(Bus::Preview, at + 32).unwrap();
    Schedule::replace(pair, Bus::Programme, 0, 1, clip(24, 8)).unwrap();
    Schedule::roll(pair, Bus::Programme, at + 12, at + 14).unwrap();
    assert!(Schedule::roll(pair, Bus::Programme, at + 12, at + 15).is_err());
    Schedule::angle(pair, Bus::Programme, 1, at + 14, at + 18).unwrap();
}

fn finish_preview(pair: &mut [Schedule; 2], at: u64) {
    // Four grains have aired at half speed. Play the remaining twelve at
    // normal speed, then freeze the other angle on the last grain.
    let (_, suffix) =
        Schedule::retime(pair, Bus::Preview, 0, at, at + 8, Speed::Normal, at + 31).unwrap();
    assert_eq!(suffix.finish(), Some(at + 20));
    let hold = Hold {
        start: suffix.end - 1,
        end: suffix.end,
        until: at + 32,
    };
    Schedule::mark_range(pair, hold).unwrap();
    let still = Clip::freeze(hold.start, at + 20, 12).unwrap();
    Schedule::sequence(pair, Bus::Preview, &[(1, still)]).unwrap();
}

// Use the space after the unguarded clear in alternate cycles.
fn edit_preview(pair: &mut [Schedule; 2], at: u64, phase: u64) {
    let bus = Bus::Preview;
    let start = at - 16;
    match phase {
        9 => {
            assert_eq!(Schedule::clear(pair, bus).unwrap().count(), 1);
            pair[0]
                .book_on(
                    bus,
                    Clip {
                        start,
                        end: start + 6,
                        at: at + 10,
                        speed: Speed::Normal,
                    },
                )
                .unwrap();
        }
        12 => {
            let (_, _, suffix) =
                Schedule::pause(pair, bus, 0, at + 10, at + 12, 6, at + 31).unwrap();
            assert_eq!(suffix.unwrap().at, at + 18);
        }
        15 => {
            let (_, suffix) = Schedule::resume(pair, bus, 0, at + 12, at + 18, at + 15).unwrap();
            assert_eq!(suffix.finish(), Some(at + 18));
            let angle = Clip::freeze(start + 5, at + 18, 4).unwrap();
            let later = Clip::freeze(start + 6, at + 24, 4).unwrap();
            pair[1].book_on(bus, angle).unwrap();
            pair[0].book_on(bus, later).unwrap();
            // The old return point now falls inside the extended block.
            assert!(Schedule::clear_inserts(pair, bus, suffix.finish()).is_err());
        }
        17 => {
            let removed = Schedule::clear_inserts(pair, bus, Some(at + 22)).unwrap();
            assert!(
                removed
                    .map(|(camera, clip)| (camera, clip.at))
                    .eq([(0, at + 15), (1, at + 18)])
            );
        }
        _ => {}
    }
}

fn check_preview(pair: &[Schedule; 2], at: u64, phase: u64) {
    let offset = match phase {
        10..12 => phase - 10,
        12..15 => 2,
        15..17 => phase - 12,
        17..24 => {
            assert!(pair.iter().all(|s| s.on(Bus::Preview) == Output::Black));
            return;
        }
        24..28 => 6,
        _ => return,
    };
    assert!(
        matches!(pair[0].on(Bus::Preview), Output::Frame { source, .. } if source == at - 16 + offset)
    );
}

#[test]
fn eight_full_hold_tables_wrap_and_replace_demands_without_heap_activity() {
    use replay_engine::residency::{MAX_FRAMES, MAX_HOLDS, Requirement, Residency, Window};
    let mut stores: [_; 8] = std::array::from_fn(|_| Residency::new(MAX_FRAMES));
    let baseline = ACTIVITY.get();
    for store in &mut stores {
        for n in 0..MAX_FRAMES as u64 {
            let write = store.capture(n).unwrap();
            store.complete(write.buffer, true);
        }
        for i in (0..MAX_HOLDS as u64).rev() {
            store
                .hold(Hold {
                    start: i * 25,
                    end: i * 25 + 50,
                    until: 1000,
                })
                .unwrap();
        }
    }
    let held_end = (MAX_HOLDS as u64 + 1) * 25;
    for tick in 0..128 {
        let plan = [tick, tick, held_end + 200].map(|source| Requirement {
            source,
            window: Window {
                earliest: tick,
                deadline: Some(tick),
                expiry: tick + 1,
            },
        });
        let mut entries = stores.each_mut().map(|s| (s, plan.as_slice()));
        Residency::replace_group(&mut entries).unwrap();
        for store in &mut stores {
            let (write, old) = store
                .capture_with_eviction(MAX_FRAMES as u64 + tick)
                .unwrap();
            assert_eq!(old, Some(held_end + tick));
            store.complete(write.buffer, true);
            while let Some(read) = store.prefetch() {
                store.complete(read.buffer, true);
            }
            assert!(store.ready(tick).is_some());
            store.advance_to(tick + 1);
        }
        for pair in stores.as_chunks::<2>().0 {
            let expected = [
                0..held_end,
                held_end + tick + 1..MAX_FRAMES as u64 + tick + 1,
            ];
            assert!(pair[0].coverage(0..u64::MAX).eq(expected.clone()));
            assert!(pair[0].common_coverage(&pair[1], 0..u64::MAX).eq(expected));
        }
    }
    for store in &stores {
        store.assert_consistent();
    }
    assert_eq!(ACTIVITY.get(), baseline);
}

#[test]
fn steady_state_capture_and_editing_use_no_heap() {
    let mut pair = [
        Schedule::delayed(64, 8).unwrap(),
        Schedule::delayed(64, 8).unwrap(),
    ];
    let before = ACTIVITY.get();
    drop(std::hint::black_box(Box::new(1_u64)));
    assert!(
        ACTIVITY.get() > before,
        "allocation instrumentation inactive"
    );
    let baseline = ACTIVITY.get();
    for tick in 0..10_240 {
        if tick >= 32 && tick % 32 == 0 {
            let mark = Schedule::mark(&mut pair, 8, 24).unwrap();
            assert_eq!(mark.end, tick);
            edit(&mut pair, tick)
        }
        let phase = tick % 64;
        let cycle = tick - phase;
        if phase == 40 {
            finish_preview(&mut pair, tick - 8);
        } else if cycle > 0 && phase < 32 {
            edit_preview(&mut pair, cycle, phase);
        }
        for s in &mut pair {
            for _ in 0..READS {
                let Some(r) = s.storage.prefetch() else { break };
                s.storage.complete(r.buffer, true);
            }
            for bus in Bus::ALL {
                assert!(!matches!(s.on(bus), Output::Miss { .. }));
            }
        }
        if cycle > 0 && phase < 32 {
            check_preview(&pair, cycle, phase);
        } else if phase >= 40 {
            let elapsed = phase - 40;
            let (camera, want) = if elapsed < 12 {
                (0, cycle + 4 + elapsed)
            } else {
                (1, cycle + 15)
            };
            assert!(
                matches!(pair[camera].on(Bus::Preview), Output::Frame { source, .. } if source == want)
            );
        }
        for s in &mut pair {
            s.advance();
            let r = s.storage.capture(tick).unwrap();
            s.storage.complete(r.buffer, true);
            s.storage.assert_consistent();
        }
    }
    assert_eq!(
        ACTIVITY.get(),
        baseline,
        "heap activity in media scheduling"
    );
}
