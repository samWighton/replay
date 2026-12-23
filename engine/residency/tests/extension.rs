use replay_residency::{Hold, MAX_FRAMES, Requirement, Residency, Window};

fn window(due: u64) -> Window {
    Window {
        earliest: due.saturating_sub(4),
        deadline: Some(due),
        expiry: due + 1,
    }
}

#[test]
fn extension_matches_replacement_through_wrap_holds_and_failed_io() {
    let offset = 17;
    let delay = 40;
    let mut delta = Residency::new(43);
    let mut full = Residency::new(43);
    for source in 0..(MAX_FRAMES * 3) as u64 {
        let tick = source + offset + 1;
        let start = tick.saturating_sub(delay);
        let plan: Vec<_> = (start..=source)
            .map(|source| Requirement {
                source,
                window: window(source + delay),
            })
            .collect();
        for s in [&mut delta, &mut full] {
            s.advance_to(tick);
            if source == 21 {
                s.hold(Hold {
                    start: 1,
                    end: 10,
                    until: 3000,
                })
                .unwrap();
            }
        }
        delta
            .extend_elapsed(offset, start, window(source + delay))
            .unwrap();
        full.slide_offset(&plan, offset).unwrap();
        compare_io(&mut delta, &mut full, source, !source.is_multiple_of(79));
    }
}

fn compare_io(delta: &mut Residency, full: &mut Residency, source: u64, ok: bool) {
    let write = delta.capture_with_eviction(source).unwrap();
    assert_eq!(Some(write), full.capture_with_eviction(source));
    delta.complete(write.0.buffer, ok);
    full.complete(write.0.buffer, ok);
    loop {
        assert_eq!(delta.read_queue(), full.read_queue());
        let r = delta.prefetch();
        assert_eq!(r, full.prefetch());
        let Some(r) = r else { break };
        let ok = !r.source.is_multiple_of(83);
        delta.complete(r.buffer, ok);
        full.complete(r.buffer, ok);
    }
    assert_eq!(delta.occupancy(), full.occupancy());
    assert_eq!(delta.backlog(), full.backlog());
    delta.assert_consistent();
}

#[test]
fn refused_extension_preserves_the_subscription() {
    let mut s = Residency::new(6);
    assert!(s.extend_elapsed(0, 0, window(7)).is_err());
    s.advance_to(1);
    s.extend_elapsed(0, 0, window(7)).unwrap();
    s.advance_to(2);
    for (offset, start, w) in [
        (2, 0, window(8)),
        (0, 1, window(8)),
        (0, 0, window(1)),
        (0, 0, window(6)),
        (
            0,
            0,
            Window {
                deadline: Some(9),
                ..window(8)
            },
        ),
    ] {
        assert!(s.extend_elapsed(offset, start, w).is_err());
    }
    s.extend_elapsed(0, 0, window(8)).unwrap();
    s.advance_to(3);
    assert_eq!(s.extend_elapsed(0, 0, window(9)), Err("no room for ingest"));
    assert_eq!(s.backlog().upcoming, 1);
    s.assert_consistent();
}

#[test]
fn separate_replay_windows_match_replacement_across_mark_expiry_and_wrap() {
    let mut delta = Residency::new(128);
    let mut full = Residency::new(128);
    let offset = 13;
    let delay = 109;
    let mut extra = Vec::new();
    let mut extensions = 0;
    for source in 0..(MAX_FRAMES * 2) as u64 {
        let tick = source + 1 + offset;
        let start = tick.saturating_sub(delay);
        let edit = source >= 100 && source.is_multiple_of(36);
        if edit {
            extra = (0..12)
                .map(|i| Requirement {
                    source: source - 15 + i,
                    window: window(tick + 5 + 2 * i),
                })
                .collect();
        }
        extra.retain(|r| r.window.expiry > tick);
        let plan: Vec<_> = extra
            .iter()
            .copied()
            .chain((start..=source).map(|source| Requirement {
                source,
                window: window(source + delay),
            }))
            .collect();
        for s in [&mut delta, &mut full] {
            s.advance_to(tick);
            if edit {
                s.hold(Hold {
                    start: source - 18,
                    end: source - 1,
                    until: tick + 25,
                })
                .unwrap();
            }
        }
        if edit || extra.is_empty() {
            delta.slide_offset(&plan, offset).unwrap();
        } else {
            assert!(
                delta
                    .extend_elapsed(offset, start, window(source + delay))
                    .is_err()
            );
            delta
                .extend_separate(offset, start, window(source + delay))
                .unwrap();
            extensions += 1;
        }
        full.slide_offset(&plan, offset).unwrap();
        compare_io(&mut delta, &mut full, source, true);
    }
    assert!(extensions > 2500);
}

#[test]
fn coalesced_plan_requires_replacement_even_after_a_failed_group_edit() {
    let mut a = Residency::new(20);
    let mut b = Residency::new(20);
    let feed = Requirement {
        source: 0,
        window: window(10),
    };
    let replay = Requirement {
        source: 0,
        window: window(6),
    };
    a.replace(&[replay, feed]).unwrap();
    let invalid = Requirement {
        source: 0,
        window: Window {
            expiry: 0,
            ..window(3)
        },
    };
    assert!(Residency::replace_pair(&mut a, &[feed], &mut b, &[invalid]).is_err());
    a.advance_to(7);
    assert_eq!(
        a.extend_separate(5, 0, window(11)),
        Err("coalesced delivery windows")
    );
    a.replace(&[feed]).unwrap();
    a.extend_separate(5, 0, window(11)).unwrap();
    a.assert_consistent();
}

#[test]
fn late_insert_read_cannot_supply_the_later_feed_window() {
    let mut store = Residency::new(64);
    for i in 0..30 {
        let req = store.capture(i).unwrap();
        store.complete(req.buffer, true);
    }
    store.advance_to(30);
    let plan: Vec<_> = std::iter::once(Requirement {
        source: 27,
        window: window(31),
    })
    .chain((0..30).map(|source| Requirement {
        source,
        window: window(source + 40),
    }))
    .collect();
    store.replace(&plan).unwrap();
    let read = store.prefetch().unwrap();
    assert_eq!(read.source, 27);
    for next in 31..=36 {
        store.advance_to(next);
        store.extend_separate(0, 0, window(next + 39)).unwrap();
        assert_eq!(store.pending_reads().collect::<Vec<_>>(), [27]);
    }
    // The second window has just opened when the retired read finishes.
    store.advance_to(63);
    store.complete(read.buffer, true);
    assert_eq!(store.ready(27), None);
    let mut reissued = false;
    while let Some(req) = store.prefetch() {
        if req.source == 27 {
            assert_eq!(req.window, Some(window(67)));
            reissued = true;
        }
        store.complete(req.buffer, true);
    }
    assert!(reissued);
    store.assert_consistent();
}
