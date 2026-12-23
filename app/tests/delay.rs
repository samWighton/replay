use replay_app::schedule::{Bus, Clip, Cut, MAX_CLIPS, Output, Schedule, Speed, Switcher};
use replay_engine::residency::READS;

#[test]
fn exact_mark_rechecks_stale_common_ranges_without_losing_existing_protection() {
    use replay_engine::residency::Hold;
    let mut pair = [Schedule::dual(8), Schedule::dual(8)];
    for s in &mut pair {
        for source in 0..8 {
            let w = s.storage.capture(source).unwrap();
            s.storage.complete(w.buffer, true);
            s.advance();
        }
    }
    let stale = Hold {
        start: 0,
        end: 2,
        until: 12,
    };
    let w = pair[1].storage.capture(8).unwrap();
    pair[1].storage.complete(w.buffer, true);
    assert!(Schedule::mark_range(&mut pair, stale).is_err());
    assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
    pair[0].hold(stale).unwrap();
    assert!(Schedule::mark_range(&mut pair, stale).is_err());
    assert_eq!(pair[0].storage.holds(), &[stale]);
    let older = Hold {
        start: 1,
        end: 4,
        until: 10,
    };
    for _ in 0..2 {
        assert_eq!(Schedule::mark_range(&mut pair, older), Ok(older));
    }
    for s in &mut pair {
        assert_eq!(s.storage.holds().last(), Some(&older));
        s.advance();
        s.advance();
        assert!(!s.storage.holds().contains(&older));
    }
    assert!(Schedule::mark_range(&mut pair, older).is_err());
    assert_eq!(pair[0].storage.holds(), &[stale]);
}

#[test]
fn cancelled_reads_do_not_give_away_the_write_reserve() {
    use replay_engine::residency::Hold;
    let mut s = Schedule::new(8);
    for tick in 0..8 {
        let w = s.storage.capture(tick).unwrap();
        s.storage.complete(w.buffer, true);
    }
    let clip = Clip {
        at: 0,
        start: 0,
        end: 4,
        speed: Speed::Normal,
    };
    s.book(clip).unwrap();
    let pending: [_; 4] = std::array::from_fn(|_| s.storage.prefetch().unwrap());
    s.cancel(Bus::Programme, 0).unwrap();
    let h = Hold {
        start: 4,
        end: 8,
        until: 50,
    };
    assert_eq!(s.additional_frames(), 0);
    assert!(s.hold(h).is_err());
    assert!(
        s.book(Clip {
            start: 4,
            end: 8,
            ..clip
        })
        .is_err()
    );
    s.book(clip).unwrap();
    s.cancel(Bus::Programme, 0).unwrap();
    for r in pending.into_iter().rev() {
        s.storage.complete(r.buffer, true);
    }
    assert_eq!(s.additional_frames(), 4);
    s.hold(h).unwrap();
    for n in 8..12 {
        assert!(s.storage.capture(n).is_some())
    }
    s.storage.assert_consistent();
}

#[test]
fn feed_budget_reuses_held_and_booked_pictures_and_matches_actual_admission() {
    use replay_engine::residency::Hold;
    let mut pair = [0, 1].map(|_| Schedule::delayed(15, 4).unwrap());
    for s in &mut pair {
        for n in 0..12 {
            let w = s.storage.capture(n).unwrap();
            s.storage.complete(w.buffer, true);
            s.advance();
        }
    }
    let a = &mut pair[0];
    a.hold(Hold {
        start: 0,
        end: 2,
        until: 60,
    })
    .unwrap();
    a.hold(Hold {
        start: 6,
        end: 8,
        until: 60,
    })
    .unwrap();
    a.book_on(
        Bus::Programme,
        Clip {
            start: 5,
            end: 7,
            at: 18,
            speed: Speed::Normal,
        },
    )
    .unwrap();
    let run = a.storage.recorded_suffix(8);
    assert_eq!(run, 0..8);
    assert_eq!(a.additional_frames(), 2);
    let before = a.storage.occupancy();
    assert_eq!(a.protectable_suffix(run.clone()), 5);
    assert_eq!(a.storage.occupancy(), before);
    assert_eq!(pair[1].protectable_suffix(run), 7);
    let occupied = pair.each_ref().map(|s| s.storage.occupancy());
    assert_eq!(
        Schedule::double_feed(&mut pair, Bus::Preview, [1, 0], 6, Speed::Half),
        Err("insufficient delayed-playout capacity")
    );
    assert_eq!(pair.each_ref().map(|s| s.storage.occupancy()), occupied);
    assert!(
        pair.iter()
            .all(|s| s.timeline(Bus::Preview).next().is_none())
    );
    assert_eq!(
        Schedule::instant_feed(&mut pair, Bus::Preview, 0, 6, Speed::Half),
        Err("insufficient delayed-playout capacity")
    );
    let clip = Schedule::instant_feed(&mut pair, Bus::Preview, 0, 5, Speed::Half).unwrap();
    assert_eq!(clip.start..clip.end, 3..8);
    assert_eq!(pair[0].additional_frames(), 0);
    assert_eq!(pair[0].protectable_suffix(0..8), 5);
}

#[test]
fn expired_delayed_reads_do_not_stop_clock_or_steal_more_headroom() {
    let mut s = Schedule::delayed(8, 4).unwrap();
    for tick in 0..4 {
        s.advance();
        let w = s.storage.capture(tick).unwrap();
        s.storage.complete(w.buffer, true);
    }
    let r = s.storage.prefetch().unwrap();
    assert_eq!(r.source, 0);
    s.advance();
    assert_eq!(s.storage.occupancy().retired, 1);
    assert_eq!(s.protectable_suffix(0..1), 0);
    assert_eq!(s.additional_frames(), 0);
    let w = s.storage.capture(4).unwrap();
    s.storage.complete(w.buffer, true);
    assert_eq!(
        Schedule::clear(std::slice::from_mut(&mut s), Bus::Programme)
            .unwrap()
            .count(),
        0
    );
    s.storage.complete(r.buffer, true);
    s.storage.assert_consistent();
    assert_eq!(s.storage.occupancy().protected, 4);
}

#[test]
fn late_offset_read_retires_without_blocking_the_next_publication() {
    // No spare protection: the new publication is the only reservation
    // allowed while the expired read still owns its disk slot.
    let mut s = Schedule::external(8, true, 454, 4, 2, 450, 451).unwrap();
    for tick in 0..454_u64 {
        s.advance();
        if let Some(source) = tick.checked_sub(451) {
            let w = s.storage.capture(source).unwrap();
            s.storage.complete(w.buffer, true);
        }
    }
    let r = s.storage.prefetch().unwrap();
    assert_eq!(r.source, 0);
    s.advance();
    assert_eq!(s.storage.occupancy().retired, 1);
    assert_eq!(s.additional_frames(), 0);
    let w = s.storage.capture(3).unwrap();
    s.storage.complete(w.buffer, true);
    s.storage.complete(r.buffer, true);
    // Sources 1–3 are resident; 4 is reserved but not sampled until 455.
    assert_eq!(s.storage.occupancy().protected, 3);
    assert_eq!(s.additional_frames(), 0);
    assert_eq!(s.storage.prefetch().unwrap().source, 1);
    s.storage.assert_consistent();
}

#[test]
fn trim_full_mark_tables_frees_only_footage_not_needed_by_existing_bookings() {
    use replay_engine::residency::{Hold, MAX_HOLDS};
    let mut pair = [Schedule::dual(12), Schedule::dual(12)];
    for s in &mut pair {
        for tick in 0..8 {
            let w = s.storage.capture(tick).unwrap();
            s.storage.complete(w.buffer, true);
            s.advance();
        }
    }
    let old = Schedule::mark(&mut pair, 8, 50).unwrap();
    let new = Hold {
        start: 2,
        end: 6,
        ..old
    };
    pair[1].hold(new).unwrap();
    for bad in [2..6, 0..8, 1..9, 3..3] {
        assert!(Schedule::trim_mark(&mut pair, old, bad).is_err());
        assert_eq!(pair[0].storage.holds(), [old]);
        assert_eq!(pair[1].storage.holds(), [old, new]);
    }
    pair[1].storage.release(new).unwrap();
    for s in &mut pair {
        for i in 1..MAX_HOLDS {
            s.hold(Hold {
                until: 60 + i as u64,
                ..new
            })
            .unwrap();
        }
        assert_eq!(s.additional_frames(), 0);
    }
    let shot = Schedule::recall(&mut pair, Bus::Preview, 0, old, Speed::Normal).unwrap();
    assert_eq!(Schedule::trim_mark(&mut pair, old, 2..6), Ok(new));
    assert!(Schedule::trim_mark(&mut pair, old, 1..7).is_err());
    assert!(Schedule::recall(&mut pair, Bus::Programme, 1, old, Speed::Normal).is_err());
    assert_eq!(pair[0].additional_frames(), 0);
    assert_eq!(pair[1].additional_frames(), 4);
    assert!(pair[0].timeline(Bus::Preview).eq([shot]));
    let replay = Schedule::recall(&mut pair, Bus::Programme, 1, new, Speed::Half).unwrap();
    assert_eq!((replay.start, replay.end), (2, 6));
    for s in &pair {
        assert_eq!(s.storage.holds().len(), MAX_HOLDS);
        s.storage.assert_consistent();
    }
}

#[test]
fn renew_full_mark_tables_rejects_collisions_and_stale_releases_atomically() {
    use replay_engine::residency::{Hold, MAX_HOLDS};
    let mut pair = [Schedule::dual(12), Schedule::dual(12)];
    for s in &mut pair {
        let w = s.storage.capture(0).unwrap();
        s.storage.complete(w.buffer, true);
        s.advance();
    }
    let original = Schedule::mark(&mut pair, 1, 4).unwrap();
    for (camera, s) in pair.iter_mut().enumerate() {
        for i in 1..MAX_HOLDS {
            s.hold(Hold {
                until: 10 + (camera * MAX_HOLDS + i) as u64,
                ..original
            })
            .unwrap();
        }
    }
    let collision = pair[1].storage.holds()[1].until;
    for invalid in [0, original.until, collision] {
        assert!(Schedule::revise_mark(&mut pair, original, Some(invalid)).is_err());
        assert!(pair.iter().all(|s| s.storage.holds().contains(&original)));
    }
    let extended = Hold {
        until: 100,
        ..original
    };
    Schedule::revise_mark(&mut pair, original, Some(extended.until)).unwrap();
    assert!(Schedule::revise_mark(&mut pair, original, None).is_err());
    for s in &mut pair {
        assert_eq!(s.storage.holds().len(), MAX_HOLDS);
        for _ in 1..99 {
            s.advance()
        }
        assert_eq!(s.storage.holds(), [extended]);
        assert_eq!(s.storage.occupancy().protected, 1);
    }
    pair[1].storage.release(extended).unwrap();
    assert!(Schedule::revise_mark(&mut pair, extended, None).is_err());
    assert_eq!(pair[0].storage.holds(), [extended]);
    pair[1].hold(extended).unwrap();
    Schedule::revise_mark(&mut pair, extended, None).unwrap();
    for s in &pair {
        assert_eq!(s.storage.occupancy().evictable, 1);
        s.storage.assert_consistent();
    }
}

#[test]
fn recent_edits_allow_configured_lag_but_reject_a_stalled_producer() {
    let mut pair = [0, 1].map(|_| Schedule::dual(16).with_capture_lag(6));
    for tick in 0u64..16 {
        for s in &mut pair {
            s.advance();
            if let Some(source) = tick.checked_sub(6) {
                let w = s.storage.capture(source).unwrap();
                s.storage.complete(w.buffer, true);
            }
        }
    }
    let h = Schedule::mark(&mut pair, 4, 20).unwrap();
    assert_eq!((h.start, h.end, h.until), (6, 10, 36));
    let c = Schedule::instant(&mut pair, Bus::Programme, 0, 4, Speed::Normal).unwrap();
    assert_eq!((c.start, c.end, c.at), (6, 10, 19));
    for _ in 0..5 {
        for s in &mut pair {
            s.advance()
        }
    }
    assert!(Schedule::mark(&mut pair, 2, 20).is_err());
    assert!(Schedule::instant(&mut pair, Bus::Preview, 1, 2, Speed::Normal).is_err());
}

#[test]
fn instant_uses_latest_complete_picture_and_rejects_gaps_or_conflicts() {
    let mut pair = [Schedule::dual(16), Schedule::dual(16)];
    for tick in 0..10 {
        for s in &mut pair {
            s.advance();
            let w = s.storage.capture(tick).unwrap();
            if tick < 9 {
                s.storage.complete(w.buffer, tick != 4);
            }
        }
    }
    for frames in [0, 5, 11, u64::MAX] {
        assert!(Schedule::instant(&mut pair, Bus::Programme, 0, frames, Speed::Normal).is_err());
    }
    let clip = Schedule::instant(&mut pair, Bus::Programme, 1, 4, Speed::Quarter).unwrap();
    assert_eq!(
        (clip.start, clip.end, clip.at, clip.finish()),
        (5, 9, 13, Some(29))
    );
    assert!(Schedule::instant(&mut pair, Bus::Programme, 0, 3, Speed::Half).is_err());
    assert!(pair[0].timeline(Bus::Programme).next().is_none());
    assert!(Schedule::instant(&mut pair, Bus::Preview, 0, 3, Speed::Half).is_ok());
}

#[test]
fn recall_rechecks_both_angles_and_outlives_the_mark() {
    let mut pair = [Schedule::dual(16), Schedule::dual(16)];
    for tick in 0..8 {
        for s in &mut pair {
            s.advance();
            let w = s.storage.capture(tick).unwrap();
            s.storage.complete(w.buffer, true);
        }
    }
    let mark = Schedule::mark(&mut pair, 4, 2).unwrap();
    pair[0].storage.release(mark).unwrap();
    let bus = Bus::Preview;
    assert!(Schedule::recall(&mut pair, bus, 1, mark, Speed::Half).is_err());
    assert!(pair[1].timeline(bus).next().is_none());
    pair[0].hold(mark).unwrap();
    let clip = Schedule::recall(&mut pair, bus, 1, mark, Speed::Half).unwrap();
    assert_eq!(
        (clip.start, clip.end, clip.at, clip.finish()),
        (4, 8, 11, Some(19))
    );
    assert!(Schedule::recall(&mut pair, bus, 0, mark, Speed::Normal).is_err());
    assert!(pair.iter().all(|s| s.storage.holds() == [mark]));
    for _ in 0..3 {
        for s in &mut pair {
            s.advance();
        }
    }
    assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
    assert!(Schedule::recall(&mut pair, Bus::Programme, 1, mark, Speed::Normal).is_err());
    assert_eq!(pair[1].timeline(bus).next(), Some(clip));
    let read = pair[1].storage.prefetch().unwrap();
    pair[1].storage.complete(read.buffer, true);
    assert!(matches!(
        pair[1].on(bus),
        replay_app::schedule::Output::Frame { source: 4, .. }
    ));
}

#[test]
fn instant_feed_uses_only_the_requested_angle_and_never_slides_past_gaps() {
    let mut pair = [0, 1].map(|_| Schedule::delayed(32, 8).unwrap().with_capture_lag(3));
    let book = |pair: &mut [Schedule; 2], camera| {
        Schedule::instant_feed(pair, Bus::Preview, camera, 4, Speed::Half)
    };
    assert!(book(&mut pair, 0).is_err());
    for tick in 0..20u64 {
        for (camera, s) in pair.iter_mut().enumerate() {
            s.advance();
            if let Some(source) = tick.checked_sub(3) {
                let write = s.storage.capture(source).unwrap();
                s.storage
                    .complete(write.buffer, !(camera == 0 && source == 9));
            }
        }
    }
    assert!(book(&mut pair, 0).is_err());
    assert!(Schedule::double_feed(&mut pair, Bus::Preview, [1, 0], 4, Speed::Half).is_err());
    let clip = book(&mut pair, 1).unwrap();
    assert_eq!(
        (clip.start, clip.end, clip.at, clip.finish()),
        (8, 12, 23, Some(31))
    );
    assert!(book(&mut pair, 1).is_err());
    assert!(pair[0].timeline(Bus::Preview).next().is_none());
    assert!(pair[1].timeline(Bus::Preview).eq([clip]));
    assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
    let live = Schedule::instant(&mut pair, Bus::Programme, 1, 4, Speed::Normal).unwrap();
    assert_eq!((live.start, live.end), (13, 17));
}

#[test]
fn feed_mark_ends_after_last_elapsed_feed_tick_even_under_an_insert() {
    let mut pair = [0, 1].map(|_| Schedule::delayed(32, 6).unwrap().with_capture_lag(2));
    assert!(Schedule::mark_feed(&mut pair, 1, 40).is_err());
    assert!(Schedule::mark_feed(&mut [Schedule::dual(32), Schedule::dual(32)], 1, 40).is_err());
    for tick in 0..16u64 {
        if tick == 10 {
            pair[0].book(Clip::freeze(1, 10, 10).unwrap()).unwrap();
        }
        for (camera, s) in pair.iter_mut().enumerate() {
            s.advance();
            if let Some(source) = tick.checked_sub(2) {
                let write = s.storage.capture(source).unwrap();
                s.storage
                    .complete(write.buffer, !(camera == 1 && source == 5));
            }
        }
    }
    assert!(Schedule::mark_feed(&mut pair, 5, 40).is_err());
    assert!(Schedule::mark_feed(&mut pair, 4, u64::MAX).is_err());
    assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
    let h = Schedule::mark_feed(&mut pair, 4, 40).unwrap();
    assert_eq!((h.start, h.end, h.until), (6, 10, 56));
    assert!(pair.iter().all(|s| s.storage.holds() == [h]));
    assert_eq!(Schedule::mark(&mut pair, 4, 40).unwrap().end, 14);
    let clip = Schedule::recall(&mut pair, Bus::Preview, 1, h, Speed::Half).unwrap();
    assert_eq!((clip.start, clip.end, clip.at), (6, 10, 19));
}

#[test]
fn mark_uses_common_completed_edge_and_rolls_back_only_new_holds() {
    let mut pair = [Schedule::dual(12), Schedule::dual(12)];
    for tick in 0..10 {
        for (i, s) in pair.iter_mut().enumerate() {
            s.advance();
            if i == 1 && tick == 9 {
                continue;
            }
            let write = s.storage.capture(tick).unwrap();
            s.storage.complete(write.buffer, !(i == 1 && tick == 4));
        }
    }
    assert!(Schedule::mark(&mut pair, 5, 50).is_err());
    assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
    let h = Schedule::mark(&mut pair, 4, 50).unwrap();
    assert_eq!((h.start, h.end, h.until), (5, 9, 60));
    assert!(pair.iter().all(|s| s.storage.holds() == [h]));
    let old = replay_engine::residency::Hold { start: 4, ..h };
    pair[0].hold(old).unwrap();
    assert!(Schedule::mark(&mut pair, 5, 50).is_err());
    assert_eq!(pair[0].storage.holds(), [h, old]);
    assert!(Schedule::mark(&mut pair, 1, u64::MAX).is_err());
    for s in &mut pair {
        for _ in 0..4 {
            s.advance()
        }
    }
    assert!(Schedule::mark(&mut pair, 1, 10).is_err());
}

#[test]
fn delayed_hold_reserves_future_space_but_shares_with_both_inserts() {
    use replay_engine::residency::Hold;
    let mut s = Schedule::delayed(12, 4).unwrap();
    for tick in 0..5 {
        s.advance();
        let write = s.storage.capture(tick).unwrap();
        s.storage.complete(write.buffer, true);
    }
    let h = Hold {
        start: 0,
        end: 4,
        until: 40,
    };
    assert!(s.hold(Hold { end: 5, ..h }).is_err());
    assert!(s.storage.holds().is_empty());
    s.hold(h).unwrap();
    assert_eq!(s.additional_frames(), 0);
    for bus in Bus::ALL {
        s.book_on(
            bus,
            Clip {
                start: 0,
                end: 4,
                at: 50,
                speed: Speed::Normal,
            },
        )
        .unwrap();
    }
    for tick in 5..54 {
        assert!(s.storage.contains(3));
        s.advance();
        let write = s.storage.capture(tick).unwrap();
        s.storage.complete(write.buffer, true);
    }
    assert!(s.storage.holds().is_empty());
    assert!(!s.storage.contains(0));
    assert_eq!(s.additional_frames(), 4);
}

#[test]
fn delayed_and_two_distinct_inserts_fit_the_delivery_pool() {
    for feed in 2..=6 {
        check_delivery_pool(feed);
    }
}

fn check_delivery_pool(feed: usize) {
    let mut s = Schedule::configured(64, true, 12, 12, feed).unwrap();
    for tick in 0..40 {
        s.advance();
        let write = s.storage.capture(tick).unwrap();
        s.storage.complete(write.buffer, true);
    }
    let clip = Clip {
        start: 0,
        end: 10,
        at: 40,
        speed: Speed::Normal,
    };
    s.book(clip).unwrap();
    // Fill every eligible slot before adding a next-tick preview insert.
    for _ in 0..s.storage.read_capacity() {
        let Some(read) = s.storage.prefetch() else {
            break;
        };
        s.storage.complete(read.buffer, true);
    }
    s.book_on(
        Bus::Preview,
        Clip {
            start: 10,
            end: 20,
            ..clip
        },
    )
    .unwrap();
    for tick in 40..50 {
        for _ in 0..s.storage.read_capacity() {
            let Some(read) = s.storage.prefetch() else {
                break;
            };
            s.storage.complete(read.buffer, true);
        }
        for source in [tick - 40, tick - 30, tick - 12] {
            assert!(s.storage.ready(source).is_some());
            if tick < 49 {
                assert!(s.storage.ready(source + 1).is_some());
            }
        }
        for offset in 0..feed as u64 {
            assert!(s.storage.ready(tick - 12 + offset).is_some());
        }
        if tick == 40 {
            assert_eq!(s.storage.occupancy().ready, feed + 6);
        }
        s.advance();
        let write = s.storage.capture(tick).unwrap();
        s.storage.complete(write.buffer, true);
    }
}

#[test]
fn scheduled_take_snapshots_pending_routes_and_rejects_partial_edits() {
    let mut switch = Switcher::new(5);
    let p = Bus::Programme;
    let v = Bus::Preview;
    let before = Cut { at: 10, camera: 1 };
    let after = Cut { at: 30, camera: 0 };
    switch.cut(p, before, 5).unwrap();
    switch.cut(v, Cut { at: 12, camera: 0 }, 5).unwrap();
    switch.cut(v, after, 5).unwrap();
    assert!(switch.take_at(4, 5).is_err());
    assert!(switch.take_at(30, 5).is_err());
    assert!(switch.cuts(p).eq([before]));
    switch.take_at(20, 5).unwrap();
    switch.revise(p, before, None, 5).unwrap();
    assert!(switch.cuts(p).eq([Cut { at: 20, camera: 0 }]));
    assert!(
        switch
            .cuts(v)
            .eq([Cut { at: 12, camera: 0 }, Cut { at: 20, camera: 1 }, after,])
    );
    let pair = [
        Schedule::delayed(32, 5).unwrap(),
        Schedule::delayed(32, 5).unwrap(),
    ];
    for (tick, camera) in [(19, 0), (20, 1), (29, 1), (30, 0)] {
        let d = switch.decision(&pair, v, tick).unwrap();
        assert_eq!((d.camera, d.source), (camera, tick - 5));
    }
}

#[test]
fn paired_take_revisions_require_both_selections_and_preserve_snapshot() {
    let mut switch = Switcher::new(5);
    let p = Bus::Programme;
    let v = Bus::Preview;
    switch.take_at(20, 10).unwrap();
    let later = Cut { at: 25, camera: 0 };
    switch.cut(v, later, 10).unwrap();
    let original = [1, 0];
    for (expected, new) in [([1, 1], None), (original, Some(25)), (original, Some(9))] {
        assert!(switch.revise_take(expected, 20, new, 10).is_err());
        assert!(switch.cuts(p).eq([Cut { at: 20, camera: 1 }]));
        assert!(switch.cuts(v).eq([Cut { at: 20, camera: 0 }, later]));
    }
    switch.revise_take(original, 20, Some(30), 10).unwrap();
    assert!(switch.cuts(p).eq([Cut { at: 30, camera: 1 }]));
    assert!(switch.cuts(v).eq([later, Cut { at: 30, camera: 0 }]));
    assert!(switch.revise_take(original, 20, None, 10).is_err());
    switch.revise_take(original, 30, None, 10).unwrap();
    assert!(switch.cuts(p).next().is_none());
    assert!(switch.cuts(v).eq([later]));
}

#[test]
fn take_and_retime_preserve_queues_when_rejected() {
    let mut switch = Switcher::new(5);
    for i in 1..=MAX_CLIPS {
        switch
            .cut(
                Bus::Preview,
                Cut {
                    at: i as u64,
                    camera: 0,
                },
                0,
            )
            .unwrap();
    }
    let first = Cut { at: 1, camera: 0 };
    let original = switch.cuts(Bus::Preview).collect::<Vec<_>>();
    assert_eq!(switch.take(0), Err("cut queue full"));
    assert!(switch.cuts(Bus::Programme).next().is_none());
    assert!(switch.revise(Bus::Preview, first, Some(2), 0).is_err());
    assert!(
        switch
            .revise(Bus::Preview, Cut { camera: 1, ..first }, None, 0)
            .is_err()
    );
    assert!(switch.cuts(Bus::Preview).eq(original));
    switch.revise(Bus::Preview, first, Some(25), 0).unwrap();
    assert_eq!(switch.cuts(Bus::Preview).last().unwrap().at, 25);
    switch
        .revise(Bus::Preview, Cut { at: 25, ..first }, None, 0)
        .unwrap();
    switch.take(0).unwrap();
    assert_eq!(
        switch.cuts(Bus::Programme).next(),
        Some(Cut { at: 0, camera: 1 })
    );
    assert_eq!(
        switch.cuts(Bus::Preview).next(),
        Some(Cut { at: 0, camera: 0 })
    );
    assert!(switch.take(0).is_err());
}

#[test]
fn full_cut_queue_accepts_revisions_without_disturbing_other_ticks() {
    let mut switch = Switcher::new(4);
    for i in (0..MAX_CLIPS).rev() {
        switch
            .cut(
                Bus::Programme,
                Cut {
                    at: i as u64,
                    camera: 0,
                },
                0,
            )
            .unwrap();
    }
    assert!(
        switch
            .cut(Bus::Programme, Cut { at: 100, camera: 1 }, 0)
            .is_err()
    );
    switch
        .cut(Bus::Programme, Cut { at: 3, camera: 1 }, 0)
        .unwrap();
    assert!(
        switch
            .cut(Bus::Preview, Cut { at: 4, camera: 0 }, 5)
            .is_err()
    );
    let mut pair = [
        Schedule::delayed(8, 4).unwrap(),
        Schedule::delayed(8, 4).unwrap(),
    ];
    for tick in 0..MAX_CLIPS {
        let (camera, _) = switch.select(&pair, Bus::Programme);
        assert_eq!(camera, usize::from(tick == 3));
        for s in &mut pair {
            s.advance()
        }
    }
    assert_eq!(switch.cuts(Bus::Programme).count(), 0);
}

#[test]
fn offset_reserves_only_the_published_feed_and_keeps_a_mark_across_wraps() {
    use replay_engine::residency::Hold;
    assert!(Schedule::external(61, true, 1500, 12, 6, 1450, 1451).is_err());
    assert!(Schedule::external(64, true, 1500, 12, 6, 1450, 1450).is_err());
    let mut pair = [(); 2].map(|_| Schedule::external(64, true, 1500, 12, 6, 1450, 1451).unwrap());
    let mut switch = Switcher::new(1500);
    for tick in 0..1800u64 {
        for s in &mut pair {
            while let Some(req) = s.storage.prefetch() {
                assert!(req.source + 1451 < tick);
                s.storage.complete(req.buffer, true);
            }
        }
        for bus in [Bus::Programme, Bus::Preview] {
            match switch.select(&pair, bus).1 {
                Output::Black => assert!(tick < 1500),
                Output::Frame { source, .. } => assert_eq!(source + 1500, tick),
                Output::Miss { source } => panic!("missed {source} at {tick}"),
            }
        }
        if tick == 1502 {
            assert_eq!(Schedule::feed_end(&pair), Ok(2));
            assert_eq!(pair[0].additional_frames(), 2);
            Schedule::mark_feed(&mut pair, 2, 500).unwrap();
        }
        if tick == 1503 {
            assert_eq!(pair[0].additional_frames(), 0);
            assert!(
                Schedule::mark_range(
                    &mut pair,
                    Hold {
                        start: 2,
                        end: 3,
                        until: 2000
                    }
                )
                .is_err()
            );
        }
        for s in &mut pair {
            s.advance();
            if let Some(source) = tick.checked_sub(1451) {
                let request = s.storage.capture(source).unwrap();
                s.storage.complete(request.buffer, true);
            }
            if tick > 1502 {
                assert!(s.storage.recorded(0..2));
            }
            s.storage.assert_consistent();
        }
    }
}

#[test]
fn delayed_feed_can_absorb_two_tick_read_latency_after_ring_wrap() {
    for feed in [2, 3, 6] {
        let mut pair = [(); 2].map(|_| Schedule::configured(32, true, 12, 12, feed).unwrap());
        let mut switch = Switcher::new(12);
        let mut pending = [Vec::new(), Vec::new()];
        let mut missed = Vec::new();
        for tick in 0..90u64 {
            for (camera, s) in pair.iter_mut().enumerate() {
                for (slot, _) in pending[camera].extract_if(.., |&mut (_, due)| due == tick) {
                    s.storage.complete(slot, true);
                }
                while let Some(request) = s.storage.prefetch() {
                    if (50..53).contains(&request.source) {
                        pending[camera].push((request.buffer, tick + 2));
                    } else {
                        s.storage.complete(request.buffer, true);
                    }
                }
            }
            let (_, out) = switch.select(&pair, Bus::Programme);
            match out {
                Output::Black => assert!(tick < 12),
                Output::Frame { source, .. } => assert_eq!(source + 12, tick),
                Output::Miss { source } => missed.push(source),
            }
            for s in &mut pair {
                s.advance();
                let write = s.storage.capture(tick).unwrap();
                s.storage.complete(write.buffer, true);
                s.storage.assert_consistent();
            }
        }
        if feed == 2 {
            assert_eq!(missed, [50, 51, 52]);
        } else {
            assert!(missed.is_empty());
        }
    }
}

#[test]
fn a_write_stall_after_wrap_does_not_consume_delayed_read_slots() {
    // Eleven capture periods without write completions. Reads continue.
    for (writes, expected) in [(4, 7), (8, 3), (12, 0)] {
        let mut pair = [(); 2].map(|_| Schedule::configured(32, true, 20, writes, 2).unwrap());
        let mut switch = Switcher::new(20);
        let mut gaps = [0; 2];
        let mut misses = [0; 2];
        let mut pending = [Vec::new(), Vec::new()];
        for tick in 0..100u64 {
            for (i, s) in pair.iter_mut().enumerate() {
                if tick == 61 {
                    for buffer in pending[i].drain(..).rev() {
                        s.storage.complete(buffer, true);
                    }
                }
                while let Some(request) = s.storage.prefetch() {
                    assert!((writes..writes + READS).contains(&request.buffer));
                    s.storage.complete(request.buffer, true);
                }
            }
            for (i, bus) in [Bus::Programme, Bus::Preview].into_iter().enumerate() {
                let (camera, out) = switch.select(&pair, bus);
                assert_eq!(i, camera);
                match out {
                    Output::Black => assert!(tick < 20),
                    Output::Frame { source, .. } => assert_eq!(source + 20, tick),
                    Output::Miss { source } => {
                        assert_eq!(source + 20, tick);
                        assert!((50 + writes as u64..61).contains(&source));
                        misses[i] += 1;
                    }
                }
            }
            for (i, s) in pair.iter_mut().enumerate() {
                s.advance();
                if s.storage.write_buffer().is_none() {
                    gaps[i] += 1;
                    continue;
                }
                let write = s.storage.capture(tick).unwrap();
                if (50..61).contains(&tick) {
                    pending[i].push(write.buffer);
                } else {
                    s.storage.complete(write.buffer, true);
                }
                s.storage.assert_consistent();
            }
        }
        assert_eq!(gaps, [expected; 2]);
        assert_eq!(misses, gaps);
    }
}

#[test]
fn delayed_playout_survives_wrap_read_failure_and_missing_capture() {
    for delay in [2, 5, 12] {
        let mut pair =
            std::array::from_fn::<_, 2, _>(|_| Schedule::delayed(delay + 4, delay).unwrap());
        let mut switch = Switcher::new(delay);
        for tick in 0..200u64 {
            let camera = usize::from(tick % 2 != 0);
            switch
                .cut(Bus::Programme, Cut { at: tick, camera }, tick)
                .unwrap();
            for s in &mut pair {
                for _ in 0..READS {
                    let Some(r) = s.storage.prefetch() else { break };
                    s.storage.complete(r.buffer, r.source != 48);
                }
            }
            let (selected, out) = switch.select(&pair, Bus::Programme);
            assert_eq!(selected, camera);
            match tick.checked_sub(delay as u64) {
                None => assert_eq!(out, Output::Black),
                Some(source @ (22 | 48)) => assert_eq!(out, Output::Miss { source }),
                Some(expected) => {
                    assert!(matches!(out,Output::Frame{source,..} if source==expected))
                }
            }
            for s in &mut pair {
                s.advance();
                let r = s.storage.capture(tick).unwrap();
                s.storage.complete(r.buffer, tick != 22);
            }
        }
    }
}

#[test]
fn reserve_full_delay_even_before_warmup() {
    assert!(Schedule::delayed(8, 5).is_err());
    assert!(Schedule::delayed(8, 1).is_err());
    let mut s = Schedule::delayed(8, 4).unwrap();
    s.advance();
    let write = s.storage.capture(0).unwrap();
    s.storage.complete(write.buffer, true);
    assert!(
        s.book(Clip {
            start: 0,
            end: 1,
            at: 10,
            speed: Speed::Normal
        })
        .is_err()
    );
    assert!(s.timeline(Bus::Programme).next().is_none());
}
