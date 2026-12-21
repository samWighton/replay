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
        if tick % 64 == 40 {
            finish_preview(&mut pair, tick - 8);
        } else if tick >= 64 && tick % 64 == 9 {
            assert_eq!(Schedule::clear(&mut pair, Bus::Preview).unwrap().count(), 1);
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
        if tick % 64 >= 40 {
            let start = tick / 64 * 64;
            let elapsed = tick - (start + 40);
            let (camera, want) = if elapsed < 12 {
                (0, start + 4 + elapsed)
            } else {
                (1, start + 15)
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
