use replay_engine::residency::{Hold, MAX_FRAMES, READS, Requirement, Residency, WRITES, Window};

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
fn indexed_and_scanned_occupancy_agree_through_rolling_edits() {
    let mut ordered = Residency::new(80);
    let mut edited = Residency::new(80);
    for i in 0..600u64 {
        let first = i.saturating_sub(10 + i % 25);
        let mut plan = (first..=i + 2)
            .map(|n| need(n, i + 1, None, i + 5))
            .collect::<Vec<_>>();
        for store in [&mut ordered, &mut edited] {
            store.advance_to(i);
            if i % 17 == 0 && i > 12 && store.recorded(i - 12..i - 6) {
                store
                    .hold(Hold {
                        start: i - 12,
                        end: i - 6,
                        until: i + 27,
                    })
                    .unwrap();
            }
        }
        ordered.replace(&plan).unwrap();
        // The identical demand in reverse order takes the merge path.
        plan.reverse();
        edited.replace(&plan).unwrap();
        let (a, x) = ordered.capture_with_eviction(i).unwrap();
        let (b, y) = edited.capture_with_eviction(i).unwrap();
        assert_eq!(x, y);
        assert_eq!(ordered.occupancy(), edited.occupancy());
        ordered.complete(a.buffer, i % 13 != 0);
        edited.complete(b.buffer, i % 13 != 0);
        assert_eq!(ordered.occupancy(), edited.occupancy());
        ordered.assert_consistent();
        edited.assert_consistent();
    }
}

#[test]
fn occupancy_counts_only_committed_parts_of_continuous_demand() {
    let mut store = Residency::new(32);
    for source in 0..34 {
        if !matches!(source, 3 | 6) {
            record(&mut store, source);
        }
    }
    store.replace(&[need(17, 0, None, 40)]).unwrap();
    let read = store.prefetch().unwrap();
    for (start, end) in [(12, 17), (9, 14)] {
        store
            .hold(Hold {
                start,
                end,
                until: 30,
            })
            .unwrap();
    }
    let plan = (0..12).map(|i| need(i, 2, None, 20)).collect::<Vec<_>>();
    store.replace(&plan).unwrap();
    let u = store.occupancy();
    // 0–11 has two gaps. Holds overlap one another and the last
    // three demanded pictures. A retired read still protects 17.
    assert_eq!(
        (u.demanded_only, u.held_only, u.held_and_demanded, u.io_only),
        (7, 5, 3, 1)
    );
    assert_eq!(u.oldest_evictable, Some(18));
    assert_eq!((u.evictable, u.protected), (16, 16));
    let (w, old) = store.capture_with_eviction(34).unwrap();
    assert_eq!(old, Some(18));
    store.assert_consistent();
    store
        .replace(&[
            need(33, 0, None, 20),
            need(34, 0, None, 20),
            need(35, 0, None, 20),
        ])
        .unwrap();
    assert_eq!(store.occupancy().demanded_only, 1);
    store.complete(w.buffer, true);
    assert_eq!(store.occupancy().demanded_only, 2);
    store.complete(read.buffer, true);
    store.assert_consistent();
    // Endpoint distance alone cannot prove contiguity for a repeated
    // source with disjoint windows and an intervening missing demand.
    store
        .replace(&[
            need(0, 0, None, 4),
            need(0, 6, None, 8),
            need(2, 6, None, 8),
        ])
        .unwrap();
    assert_eq!(store.occupancy().oldest_evictable, Some(1));
    assert_eq!(store.occupancy().demanded_only, 2);
    store.assert_consistent();
    record(&mut store, u64::MAX);
    store.replace(&[need(u64::MAX, 1, None, 3)]).unwrap();
    assert_eq!(store.occupancy().demanded_only, 1);
    store.assert_consistent();
}

#[test]
fn skipped_windows_release_slots_through_refusal_replacement_and_wrap() {
    let mut store = Residency::new(16);
    for source in 0..16 {
        record(&mut store, source);
    }
    let plan = (0..12)
        .map(|i| need(i, i, Some(i + 1), i + 2))
        .collect::<Vec<_>>();
    store.replace(&plan).unwrap();
    for tick in 2..=13 {
        store.advance_to(tick);
        assert!(store.replace(&[need(tick, 1, None, 1)]).is_err());
        assert_eq!(
            store.occupancy().demanded_only,
            usize::try_from(13 - tick).unwrap()
        );
        let (w, evicted) = store.capture_with_eviction(14 + tick).unwrap();
        assert_eq!(evicted, Some(tick - 2));
        store.complete(w.buffer, true);
        store.assert_consistent();
    }
    assert!(store.next_prefetch().is_none());
    store.replace(&[need(16, 13, None, 14)]).unwrap();
    assert_eq!(store.prefetch().unwrap().source, 16);
    store.advance_to(14);
    store.assert_consistent();
}

#[test]
fn later_opening_windows_can_expire_before_the_first() {
    let mut store = Residency::new(80);
    for i in 0..10 {
        record(&mut store, i);
    }
    let plan = [
        need(0, 0, None, 2),
        need(1, 1, None, 20),
        need(2, 1, None, 3),
        need(3, 2, None, 10),
        need(4, 4, None, 5),
    ];
    store.replace(&plan).unwrap();
    for (tick, held, open) in [
        (0, 5, 1),
        (2, 4, 3),
        (3, 3, 2),
        (4, 3, 3),
        (5, 2, 2),
        (19, 1, 1),
        (20, 0, 0),
    ] {
        store.advance_to(tick);
        store.assert_consistent();
        assert_eq!(store.occupancy().demanded_only, held);
        assert_eq!(store.read_queue().best_effort, open);
    }
}

#[test]
fn unopened_tail_stays_pinned_and_group_refusal_preserves_dispatch_order() {
    let mut a = Residency::new(80);
    let mut b = Residency::new(80);
    for i in 0..80 {
        record(&mut a, i);
    }
    let mut plan = (0..50)
        .map(|i| need(i, i + 1, Some(i + 2), i + 3))
        .collect::<Vec<_>>();
    a.replace(&plan).unwrap();
    assert_eq!(a.occupancy().demanded_only, 50);
    assert!(a.prefetch().is_none());
    assert_eq!(a.backlog().upcoming, 0);
    a.advance_to(1);
    b.advance_to(1);
    assert_eq!(a.next_recorded_read(), Some(plan[0]));
    assert_eq!(a.backlog().upcoming, 1);
    // A later source opens first. A failed ordered replacement on
    // another Flow must not install its hint over this edit.
    plan[49] = need(49, 1, Some(1), 60);
    a.replace(&plan).unwrap();
    assert!(Residency::replace_pair(&mut a, &plan[..49], &mut b, &[need(0, 2, None, 2)]).is_err());
    a.assert_consistent();
    assert_eq!(a.next_recorded_read(), Some(plan[49]));
    assert_eq!(a.backlog().due, 1);
    assert_eq!(a.read_queue().hard, 2);
    a.advance_to(51);
    assert_eq!(a.next_prefetch(), Some(plan[49]));
    assert_eq!(a.backlog().overdue, 1);
    a.advance_to(60);
    assert_eq!(a.next_prefetch(), None);
}

#[test]
fn ordered_live_windows_match_shuffled_and_overlapping_subscriptions() {
    let mut sorted = Residency::new(80);
    let mut mixed = Residency::new(80);
    for flow in [&mut sorted, &mut mixed] {
        for i in 0..80 {
            record(flow, i);
        }
        flow.hold(Hold {
            start: 10,
            end: 30,
            until: 100,
        })
        .unwrap();
    }
    for tick in 1..52 {
        sorted.advance_to(tick);
        mixed.advance_to(tick);
        let plan = (tick..tick + 25)
            .map(|n| need(n, n.saturating_sub(5), Some(n), n + 1))
            .collect::<Vec<_>>();
        sorted.replace(&plan).unwrap();
        let mut shuffled = plan.clone();
        shuffled.rotate_left(7);
        shuffled.extend(plan.iter().rev().step_by(3).copied());
        shuffled.push(need(79, 0, None, tick));
        mixed.replace(&shuffled).unwrap();
        let mut bad = plan.clone();
        bad[24].window.deadline = Some(bad[24].window.expiry);
        assert_eq!(sorted.replace(&bad), Err("invalid residency window"));
        assert_eq!(sorted.occupancy(), mixed.occupancy());
        assert_eq!(sorted.backlog(), mixed.backlog());
        loop {
            let req = sorted.prefetch();
            assert_eq!(req, mixed.prefetch());
            let Some(req) = req else {
                break;
            };
            let ok = req.source % 7 != 0;
            assert_eq!(
                sorted.complete(req.buffer, ok),
                mixed.complete(req.buffer, ok)
            );
        }
        sorted.assert_consistent();
        mixed.assert_consistent();
    }
}

#[test]
fn committed_index_tracks_reordered_writes_failures_and_old_holds_at_wrap() {
    let mut store = Residency::with_buffers(32, 12, 12);
    let mut expected = std::collections::BTreeSet::new();
    let mut scratch = [0; MAX_FRAMES];
    for n in 0..32 {
        record(&mut store, n);
        expected.insert(n);
    }
    store
        .hold(Hold {
            start: 2,
            end: 7,
            until: 5000,
        })
        .unwrap();
    store.replace(&[need(9, 0, None, 5000)]).unwrap();
    let read = store.prefetch().unwrap();
    store.replace(&[]).unwrap();
    for batch in 0..100 {
        let mut writes = Vec::new();
        for n in 0..12 {
            let source = 32 + batch * 13 + n;
            let (write, evicted) = store.capture_with_eviction(source).unwrap();
            if expected.len() + writes.len() == 32 {
                let oldest = *expected
                    .iter()
                    .find(|&&s| !(2..7).contains(&s) && s != 9)
                    .unwrap();
                assert_eq!(evicted, Some(oldest));
                expected.remove(&oldest);
            } else {
                assert_eq!(evicted, None);
            }
            writes.push(write);
        }
        for write in writes.into_iter().rev() {
            let success = write.source % 7 != 0;
            store.complete(write.buffer, success);
            if success {
                expected.insert(write.source);
            }
            store.assert_consistent();
            assert_eq!(store.newest().as_ref(), expected.last());
            assert_eq!(store.stored(), expected.len());
            assert!(
                store
                    .available(0..u64::MAX, &mut scratch)
                    .flatten()
                    .eq(expected.iter().copied())
            );
            let used = store.occupancy();
            assert_eq!((used.held_only, used.io_only), (5, 1));
            assert_eq!(
                used.oldest_evictable,
                expected
                    .iter()
                    .copied()
                    .find(|&s| !(2..7).contains(&s) && s != 9)
            );
        }
    }
    store.complete(read.buffer, true);
    assert_eq!(store.occupancy().oldest_evictable, Some(9));
    store.advance_to(5000);
    assert_eq!(store.occupancy().oldest_evictable, Some(2));
}

#[test]
fn last_flow_refusal_keeps_ready_and_inflight_owners_on_all_eight_flows() {
    let mut stores: [_; 8] = std::array::from_fn(|_| {
        let mut s = Residency::new(WRITES + 2);
        record(&mut s, 0);
        record(&mut s, 1);
        s.replace(&[need(0, 0, Some(1), 5), need(1, 0, Some(2), 6)])
            .unwrap();
        let ready = s.prefetch().unwrap();
        s.complete(ready.buffer, true);
        s.prefetch().unwrap();
        s
    });
    let over = [0, 1, 2].map(|n| need(n, 0, Some(4), 7));
    let proposed = [need(1, 0, Some(3), 8)];
    let mut entries = stores.each_mut().map(|s| (s, proposed.as_slice()));
    entries[7].1 = &over;
    assert_eq!(
        Residency::replace_group(&mut entries),
        Err((7, "no room for ingest"))
    );
    for store in &stores {
        assert_eq!(store.ready(0), Some(WRITES));
        assert_eq!(store.first_unready(), Some(need(1, 0, Some(2), 6)));
        assert_eq!(store.occupancy().retired, 0);
        store.assert_consistent();
    }
    stores[7].advance_to(1);
    let mut entries = stores.each_mut().map(|s| (s, proposed.as_slice()));
    assert_eq!(
        Residency::replace_group(&mut entries),
        Err((7, "flows must share a clock"))
    );
    for store in &mut stores {
        store.advance_to(1);
        assert!(store.ready(0).is_some());
    }
    let mut entries = stores.each_mut().map(|s| (s, proposed.as_slice()));
    entries[0].1 = &[];
    Residency::replace_group(&mut entries).unwrap();
    for (index, store) in stores.iter_mut().enumerate() {
        assert_eq!(store.ready(0), None);
        assert_eq!(store.occupancy().retired, usize::from(index == 0));
        store.complete(WRITES + 1, true);
        store.advance_to(7);
        assert_eq!(store.ready(1).is_some(), index != 0);
        store.assert_consistent();
    }
}

#[test]
fn ready_prefix_stops_at_a_pending_grain_and_shrinks_on_expiry() {
    let mut s = Residency::new(12);
    for n in 10..13 {
        record(&mut s, n);
    }
    s.replace(&[
        need(10, 0, Some(1), 2),
        need(11, 0, Some(2), 3),
        need(12, 0, Some(3), 4),
    ])
    .unwrap();
    let [a, b, c] = std::array::from_fn(|_| s.prefetch().unwrap());
    s.complete(c.buffer, true);
    assert_eq!(s.ready_prefix(10..13), 0);
    s.complete(a.buffer, true);
    assert_eq!(s.ready_prefix(10..13), 1);
    s.complete(b.buffer, true);
    assert_eq!(s.ready_prefix(10..12), 2);
    assert_eq!(s.ready_prefix(10..u64::MAX), 3);
    s.advance_to(2);
    assert_eq!(s.ready_prefix(10..13), 0);
    assert_eq!(s.ready_prefix(11..13), 2);
}

#[test]
fn suffix_matches_sorted_coverage_during_sparse_writes_reads_and_wrap() {
    let mut s = Residency::new(12);
    let check = |s: &Residency| {
        let mut scratch = [0; MAX_FRAMES];
        for end in (0..40).chain([u64::MAX]) {
            let expected = s
                .available(0..end, &mut scratch)
                .find(|r| r.end == end)
                .unwrap_or(end..end);
            assert_eq!(s.recorded_suffix(end), expected);
        }
    };
    record(&mut s, 0);
    s.replace(&[need(0, 0, Some(1), 40)]).unwrap();
    let read = s.prefetch().unwrap();
    for n in (1..35).chain([u64::MAX - 1]) {
        let write = s.capture(n).unwrap();
        check(&s);
        s.complete(write.buffer, n % 7 != 0);
        check(&s);
    }
    s.complete(read.buffer, true);
    check(&s);
}

#[test]
fn cancelled_reads_block_dispatch_until_the_kernel_returns_a_buffer() {
    let mut s = Residency::new(WRITES + READS + 1);
    let old = std::array::from_fn::<_, READS, _>(|n| {
        record(&mut s, n as u64);
        need(n as u64, 0, Some(1), 3)
    });
    let replacement = need(READS as u64, 0, Some(2), 4);
    record(&mut s, replacement.source);
    s.replace(&old).unwrap();
    let reads = old.map(|_| s.prefetch().unwrap());
    assert_eq!(s.next_recorded_read(), None);
    s.replace(&[replacement]).unwrap();
    assert_eq!(s.occupancy().retired, READS);
    assert_eq!(s.occupancy().next_read_release, None);
    assert!(s.read_blocked(replacement.source));
    assert!(!s.read_blocked(old[0].source));
    assert_eq!(s.first_unready(), Some(replacement));
    assert_eq!(s.next_recorded_read(), Some(replacement));
    assert_eq!(s.next_prefetch(), None);
    assert!(s.prefetch().is_none());
    s.complete(reads[0].buffer, true);
    assert!(!s.read_blocked(replacement.source));
    assert_eq!(s.next_prefetch(), Some(replacement));
    let dispatched = s.prefetch().unwrap();
    assert_eq!(dispatched.source, replacement.source);
    assert_eq!(dispatched.buffer, reads[0].buffer);
    assert_eq!(s.next_recorded_read(), None);
    assert_eq!(s.next_prefetch(), None);
}

#[test]
fn read_queue_excludes_missing_closed_and_already_dispatched_grains() {
    let mut s = Residency::new(14);
    for n in 0..5 {
        record(&mut s, n);
    }
    let plan = [
        need(0, 0, None, 9),
        need(1, 0, Some(4), 7),
        need(1, 0, Some(2), 5),
        need(2, 0, Some(1), 6),
        need(3, 3, Some(4), 8),
        need(7, 0, Some(0), 6),
    ];
    s.replace(&plan).unwrap();
    let check = |s: &Residency, hard, best, source| {
        let q = s.read_queue();
        assert_eq!(
            (q.hard, q.best_effort, q.first.map(|r| r.source)),
            (hard, best, source)
        );
        assert_eq!(q.first, s.next_recorded_read());
    };
    check(&s, 2, 1, Some(2));
    assert_eq!(s.read_queue().due_or_overdue, 0); // Missing Grain 7 isn't queued.
    s.advance_to(1);
    assert_eq!(s.read_queue().due_or_overdue, 1);
    s.advance_to(2);
    assert_eq!(s.read_queue().due_or_overdue, 2); // Merged Grain 1 counts once.
    let first = s.prefetch().unwrap();
    assert_eq!(s.read_queue().due_or_overdue, 1);
    check(&s, 1, 1, Some(1));
    let second = s.prefetch().unwrap();
    s.complete(first.buffer, false);
    s.complete(second.buffer, true);
    check(&s, 0, 1, Some(0));
    s.advance_to(3);
    check(&s, 1, 1, Some(3));
    assert_eq!(s.read_queue().due_or_overdue, 0);
    s.advance_to(9);
    check(&s, 0, 0, None);
}

#[test]
fn scheduled_releases_follow_revisions_and_exclude_unfinished_reads() {
    let mut s = Residency::new(12);
    let mut plan = [
        need(0, 0, Some(0), 2),
        need(1, 0, Some(0), 4),
        need(2, 0, Some(0), 6),
    ];
    for n in 0..3 {
        record(&mut s, n);
    }
    s.replace(&plan).unwrap();
    let reads = plan.map(|_| s.prefetch().unwrap());
    assert_eq!(s.occupancy().next_read_release, None);
    s.complete(reads[1].buffer, false);
    s.complete(reads[2].buffer, true);
    assert_eq!(s.occupancy().next_read_release, Some((4, 1)));
    plan[1].window.expiry = 6;
    s.replace(&plan).unwrap();
    s.advance_to(2);
    assert_eq!(s.occupancy().retired, 1);
    assert_eq!(s.occupancy().next_read_release, Some((6, 2)));
    s.advance_to(6);
    assert_eq!(s.occupancy().next_read_release, None);
    assert_eq!(s.occupancy().retired, 1);
    s.complete(reads[0].buffer, true);
    assert_eq!(s.occupancy().retired, 0);
}

#[test]
fn backlog_counts_merged_grains_once_and_tracks_read_completion_and_expiry() {
    let mut s = Residency::new(12);
    record(&mut s, 4);
    s.replace(&[
        need(4, 0, Some(2), 5),
        need(4, 1, Some(3), 6),
        need(5, 0, Some(1), 3),
        need(6, 0, Some(3), 4),
        need(7, 0, None, 9),
        need(8, 5, Some(6), 7),
    ])
    .unwrap();
    let counts = |s: &Residency| {
        let b = s.backlog();
        (b.overdue, b.due, b.upcoming)
    };
    assert_eq!(counts(&s), (0, 0, 3));
    s.advance_to(2);
    let r = s.prefetch().unwrap();
    assert_eq!(counts(&s), (1, 1, 1));
    s.complete(r.buffer, true);
    assert_eq!(counts(&s), (1, 0, 1));
    s.advance_to(3);
    assert_eq!(counts(&s), (0, 1, 0));
    s.advance_to(5);
    assert_eq!(counts(&s), (0, 0, 1));
}

#[test]
fn first_unready_includes_sparse_and_failed_demand_until_ready_or_expiry() {
    let mut s = Residency::new(12);
    record(&mut s, 7);
    record(&mut s, 9);
    let current = need(9, 0, Some(1), 4);
    let future = need(9, 6, Some(6), 8);
    let absent = need(2, 0, Some(2), 5);
    s.replace(&[need(7, 0, None, 8), current, future, absent])
        .unwrap();
    assert_eq!(s.first_unready(), Some(current));
    let before = s.occupancy();
    assert_eq!(s.next_prefetch(), Some(current));
    assert_eq!(s.occupancy(), before);
    let r = s.prefetch().unwrap();
    assert_eq!(r.source, 9);
    assert_eq!(s.first_unready(), Some(current));
    s.complete(r.buffer, true);
    assert_eq!(s.first_unready(), Some(absent));
    assert_eq!(s.next_prefetch(), Some(need(7, 0, None, 8)));
    s.advance_to(3);
    assert_eq!(s.first_unready(), Some(absent));
    s.advance_to(5);
    assert_eq!(s.first_unready(), None);
    s.advance_to(6);
    let r = s.prefetch().unwrap();
    assert_eq!(r.source, 9);
    s.complete(r.buffer, false);
    assert_eq!(s.first_unready(), Some(future));
    assert_eq!(s.next_prefetch(), Some(need(7, 0, None, 8)));
    s.advance_to(8);
    assert_eq!(s.first_unready(), None);
    assert_eq!(s.next_prefetch(), None);
}

#[test]
fn eviction_history_forgets_old_entries_without_inventing_an_eviction_for_a_gap() {
    let mut s = Residency::new(5);
    assert_eq!(s.evicted_by(0), None);
    for n in (0..70).map(|n| n * 2) {
        record(&mut s, n);
    }
    assert_eq!(s.evicted_by(0), None);
    assert_eq!(s.evicted_by(2), Some(12));
    assert_eq!(s.evicted_by(127), None);
    assert_eq!(s.evicted_by(128), Some(138));
    assert_eq!(s.evicted_by(130), None);
}

#[test]
fn eviction_skips_pinned_grains_and_a_failed_replacement_leaves_a_hole() {
    let mut s = Residency::new(WRITES + 2);
    for n in 0..6 {
        record(&mut s, n);
    }
    s.hold(Hold {
        start: 0,
        end: 1,
        until: 7,
    })
    .unwrap();
    s.replace(&[need(1, 0, Some(2), 4)]).unwrap();
    let read = s.prefetch().unwrap();
    s.replace(&[]).unwrap();
    assert_eq!(s.occupancy().oldest_evictable, Some(2));
    let (w, old) = s.capture_with_eviction(6).unwrap();
    assert_eq!(old, Some(2));
    s.complete(w.buffer, false);
    assert!(!s.contains(2) && !s.contains(6));
    assert_eq!(s.occupancy().empty, 1);
    let (w, old) = s.capture_with_eviction(7).unwrap();
    assert_eq!(old, None);
    s.complete(w.buffer, true);
    assert_eq!(s.evicted(), 1);
    assert_eq!(s.evicted_by(2), Some(6));
    s.complete(read.buffer, true);
    assert_eq!(s.occupancy().oldest_evictable, Some(1));
    s.advance_to(7);
    assert_eq!(s.occupancy().oldest_evictable, Some(0));
    assert_eq!(s.capture_with_eviction(8).unwrap().1, Some(0));
}

#[test]
fn protection_follows_ownership_even_after_cancellation() {
    let mut s = Residency::new(12);
    for n in 0..4 {
        record(&mut s, n);
    }
    s.hold(Hold {
        start: 1,
        end: 3,
        until: 7,
    })
    .unwrap();
    s.replace(&[need(0, 0, Some(1), 5), need(1, 0, None, 6)])
        .unwrap();
    let read = s.prefetch().unwrap();
    let used = s.occupancy();
    assert_eq!(
        (
            used.held_only,
            used.demanded_only,
            used.held_and_demanded,
            used.evictable
        ),
        (1, 1, 1, 1)
    );
    s.replace(&[]).unwrap();
    let cancelled = s.occupancy();
    assert_eq!(
        (cancelled.held_only, cancelled.io_only, cancelled.protected),
        (2, 1, 3)
    );
    s.advance_to(7);
    assert_eq!(s.occupancy().io_only, 1);
    s.complete(read.buffer, true);
    assert_eq!(s.occupancy().evictable, 4);
}

#[test]
fn full_hold_table_keeps_duplicate_admission_and_recycles_on_exact_expiry() {
    use replay_engine::residency::MAX_HOLDS;
    let mut s = Residency::new(WRITES + 1);
    record(&mut s, 0);
    let h = |until| Hold {
        start: 0,
        end: 1,
        until,
    };
    for until in 1..=MAX_HOLDS as u64 {
        s.hold(h(until)).unwrap();
    }
    let extra = h(MAX_HOLDS as u64 + 1);
    assert_eq!(s.hold(extra), Err("hold list full"));
    s.hold(h(1)).unwrap();
    assert_eq!(s.holds().len(), MAX_HOLDS);
    assert_eq!(s.occupancy().protected, 1);
    s.advance_to(1);
    assert!(s.hold(h(1)).is_err());
    s.hold(extra).unwrap();
    assert_eq!(s.holds().len(), MAX_HOLDS);
    for n in 1..=12 {
        record(&mut s, n)
    }
    assert!(s.contains(0));
    s.advance_to(extra.until);
    assert!(s.holds().is_empty());
    assert_eq!(s.occupancy().protected, 0);
    record(&mut s, 13);
    assert!(!s.contains(0));
    s.assert_consistent();
}

#[test]
fn eviction_skips_only_complete_holds_and_respects_reads_at_their_edges() {
    let mut s = Residency::new(32);
    for n in 0..40 {
        record(&mut s, n);
    }
    // The first surviving tick is 8. Keep 8..24 across the wrap,
    // including a retired read inside and one at the exclusive end.
    s.replace(&[need(12, 0, Some(2), 5), need(24, 0, Some(3), 5)])
        .unwrap();
    let inside = s.prefetch().unwrap();
    let edge = s.prefetch().unwrap();
    assert_eq!((inside.source, edge.source), (12, 24));
    s.replace(&[need(25, 10, None, 30)]).unwrap();
    let holds = [(15, 21), (8, 17), (21, 24), (10, 13)].map(|(start, end)| Hold {
        start,
        end,
        until: 100,
    });
    for h in holds {
        s.hold(h).unwrap();
    }
    for (source, expected) in [(40, 26), (41, 27), (42, 24), (43, 8), (44, 9), (45, 13)] {
        if source == 42 {
            s.complete(edge.buffer, false);
        }
        if source == 43 {
            s.release(holds[1]).unwrap();
        }
        let oldest = s.occupancy().oldest_evictable;
        let (w, evicted) = s.capture_with_eviction(source).unwrap();
        assert_eq!(evicted, Some(expected));
        assert_eq!(evicted, oldest);
        s.complete(w.buffer, true);
        s.assert_consistent();
    }
    s.complete(inside.buffer, true);
    s.advance_to(100);
    assert_eq!(s.occupancy().oldest_evictable, Some(10));
    s.assert_consistent();
}

#[test]
fn held_union_counts_each_source_once_across_separate_windows_and_missing_demand() {
    let mut s = Residency::new(16);
    for source in 0..16 {
        record(&mut s, source);
    }
    // Twelve available cells after the write reserve. The unsorted holds
    // cover ten distinct sources: [0,8) and [10,12).
    let holds = [(6, 8), (10, 12), (1, 3), (0, 4), (2, 6)].map(|(start, end)| Hold {
        start,
        end,
        until: if start == 10 { 10 } else { 100 },
    });
    for h in holds {
        s.hold(h).unwrap();
    }
    let mut plan = vec![
        need(7, 12, None, 15),
        need(7, 20, None, 35),
        need(11, 12, None, 35),
        need(12, 12, None, 35),
        need(500, 12, None, 35),
    ];
    s.replace(&plan).unwrap();
    s.assert_consistent();
    assert_eq!(s.holds(), holds);
    plan.push(need(501, 12, None, 35));
    assert_eq!(s.replace(&plan), Err("no room for ingest"));
    s.assert_consistent();
    // At expiry source 11 remains demanded while 10 becomes available.
    s.advance_to(10);
    s.replace(&plan).unwrap();
    s.assert_consistent();
    plan.push(need(10, 12, None, 35));
    assert!(s.replace(&plan).is_err());
    s.release(holds[2]).unwrap();
    assert!(s.replace(&plan).is_err());
    s.trim_hold(None, holds[3], 1..4).unwrap();
    s.replace(&plan).unwrap();
    s.assert_consistent();
}

#[test]
fn held_union_matches_independent_tick_sets_for_all_demand_subsets() {
    use std::collections::BTreeSet;
    let mut s = Residency::new(14);
    for i in 0..14 {
        record(&mut s, i);
    }
    let mut held = BTreeSet::new();
    for (start, end) in [(8, 10), (1, 4), (3, 6), (0, 1), (2, 5)] {
        s.hold(Hold {
            start,
            end,
            until: 100,
        })
        .unwrap();
        held.extend(start..end);
        for bits in 0u32..1024 {
            let mut expected = held.clone();
            let mut plan = Vec::new();
            for (j, source) in [0, 1, 3, 4, 5, 6, 8, 9, 10, 999].into_iter().enumerate() {
                if bits & (1 << j) != 0 {
                    expected.insert(source);
                    plan.push(need(source, 10, None, 20));
                    if j % 2 == 1 {
                        plan.push(need(source, 30, None, 35));
                    }
                }
            }
            plan.reverse();
            assert_eq!(s.replace(&plan).is_ok(), expected.len() <= 14 - WRITES);
            s.assert_consistent();
        }
        s.replace(&[]).unwrap();
    }
}

#[test]
fn overlapping_holds_protect_without_reads_and_release_independently() {
    let mut s = Residency::new(8);
    for i in 0..8 {
        record(&mut s, i)
    }
    let first = Hold {
        start: 0,
        end: 3,
        until: 10,
    };
    let second = Hold {
        start: 2,
        end: 4,
        until: 20,
    };
    s.hold(first).unwrap();
    s.hold(first).unwrap();
    s.hold(second).unwrap();
    assert_eq!(s.holds(), [first, second]);
    assert!(s.hold(Hold { end: 5, ..second }).is_err());
    assert!(
        s.hold(Hold {
            start: 7,
            end: 9,
            ..second
        })
        .is_err()
    );
    assert!(s.prefetch().is_none());
    assert!(s.replace(&[need(100, 0, None, 30)]).is_err());
    s.replace(&[need(1, 0, None, 30)]).unwrap();
    let read = s.prefetch().unwrap();
    for i in 8..20 {
        record(&mut s, i)
    }
    assert!(s.recorded(0..4));
    s.advance_to(10);
    assert_eq!(s.holds(), [second]);
    record(&mut s, 20);
    assert!(!s.contains(0));
    assert!(s.recorded(1..4));
    assert!(s.release(first).is_err());
    s.release(second).unwrap();
    s.complete(read.buffer, true);
    record(&mut s, 21);
    assert!(!s.contains(2));
    assert!(s.ready(1).is_some());
}

#[test]
fn availability_observes_only_committed_grains_across_wrap_and_gaps() {
    let mut store = Residency::new(6);
    let mut scratch = [0; MAX_FRAMES];
    let pending = store.capture(0).unwrap();
    record(&mut store, 1);
    let failed = store.capture(2).unwrap();
    record(&mut store, 3);
    store.complete(failed.buffer, false);
    record(&mut store, 4);
    store.replace(&[need(1, 0, None, 20)]).unwrap();
    let reading = store.prefetch().unwrap();
    assert!(store.available(0..9, &mut scratch).eq([1..2, 3..5]));
    store.complete(pending.buffer, true);
    assert!(store.available(0..4, &mut scratch).eq([0..2, 3..4]));
    for tick in 5..10 {
        record(&mut store, tick)
    }
    assert!(store.available(0..10, &mut scratch).eq([1..2, 5..10]));
    store.complete(reading.buffer, true);
    record(&mut store, u64::MAX - 1);
    assert!(
        store
            .available(7..u64::MAX, &mut scratch)
            .eq([7..10, u64::MAX - 1..u64::MAX])
    );
    assert!(store.available(2..6, &mut scratch).next().is_none());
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
    use replay_engine::residency::Delivery;
    let mut store = Residency::new(WRITES + 2);
    assert_eq!(store.delivery(0), Delivery::Missing);
    let w = store.capture(0).unwrap();
    assert_eq!(store.delivery(0), Delivery::Writing);
    store.complete(w.buffer, true);
    assert_eq!(store.delivery(0), Delivery::Recorded);
    record(&mut store, 1);
    let plan = [need(0, 0, None, 5), need(1, 0, None, 5)];
    store.replace(&plan).unwrap();
    let pending = store.prefetch().unwrap();
    let ready = store.prefetch().unwrap();
    store.complete(ready.buffer, true);
    assert_eq!(store.delivery(0), Delivery::Reading);
    assert_eq!(store.delivery(1), Delivery::Ready);
    store.replace(&[]).unwrap();
    assert_eq!(store.delivery(0), Delivery::Retiring);
    assert_eq!(store.delivery(1), Delivery::Recorded);
    let pressure = store.occupancy();
    assert_eq!(
        (pressure.retired, pressure.protected, pressure.evictable),
        (1, 1, 1)
    );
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
    let retry = store.prefetch().unwrap();
    assert_eq!(retry.source, 0);
    store.complete(retry.buffer, false);
    assert_eq!(store.delivery(0), Delivery::Failed);
    assert_eq!(store.occupancy().failed, 1);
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
