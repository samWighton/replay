use replay_app::schedule::{Bus, Clip, Output, Schedule, Speed};
use replay_engine::residency::READS;

fn recorded(frames: usize) -> Schedule {
    let mut s = Schedule::dual(frames);
    for tick in 0..frames as u64 {
        let write = s.storage.capture(tick).unwrap();
        s.storage.complete(write.buffer, true);
    }
    s
}

#[test]
fn timed_freeze_shares_one_read_across_wrap_promotion_and_early_trim() {
    for ticks in [0, 65536, u64::MAX] {
        assert!(Clip::freeze(3, 0, ticks).is_err())
    }
    assert!(Clip::freeze(u64::MAX, 0, 1).is_err());
    assert!(Clip::freeze(1, u64::MAX, 1).is_err());
    let mut pair = [recorded(8), recorded(8)];
    let still = Clip::freeze(3, 0, 100).unwrap();
    assert!(pair[0].book(Clip { end: 5, ..still }).is_err());
    pair[0].book_on(Bus::Preview, still).unwrap();
    assert_eq!(Schedule::promote(&mut pair, 0, 100, 4).unwrap().count(), 1);
    assert_eq!(pair[0].additional_frames(), 3);
    let r = pair[0].storage.prefetch().unwrap();
    assert_eq!(r.window.unwrap().expiry, 104);
    for tick in 0..105 {
        if tick == 2 {
            pair[0].storage.complete(r.buffer, true);
        }
        if tick == 9 {
            pair[0].trim(Bus::Preview, 0, 10).unwrap();
        }
        let frame = Output::Frame {
            source: 3,
            buffer: r.buffer,
        };
        assert_eq!(
            pair[0].on(Bus::Preview),
            match tick {
                0..2 => Output::Miss { source: 3 },
                2..10 => frame,
                _ => Output::Black,
            }
        );
        assert_eq!(
            pair[0].output(),
            if (4..104).contains(&tick) {
                frame
            } else {
                Output::Black
            }
        );
        assert!(pair[0].storage.prefetch().is_none());
        for s in &mut pair {
            s.advance();
            let w = s.storage.capture(tick + 8).unwrap();
            s.storage.complete(w.buffer, true);
            s.storage.assert_consistent();
        }
    }
    assert!(!pair[0].storage.contains(3));
}

#[test]
fn live_freeze_angle_and_roll_preserve_the_moment_and_return_tick() {
    let mut pair = [recorded(16), recorded(16)];
    let bus = Bus::Preview;
    let still = Clip::freeze(5, 0, 12).unwrap();
    pair[0].book_on(bus, still).unwrap();
    for tick in 0..13 {
        if tick == 3 {
            assert!(Schedule::retime(&mut pair, bus, 0, 0, 4, Speed::Normal, 100).is_err());
            let split = Schedule::angle(&mut pair, bus, 0, 0, 3).unwrap();
            assert_eq!(
                split,
                (
                    Clip::freeze(5, 0, 3).unwrap(),
                    Clip::freeze(5, 3, 9).unwrap()
                )
            );
            Schedule::roll(&mut pair, bus, 3, 7).unwrap();
            Schedule::roll(&mut pair, bus, 7, 5).unwrap();
            Schedule::angle(&mut pair, bus, 1, 5, 9).unwrap();
        }
        let b = (5..9).contains(&tick);
        assert_eq!(play(&mut pair[0], bus), (!b && tick < 12).then_some(5));
        assert_eq!(play(&mut pair[1], bus), b.then_some(5));
    }
}

#[test]
fn freeze_angle_rejects_missing_grain_and_roll_rejects_overlong_still() {
    let mut pair = [recorded(16), recorded(8)];
    let bus = Bus::Programme;
    let still = Clip::freeze(11, 0, 65535).unwrap();
    pair[0].book(still).unwrap();
    assert!(Schedule::angle(&mut pair, bus, 0, 0, 10).is_err());
    let next = Clip::freeze(2, 65535, 10).unwrap();
    pair[1].book(next).unwrap();
    assert!(Schedule::roll(&mut pair, bus, 65535, 65536).is_err());
    assert!(pair[0].timeline(bus).eq([still]));
    assert!(pair[1].timeline(bus).eq([next]));
}

#[test]
fn pause_at_next_resumes_original_cadence_and_keeps_later_bookings_fixed() {
    let mut pair = [recorded(24), recorded(24)];
    let bus = Bus::Programme;
    let shot = Clip {
        start: 6,
        end: 11,
        at: 0,
        speed: Speed::Half,
    };
    pair[0].book(shot).unwrap();
    pair[1].book(Clip::freeze(13, 14, 2).unwrap()).unwrap();
    for source in [6, 6, 7, 7] {
        assert_eq!(play(&mut pair[0], bus), Some(source));
        assert_eq!(play(&mut pair[1], bus), None);
    }
    for (cut, duration, last) in [
        (2, 6, 13),
        (5, 6, 13),
        (4, 2, 13),
        (4, 7, 20),
        (4, 6, 12),
        (4, 65536, 99999),
    ] {
        assert!(Schedule::pause(&mut pair, bus, 0, 0, cut, duration, last).is_err());
        assert!(pair[0].timeline(bus).eq([shot]));
    }
    let (_, still, resume) = Schedule::pause(&mut pair, bus, 0, 0, 4, 6, 13).unwrap();
    assert_eq!(still, Clip::freeze(8, 4, 6).unwrap());
    assert_eq!(
        resume,
        Some(Clip {
            start: 9,
            at: 10,
            ..shot
        })
    );
    for source in [8, 8, 8, 8, 8, 8, 9, 9, 10, 10] {
        assert_eq!(play(&mut pair[0], bus), Some(source));
        assert_eq!(play(&mut pair[1], bus), None);
    }
    assert_eq!(play(&mut pair[0], bus), None);
    assert_eq!(play(&mut pair[1], bus), Some(13));
}

#[test]
fn extend_live_pause_moves_only_continuation_and_checks_both_cameras() {
    let mut pair = [recorded(24), recorded(24)];
    let bus = Bus::Programme;
    let still = Clip::freeze(3, 0, 5).unwrap();
    let suffix = Clip {
        start: 4,
        end: 6,
        at: 5,
        speed: Speed::Half,
    };
    let later = Clip::freeze(8, 12, 2).unwrap();
    Schedule::sequence(&mut pair, bus, &[(0, still), (0, suffix)]).unwrap();
    pair[1].book(later).unwrap();
    for _ in 0..3 {
        assert_eq!(play(&mut pair[0], bus), Some(3));
        assert_eq!(play(&mut pair[1], bus), None);
    }
    for (old, new, last) in [
        (4, 8, 11),
        (5, 4, 11),
        (5, 8, 10),
        (5, 9, 20),
        (5, 65536, u64::MAX),
    ] {
        assert!(Schedule::extend_pause(&mut pair, bus, 0, 0, old, new, last).is_err());
        assert!(pair[0].timeline(bus).eq([still, suffix]));
        assert!(pair[1].timeline(bus).eq([later]));
    }
    let (left, right) = Schedule::extend_pause(&mut pair, bus, 0, 0, 5, 8, 11).unwrap();
    assert_eq!(left, Clip::freeze(3, 0, 8).unwrap());
    assert_eq!(right, Clip { at: 8, ..suffix });
    assert!(Schedule::resume(&mut pair, bus, 0, 0, 5, 4).is_err());
    for tick in 3..14 {
        let source = match tick {
            3..8 => Some(3),
            8..10 => Some(4),
            10..12 => Some(5),
            _ => None,
        };
        assert_eq!(play(&mut pair[0], bus), source);
        assert_eq!(play(&mut pair[1], bus), (tick >= 12).then_some(8));
    }
}

#[test]
fn early_resume_moves_only_the_continuation_and_rejects_stale_edits() {
    let mut pair = [recorded(24), recorded(24)];
    let bus = Bus::Programme;
    pair[0]
        .book(Clip {
            start: 5,
            end: 9,
            at: 0,
            speed: Speed::Half,
        })
        .unwrap();
    Schedule::pause(&mut pair, bus, 0, 0, 2, 8, 13).unwrap();
    let later = Clip::freeze(15, 14, 2).unwrap();
    pair[1].book(later).unwrap();
    for source in [5, 5, 6, 6, 6] {
        assert_eq!(play(&mut pair[0], bus), Some(source));
        assert_eq!(play(&mut pair[1], bus), None);
    }
    for (old, new) in [(10, 4), (10, 10), (9, 5), (11, 6)] {
        assert!(Schedule::resume(&mut pair, bus, 0, 2, old, new).is_err());
    }
    let (left, right) = Schedule::resume(&mut pair, bus, 0, 2, 10, 5).unwrap();
    assert_eq!(left, Clip::freeze(6, 2, 3).unwrap());
    assert_eq!(
        (right.start, right.end, right.at, right.finish()),
        (7, 9, 5, Some(9))
    );
    assert!(pair[0].timeline(bus).eq([right]));
    assert!(pair[1].timeline(bus).eq([later]));
    for source in [Some(7), Some(7), Some(8), Some(8), None] {
        assert_eq!(play(&mut pair[0], bus), source);
        assert_eq!(play(&mut pair[1], bus), None);
    }
}

#[test]
fn resume_rejects_unrelated_adjacent_shots_without_shortening_the_still() {
    let bus = Bus::Preview;
    for next in [
        Clip::freeze(4, 10, 5).unwrap(),
        Clip {
            start: 5,
            end: 8,
            at: 10,
            speed: Speed::Normal,
        },
    ] {
        let mut pair = [recorded(16), recorded(16)];
        let still = Clip::freeze(3, 0, 10).unwrap();
        Schedule::sequence(&mut pair, bus, &[(1, still), (1, next)]).unwrap();
        assert!(Schedule::resume(&mut pair, bus, 1, 0, 10, 6).is_err());
        assert!(pair[1].timeline(bus).eq([still, next]));
    }
}

#[test]
fn pause_on_last_grain_ends_without_an_empty_resume_shot() {
    let mut one = [recorded(16)];
    one[0]
        .book(Clip {
            start: 3,
            end: 6,
            at: 0,
            speed: Speed::Normal,
        })
        .unwrap();
    let (prefix, still, resume) =
        Schedule::pause(&mut one, Bus::Programme, 0, 0, 2, 50, 51).unwrap();
    assert_eq!(resume, None);
    assert_eq!(still, Clip::freeze(5, 2, 50).unwrap());
    assert!(one[0].timeline(Bus::Programme).eq([prefix, still]));
}

#[test]
fn live_speed_changes_keep_source_order_and_independent_preview() {
    let mut pair = [recorded(16), recorded(16)];
    let shot = Clip {
        at: 0,
        start: 2,
        end: 8,
        speed: Speed::Normal,
    };
    pair[0].book(shot).unwrap();
    pair[0].book_on(Bus::Preview, shot).unwrap();
    let expected = [2, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 7];
    for (tick, want) in expected.into_iter().enumerate() {
        if tick == 1 {
            let (_, suffix) =
                Schedule::retime(&mut pair, Bus::Programme, 0, 0, 2, Speed::Quarter, 17).unwrap();
            assert_eq!((suffix.start, suffix.finish()), (4, Some(18)));
        }
        if tick == 10 {
            let (_, suffix) =
                Schedule::retime(&mut pair, Bus::Programme, 0, 2, 10, Speed::Half, 17).unwrap();
            assert_eq!((suffix.start, suffix.finish()), (6, Some(14)));
        }
        for _ in 0..READS {
            let Some(r) = pair[0].storage.prefetch() else {
                break;
            };
            pair[0].storage.complete(r.buffer, true);
        }
        assert!(matches!(pair[0].output(),Output::Frame{source,..} if source==want));
        let preview = pair[0].on(Bus::Preview);
        if tick < 6 {
            assert!(matches!(preview,Output::Frame{source,..} if source==tick as u64+2));
        } else {
            assert_eq!(preview, Output::Black)
        }
        for s in &mut pair {
            s.advance();
            s.storage.assert_consistent();
        }
    }
    assert_eq!(pair[0].output(), Output::Black);
    assert_eq!(pair[0].storage.occupancy().ready, 0);
}

#[test]
fn retime_rejects_overlap_phase_and_clock_overflow_without_losing_delivery() {
    let shot = Clip {
        at: 0,
        start: 0,
        end: 6,
        speed: Speed::Half,
    };
    for later_camera in [0, 1] {
        let mut pair = [recorded(16), recorded(16)];
        pair[0].book(shot).unwrap();
        let later = Clip {
            at: 14,
            start: 7,
            end: 8,
            speed: Speed::Normal,
        };
        pair[later_camera].book(later).unwrap();
        let pending = pair[0].storage.prefetch().unwrap();
        let bus = Bus::Programme;
        for (cut, speed, last) in [
            (4, Speed::Quarter, 100),
            (3, Speed::Normal, 100),
            (4, Speed::Normal, 6),
            (4, Speed::Half, 100),
            (12, Speed::Normal, 100),
        ] {
            assert!(Schedule::retime(&mut pair, bus, 0, 0, cut, speed, last).is_err());
            assert_eq!(pair[0].timeline(bus).next(), Some(shot));
            assert_eq!(pair[0].storage.outstanding(pending.buffer), Some(pending));
        }
        let (_, suffix) = Schedule::retime(&mut pair, bus, 0, 0, 4, Speed::Normal, 7).unwrap();
        assert_eq!(suffix.finish(), Some(8));
        assert_eq!(pair[later_camera].timeline(bus).last(), Some(later));
        pair[0].storage.complete(pending.buffer, true);
        assert_eq!(pair[0].storage.ready(0), Some(pending.buffer));
    }
}

#[test]
fn angle_at_next_uses_only_the_incoming_suffix_and_expires_the_outgoing_head() {
    let mut pair = [recorded(16), Schedule::dual(16)];
    let bus = Bus::Programme;
    let shot = Clip {
        at: 0,
        start: 2,
        end: 6,
        speed: Speed::Quarter,
    };
    pair[0].book(shot).unwrap();
    for s in &mut pair {
        for _ in 0..8 {
            s.advance()
        }
    }
    let pending = pair[1].storage.capture(4).unwrap();
    let write = pair[1].storage.capture(5).unwrap();
    pair[1].storage.complete(write.buffer, true);
    assert!(Schedule::angle(&mut pair, bus, 0, 0, 8).is_err());
    assert_eq!(pair[0].timeline(bus).next(), Some(shot));
    pair[1].storage.complete(pending.buffer, true);
    for cut in [4, 9, 16, u64::MAX] {
        assert!(Schedule::angle(&mut pair, bus, 0, 0, cut).is_err());
    }
    let (a, b) = Schedule::angle(&mut pair, bus, 0, 0, 8).unwrap();
    assert_eq!(a.finish(), Some(8));
    assert_eq!(
        b,
        Clip {
            at: 8,
            start: 4,
            ..shot
        }
    );
    assert_eq!(pair[0].timeline(bus).next(), None);
    let r = pair[1].storage.prefetch().unwrap();
    pair[1].storage.complete(r.buffer, true);
    assert_eq!(
        pair[1].output(),
        Output::Frame {
            source: 4,
            buffer: r.buffer
        }
    );
    for s in &pair {
        s.storage.assert_consistent()
    }
}

#[test]
fn angle_capacity_rejection_preserves_the_outgoing_read() {
    let mut pair = [recorded(12), recorded(12)];
    let hold = replay_engine::residency::Hold {
        start: 4,
        end: 12,
        until: 50,
    };
    pair[1].hold(hold).unwrap();
    let shot = Clip {
        at: 0,
        start: 0,
        end: 4,
        speed: Speed::Normal,
    };
    pair[0].book(shot).unwrap();
    let reads: [_; 4] = std::array::from_fn(|_| pair[0].storage.prefetch().unwrap());
    assert!(Schedule::angle(&mut pair, Bus::Programme, 0, 0, 2).is_err());
    assert_eq!(pair[0].timeline(Bus::Programme).next(), Some(shot));
    assert_eq!(pair[1].timeline(Bus::Programme).next(), None);
    for r in reads {
        pair[0].storage.complete(r.buffer, true);
        assert_eq!(pair[0].storage.ready(r.source), Some(r.buffer));
    }
    pair[1].storage.release(hold).unwrap();
    Schedule::angle(&mut pair, Bus::Programme, 0, 0, 2).unwrap();
    Schedule::roll(&mut pair, Bus::Programme, 2, 3).unwrap();
    assert_eq!(pair[1].timeline(Bus::Programme).next().unwrap().start, 3);
}

#[test]
fn next_split_matches_first_accepted_angle_cut_for_each_cadence() {
    for speed in [
        Speed::Normal,
        Speed::Half,
        Speed::Quarter,
        Clip::freeze(0, 0, 5).unwrap().speed,
    ] {
        let clip = Clip {
            at: 7,
            start: 1,
            end: if matches!(speed, Speed::Freeze(_)) {
                2
            } else {
                5
            },
            speed,
        };
        let finish = clip.finish().unwrap();
        for from in clip.at - 1..=finish {
            let mut pair = [recorded(24), recorded(24)];
            pair[0].book(clip).unwrap();
            let accepted = (from..=finish)
                .find(|&cut| Schedule::angle(&mut pair, Bus::Programme, 0, clip.at, cut).is_ok());
            assert_eq!(clip.next_split(from), accepted, "{speed:?} from {from}");
        }
    }
    let last = Clip::freeze(0, u64::MAX - 1, 1).unwrap();
    assert_eq!(last.next_split(u64::MAX - 1), None);
    assert_eq!(last.next_split(u64::MAX), None);
}

#[test]
fn clear_current_checks_return_and_keeps_bookings_beyond_the_first_gap() {
    let mut pair = [recorded(24), recorded(24)];
    let bus = Bus::Programme;
    let a = Clip {
        start: 3,
        end: 4,
        at: 1,
        speed: Speed::Quarter,
    };
    let b = Clip::freeze(4, 5, 3).unwrap();
    let c = Clip::freeze(5, 8, 2).unwrap();
    let later = Clip::freeze(7, 11, 2).unwrap();
    let last = Clip::freeze(8, 13, 1).unwrap();
    Schedule::sequence(&mut pair, bus, &[(0, a), (1, b), (0, c)]).unwrap();
    Schedule::sequence(&mut pair, bus, &[(1, later), (0, last)]).unwrap();
    assert!(Schedule::clear_inserts(&mut pair, bus, Some(10)).is_err());
    for expected in [None, Some(3)] {
        assert_eq!(play(&mut pair[0], bus), expected);
        assert_eq!(play(&mut pair[1], bus), None);
    }
    for stale in [5, 8, 14] {
        assert!(Schedule::clear_inserts(&mut pair, bus, Some(stale)).is_err());
        assert!(pair[0].timeline(bus).eq([a, c, last]));
        assert!(pair[1].timeline(bus).eq([b, later]));
    }
    let removed = Schedule::clear_inserts(&mut pair, bus, Some(10)).unwrap();
    assert!(removed.eq([(0, a), (0, c), (1, b)]));
    assert!(Schedule::clear_inserts(&mut pair, bus, Some(10)).is_err());
    for tick in 2..15 {
        assert_eq!(play(&mut pair[0], bus), (tick == 13).then_some(8));
        assert_eq!(
            play(&mut pair[1], bus),
            (11..13).contains(&tick).then_some(7)
        );
    }
}

#[test]
fn clear_interrupts_repeats_and_retires_only_unshared_delivery() {
    let mut pair = [recorded(16), recorded(16)];
    let a = Clip {
        at: 0,
        start: 0,
        end: 2,
        speed: Speed::Quarter,
    };
    let b = Clip {
        at: 8,
        start: 2,
        end: 4,
        speed: Speed::Normal,
    };
    Schedule::sequence(&mut pair, Bus::Programme, &[(0, a), (1, b)]).unwrap();
    pair[0].book_on(Bus::Preview, Clip { end: 1, ..a }).unwrap();
    let hold = replay_engine::residency::Hold {
        start: 2,
        end: 4,
        until: 20,
    };
    pair[1].hold(hold).unwrap();
    let shared = pair[0].storage.prefetch().unwrap();
    pair[0].storage.complete(shared.buffer, true);
    for s in &mut pair {
        s.advance()
    }
    let pending = pair[0].storage.prefetch().unwrap();
    assert_eq!(pending.source, 1);
    let removed = Schedule::clear(&mut pair, Bus::Programme)
        .unwrap()
        .collect::<Vec<_>>();
    assert_eq!(removed, [(0, a), (1, b)]);
    assert_eq!(pair[0].storage.occupancy().retired, 1);
    assert_eq!(pair[1].storage.holds(), [hold]);
    assert!(
        pair.iter()
            .all(|s| s.timeline(Bus::Programme).next().is_none())
    );
    assert_eq!(pair[0].output(), Output::Black);
    assert_eq!(
        pair[0].on(Bus::Preview),
        Output::Frame {
            source: 0,
            buffer: shared.buffer
        }
    );
    pair[0].storage.complete(pending.buffer, true);
    assert_eq!(pair[0].storage.ready(1), None);
    assert_eq!(
        Schedule::clear(&mut pair, Bus::Programme).unwrap().count(),
        0
    );
    for s in &pair {
        s.storage.assert_consistent()
    }
}

#[test]
fn trimmed_tail_keeps_kernel_ownership_and_shared_preview_delivery() {
    let mut s = recorded(12);
    let clip = Clip {
        start: 0,
        end: 4,
        at: 0,
        speed: Speed::Normal,
    };
    s.book(clip).unwrap();
    s.book_on(
        Bus::Preview,
        Clip {
            start: 2,
            end: 3,
            at: 2,
            ..clip
        },
    )
    .unwrap();
    let reads: [_; 4] = std::array::from_fn(|_| s.storage.prefetch().unwrap());
    assert_eq!(reads.map(|r| r.source), [0, 1, 2, 3]);
    s.trim(Bus::Programme, 0, 2).unwrap();
    assert_eq!(s.storage.inflight(), 4);
    assert_eq!(s.storage.occupancy().retired, 1);
    s.storage.assert_consistent();
    for read in reads.into_iter().rev() {
        let owner = s.storage.outstanding(read.buffer).unwrap();
        assert_eq!((owner.source, owner.disk), (read.source, read.disk));
        s.storage.complete(read.buffer, true);
        assert_eq!(s.storage.outstanding(read.buffer), None);
        s.storage.assert_consistent();
    }
    assert_eq!(s.storage.ready(3), None);
    assert_eq!(s.storage.ready(2), Some(reads[2].buffer));
    s.advance();
    s.advance();
    assert_eq!(s.output(), Output::Black);
    assert_eq!(
        s.on(Bus::Preview),
        Output::Frame {
            source: 2,
            buffer: reads[2].buffer
        }
    );
    s.advance();
    assert_eq!(s.storage.occupancy().ready, 0);
}

#[test]
fn trimming_a_running_shot_respects_repeat_phase_and_does_not_shift_following_clips() {
    let mut s = recorded(16);
    let clip = Clip {
        at: 0,
        start: 0,
        end: 4,
        speed: Speed::Quarter,
    };
    let later = Clip {
        at: 16,
        start: 6,
        end: 7,
        speed: Speed::Normal,
    };
    s.book(clip).unwrap();
    s.book(later).unwrap();
    for _ in 0..8 {
        s.advance()
    }
    for t in 16..30 {
        let write = s.storage.capture(t).unwrap();
        s.storage.complete(write.buffer, true);
    }
    assert!(!s.storage.contains(0));
    for invalid in [4, 9, 16, 20] {
        assert!(s.trim(Bus::Programme, 0, invalid).is_err());
        assert!(s.timeline(Bus::Programme).eq([clip, later]));
    }
    assert_eq!(s.trim(Bus::Programme, 0, 12).unwrap().end, 3);
    assert_eq!(s.trim(Bus::Programme, 0, 8).unwrap().end, 2);
    assert!(s.timeline(Bus::Programme).eq([later]));
    for _ in 8..16 {
        assert_eq!(play(&mut s, Bus::Programme), None);
    }
    assert_eq!(play(&mut s, Bus::Programme), Some(6));
}

#[test]
fn promote_range_crops_running_slow_motion_and_freezes_atomically() {
    use replay_app::schedule::Promotion::Range;
    let mut pair = [recorded(32), recorded(32)];
    let a = Clip {
        start: 2,
        end: 5,
        at: 0,
        speed: Speed::Quarter,
    };
    let b = Clip::freeze(9, 12, 10).unwrap();
    let c = Clip {
        start: 12,
        end: 16,
        at: 22,
        speed: Speed::Half,
    };
    Schedule::sequence(&mut pair, Bus::Preview, &[(0, a), (1, b), (0, c)]).unwrap();
    for _ in 0..4 {
        assert_eq!(play(&mut pair[0], Bus::Preview), Some(2));
        assert_eq!(play(&mut pair[1], Bus::Preview), None);
    }
    for (start, end) in [(0, 12), (5, 16), (4, 25), (4, 31)] {
        assert!(Schedule::copy_preview(&mut pair, start, end, 8, Range).is_err());
        assert!(
            pair.iter()
                .all(|s| s.timeline(Bus::Programme).next().is_none())
        );
    }
    assert!(Schedule::promote(&mut pair, 4, 16, 8).is_err());
    let early = Schedule::copy_preview(&mut pair, 4, 16, 8, Range).unwrap();
    assert!(early.eq([
        (
            0,
            Clip {
                start: 3,
                at: 8,
                ..a
            }
        ),
        (1, Clip::freeze(9, 16, 4).unwrap()),
    ]));
    let late = Schedule::copy_preview(&mut pair, 19, 26, 20, Range).unwrap();
    assert!(late.eq([
        (1, Clip::freeze(9, 20, 3).unwrap()),
        (
            0,
            Clip {
                end: 14,
                at: 23,
                ..c
            }
        ),
    ]));
    assert_eq!(Schedule::clear(&mut pair, Bus::Preview).unwrap().count(), 3);
    for tick in 4..28 {
        let want = match tick {
            8..16 => [Some(3 + (tick - 8) / 4), None],
            16..23 => [None, Some(9)],
            23..27 => [Some(12 + (tick - 23) / 2), None],
            _ => [None, None],
        };
        for (s, source) in pair.iter_mut().zip(want) {
            assert_eq!(play(s, Bus::Programme), source);
        }
    }
}

#[test]
fn promotion_copies_only_complete_unbroken_shots_and_preserves_preview() {
    let mut pair = [recorded(24), recorded(24)];
    let a = Clip {
        start: 1,
        end: 3,
        at: 10,
        speed: Speed::Quarter,
    };
    let b = Clip {
        start: 4,
        end: 8,
        at: 18,
        speed: Speed::Half,
    };
    Schedule::sequence(&mut pair, Bus::Preview, &[(0, a), (1, b)]).unwrap();
    let later = Clip { at: 27, ..a };
    pair[0].book_on(Bus::Preview, later).unwrap();
    for (start, end, at) in [
        (11, 26, 5),
        (10, 25, 5),
        (10, 35, 5),
        (10, 26, u64::MAX - 10),
    ] {
        assert!(Schedule::promote(&mut pair, start, end, at).is_err());
        assert!(
            pair.iter()
                .all(|s| s.timeline(Bus::Programme).next().is_none())
        );
    }
    let promoted = Schedule::promote(&mut pair, 10, 26, 30).unwrap();
    assert!(promoted.eq([(0, Clip { at: 30, ..a }), (1, Clip { at: 38, ..b })]));
    assert!(Schedule::promote(&mut pair, 10, 26, 20).is_err());
    pair[0].cancel(Bus::Preview, 10).unwrap();
    assert!(pair[0].timeline(Bus::Programme).eq([Clip { at: 30, ..a }]));
    assert!(pair[1].timeline(Bus::Preview).eq([b]));
    assert!(pair[0].timeline(Bus::Preview).eq([later]));
}

#[test]
fn sequence_is_atomic_on_late_conflict_and_second_camera_rejection() {
    let mut pair = [recorded(8), recorded(8)];
    let first = Clip {
        at: 2,
        start: 0,
        end: 2,
        speed: Speed::Half,
    };
    let last = Clip {
        at: 6,
        start: 0,
        end: 4,
        speed: Speed::Normal,
    };
    let shots = [(0, first), (1, last)];
    let other = Clip {
        at: 9,
        start: 4,
        end: 5,
        ..last
    };
    pair[0].book(other).unwrap();
    assert_eq!(
        Schedule::sequence(&mut pair, Bus::Programme, &shots),
        Err("output overlap")
    );
    assert!(pair[0].timeline(Bus::Programme).eq([other]));
    pair[0].cancel(Bus::Programme, 9).unwrap();
    pair[1].book_on(Bus::Preview, other).unwrap();
    assert_eq!(
        Schedule::sequence(&mut pair, Bus::Programme, &shots),
        Err("no room for ingest")
    );
    assert!(
        pair.iter()
            .all(|s| s.timeline(Bus::Programme).next().is_none())
    );
    assert!(pair[0].storage.prefetch().is_none());
    pair[1].cancel(Bus::Preview, 9).unwrap();
    Schedule::sequence(&mut pair, Bus::Programme, &shots).unwrap();
    for tick in 0..11 {
        assert_eq!(
            play(&mut pair[0], Bus::Programme),
            (2..6).contains(&tick).then(|| (tick - 2) / 2)
        );
        assert_eq!(
            play(&mut pair[1], Bus::Programme),
            (6..10).contains(&tick).then(|| tick - 6)
        );
    }
}

#[test]
fn full_timeline_can_be_edited_and_recycles_slots() {
    use replay_app::schedule::MAX_CLIPS;
    let mut s = recorded(32);
    let clip = |at| Clip {
        start: 0,
        end: 1,
        at,
        speed: Speed::Normal,
    };
    for at in (0..MAX_CLIPS as u64).rev() {
        s.book(clip(at)).unwrap()
    }
    assert_eq!(s.book(clip(20)), Err("timeline full"));
    assert_eq!(s.cancel(Bus::Programme, 4), Ok(clip(4)));
    assert!(s.cancel(Bus::Programme, 4).is_err());
    s.book(clip(20)).unwrap();
    assert_eq!(play(&mut s, Bus::Programme), Some(0));
    s.book(clip(21)).unwrap();
    assert!(s.cancel(Bus::Programme, 0).is_err());
    for tick in 1..23 {
        let picture = matches!(tick,1..=3|5..=15|20..=21);
        assert_eq!(play(&mut s, Bus::Programme), picture.then_some(0));
    }
    assert_eq!(s.timeline(Bus::Programme).count(), 0);
}

#[test]
fn rolling_to_next_unpublished_tick_does_not_leave_an_expired_head() {
    let mut one = [recorded(24)];
    for (start, at) in [(0, 0), (12, 6)] {
        one[0]
            .book(Clip {
                start,
                end: start + 6,
                at,
                speed: Speed::Normal,
            })
            .unwrap();
    }
    for source in 0..4 {
        assert_eq!(play(&mut one[0], Bus::Programme), Some(source))
    }
    Schedule::roll(&mut one, Bus::Programme, 6, 4).unwrap();
    assert_eq!(one[0].timeline(Bus::Programme).count(), 1);
    assert_eq!(play(&mut one[0], Bus::Programme), Some(10));
}

#[test]
fn live_angle_can_be_corrected_before_the_first_incoming_picture() {
    let mut pair = [recorded(32), recorded(32)];
    let bus = Bus::Programme;
    pair[0]
        .book(Clip {
            start: 10,
            end: 16,
            at: 0,
            speed: Speed::Half,
        })
        .unwrap();
    for tick in 0..4 {
        assert_eq!(play(&mut pair[0], bus), Some(10 + tick / 2));
        assert_eq!(play(&mut pair[1], bus), None);
    }
    Schedule::angle(&mut pair, bus, 0, 0, 4).unwrap();
    assert!(pair[0].timeline(bus).next().is_none());
    assert!(Schedule::roll(&mut pair, bus, 4, 5).is_err());
    Schedule::roll(&mut pair, bus, 4, 6).unwrap();
    for tick in 4..12 {
        let active = usize::from(tick >= 6);
        assert_eq!(play(&mut pair[active], bus), Some(10 + tick / 2));
        assert_eq!(play(&mut pair[1 - active], bus), None);
    }
}

#[test]
fn live_trim_and_speed_boundaries_remain_rollable_for_one_tick() {
    let bus = Bus::Programme;
    for retime in [false, true] {
        let mut one = [recorded(32)];
        one[0]
            .book(Clip {
                start: 0,
                end: 8,
                at: 0,
                speed: Speed::Normal,
            })
            .unwrap();
        for source in 0..4 {
            assert_eq!(play(&mut one[0], bus), Some(source));
        }
        if retime {
            Schedule::retime(&mut one, bus, 0, 0, 4, Speed::Half, 11).unwrap();
        } else {
            one[0].trim(bus, 0, 4).unwrap();
            one[0]
                .book(Clip {
                    start: 16,
                    end: 20,
                    at: 4,
                    speed: Speed::Half,
                })
                .unwrap();
        }
        assert_eq!(one[0].timeline(bus).count(), 1);
        Schedule::roll(&mut one, bus, 4, 6).unwrap();
        assert_eq!(play(&mut one[0], bus), Some(4));
        assert!(Schedule::roll(&mut one, bus, 4, 8).is_err());
        assert_eq!(play(&mut one[0], bus), Some(5));
        let incoming = if retime { 5 } else { 17 };
        for tick in 0..6 {
            assert_eq!(play(&mut one[0], bus), Some(incoming + tick / 2));
        }
        assert_eq!(play(&mut one[0], bus), None);
    }
}

#[test]
fn roll_at_first_unpublished_tick_restores_only_the_recorded_extension() {
    let bus = Bus::Programme;
    for incoming in [0, 1] {
        let mut pair = [recorded(32), recorded(32)];
        for (camera, start, at) in [(0, 0, 0), (incoming, 20, 5)] {
            pair[camera]
                .book(Clip {
                    start,
                    end: start + 5,
                    at,
                    speed: Speed::Normal,
                })
                .unwrap();
        }
        for source in 0..5 {
            assert_eq!(play(&mut pair[0], bus), Some(source));
            assert_eq!(play(&mut pair[1], bus), None);
        }
        assert_eq!(pair[0].timeline(bus).count(), usize::from(incoming == 0));
        Schedule::roll(&mut pair, bus, 5, 7).unwrap();
        Schedule::roll(&mut pair, bus, 7, 5).unwrap();
        Schedule::roll(&mut pair, bus, 5, 7).unwrap();
        for source in [5, 6, 22, 23, 24] {
            let active = if source < 7 { 0 } else { incoming };
            assert_eq!(play(&mut pair[active], bus), Some(source));
            assert_eq!(play(&mut pair[1 - active], bus), None);
            assert!(Schedule::roll(&mut pair, bus, 5, 8).is_err());
        }
        assert!(pair.iter().all(|s| s.timeline(bus).count() == 0));
    }
}

#[test]
fn roll_same_camera_between_unrelated_source_ranges() {
    let mut one = [recorded(32)];
    for (start, at) in [(20, 5), (0, 0), (10, 10)] {
        one[0]
            .book(Clip {
                start,
                end: start + 5,
                at,
                speed: Speed::Normal,
            })
            .unwrap();
    }
    Schedule::roll(&mut one, Bus::Programme, 5, 7).unwrap();
    for source in (0..7).chain(22..25).chain(10..15) {
        assert_eq!(play(&mut one[0], Bus::Programme), Some(source));
    }
}

fn play(s: &mut Schedule, bus: Bus) -> Option<u64> {
    for _ in 0..READS {
        let Some(r) = s.storage.prefetch() else { break };
        s.storage.complete(r.buffer, true);
    }
    let result = match s.on(bus) {
        Output::Frame { source, .. } => Some(source),
        Output::Black => None,
        Output::Miss { source } => panic!("missing {source} at {}", s.next()),
    };
    s.advance();
    result
}

#[test]
fn replacement_checks_both_flows_and_preserves_preview() {
    let mut pair = [recorded(12), recorded(12)];
    let old = Clip {
        start: 0,
        end: 6,
        at: 2,
        speed: Speed::Normal,
    };
    pair[0].book(old).unwrap();
    pair[0].book_on(Bus::Preview, old).unwrap();
    let preview = pair[0].storage.prefetch().unwrap();
    let new = Clip {
        start: 7,
        end: 10,
        speed: Speed::Half,
        ..old
    };
    assert!(Schedule::replace(&mut pair, Bus::Programme, 0, 1, Clip { end: 11, ..new }).is_err());
    assert!(
        Schedule::replace(
            &mut pair,
            Bus::Programme,
            0,
            1,
            Clip {
                start: 10,
                end: 13,
                ..new
            }
        )
        .is_err()
    );
    assert_eq!(pair[0].timeline(Bus::Programme).next(), Some(old));
    Schedule::replace(&mut pair, Bus::Programme, 0, 1, new).unwrap();
    assert!(Schedule::replace(&mut pair, Bus::Programme, 0, 1, new).is_err());
    pair[0].storage.complete(preview.buffer, true);
    assert_eq!(pair[0].storage.ready(0), Some(preview.buffer));
    assert!(pair[0].timeline(Bus::Programme).next().is_none());
    for t in 0..9 {
        assert_eq!(
            play(&mut pair[0], Bus::Preview),
            (2..8).contains(&t).then(|| t - 2)
        );
        assert_eq!(
            play(&mut pair[1], Bus::Programme),
            (2..8).contains(&t).then(|| 7 + (t - 2) / 2)
        );
    }
}

#[test]
fn replacement_does_not_drop_an_accepted_clip_if_destination_over_budget() {
    let mut pair = [recorded(8), recorded(8)];
    let clip = Clip {
        start: 0,
        end: 4,
        at: 0,
        speed: Speed::Normal,
    };
    pair[0].book(clip).unwrap();
    pair[1]
        .book_on(
            Bus::Preview,
            Clip {
                start: 4,
                end: 8,
                ..clip
            },
        )
        .unwrap();
    let read = pair[0].storage.prefetch().unwrap();
    assert_eq!(
        Schedule::replace(&mut pair, Bus::Programme, 0, 1, clip),
        Err("no room for ingest")
    );
    pair[0].storage.complete(read.buffer, true);
    assert_eq!(
        pair[0].output(),
        Output::Frame {
            source: 0,
            buffer: read.buffer
        }
    );
    assert_eq!(pair[1].output(), Output::Black);
    assert_eq!(play(&mut pair[0], Bus::Programme), Some(0));
    assert!(Schedule::replace(&mut pair, Bus::Programme, 0, 0, clip).is_err());
}

#[test]
fn second_flow_rejection_preserves_first_flow_inflight_and_ready_reads() {
    let mut pair = [recorded(8), recorded(8)];
    pair[0]
        .book(Clip {
            start: 0,
            end: 4,
            at: 0,
            speed: Speed::Normal,
        })
        .unwrap();
    pair[1]
        .book(Clip {
            start: 4,
            end: 8,
            at: 4,
            speed: Speed::Normal,
        })
        .unwrap();
    let store = &mut pair[0].storage;
    let mut reads = Vec::new();
    for _ in 0..4 {
        reads.push(store.prefetch().unwrap())
    }
    store.complete(reads[3].buffer, true);
    // Moving to tick 2 would release A2 (busy) and A3 (ready), but B
    // cannot protect six Grains and still leave four slots for capture.
    assert_eq!(
        Schedule::roll(&mut pair, Bus::Programme, 4, 2),
        Err("no room for ingest")
    );
    assert_eq!(pair[0].storage.ready(3), Some(reads[3].buffer));
    for r in &reads[..3] {
        pair[0].storage.complete(r.buffer, true);
        assert_eq!(pair[0].storage.ready(r.source), Some(r.buffer));
    }
    for t in 0..8 {
        assert_eq!(play(&mut pair[0], Bus::Programme), (t < 4).then_some(t));
        assert_eq!(play(&mut pair[1], Bus::Programme), (t >= 4).then_some(t));
    }
}

#[test]
fn roll_either_direction_preserves_mapping_and_rejects_stale_edits() {
    for bus in Bus::ALL {
        for cut in [6, 10] {
            let mut pair = [recorded(16), recorded(16)];
            pair[1]
                .book_on(
                    bus,
                    Clip {
                        start: 0,
                        end: 4,
                        at: 0,
                        speed: Speed::Half,
                    },
                )
                .unwrap();
            pair[0]
                .book_on(
                    bus,
                    Clip {
                        start: 4,
                        end: 8,
                        at: 8,
                        speed: Speed::Half,
                    },
                )
                .unwrap();
            for tick in 0..17 {
                if tick == 3 {
                    for bad in [0, 2, 7, 9, 16, u64::MAX] {
                        assert!(Schedule::roll(&mut pair, bus, 8, bad).is_err());
                    }
                    Schedule::roll(&mut pair, bus, 8, cut).unwrap();
                    assert!(Schedule::roll(&mut pair, bus, 8, 12).is_err());
                }
                assert_eq!(play(&mut pair[1], bus), (tick < cut).then_some(tick / 2));
                assert_eq!(
                    play(&mut pair[0], bus),
                    (cut..16).contains(&tick).then_some(tick / 2)
                );
            }
        }
    }
}
