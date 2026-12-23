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
        let write = delta.capture_with_eviction(source).unwrap();
        assert_eq!(Some(write), full.capture_with_eviction(source));
        let ok = !source.is_multiple_of(79);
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
