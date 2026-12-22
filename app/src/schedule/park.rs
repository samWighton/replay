use super::{Bus, Clip, Hold, INSTANT_LEAD, Schedule, Speed, exclusive_end};

// Publish once before the desk can call Play, then leave the retrieval
// lead and one tick inside the exclusive end for the moving shot.
pub const MIN_CUE_TICKS: u64 = INSTANT_LEAD + 2;

/// One pending or parked Preview insert. IDs are unique within a session;
/// control must also match the session epoch. The still's end is exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cue {
    pub id: u64,
    pub camera: usize,
    pub mark: Hold,
    /// Selected source interval is [still.start, end), within the original hold.
    pub end: u64,
    pub still: Clip,
}

impl Schedule {
    /// Includes the retrieval lead. Check `next >= still.at` and the owning
    /// camera's `storage.ready(mark.start)` separately from admission.
    pub fn active_cue(schedules: &[Self]) -> Option<Cue> {
        let cue = schedules.iter().find_map(|s| s.cue)?;
        (schedules.len() == 2 && Self::shared_marks(schedules).any(|h| h == cue.mark))
            .then_some(cue)
    }

    pub(super) fn check_block_edit(
        schedules: &[Self],
        bus: Bus,
        end: u64,
    ) -> Result<(), &'static str> {
        // The caller matched the block covering next. A pending cue can
        // already be part of it, but a later, separate cue is unrelated.
        if bus == Bus::Preview && Self::active_cue(schedules).is_some_and(|c| c.still.at < end) {
            return Err("preview cued; use cancel-cue");
        }
        Ok(())
    }

    /// Park for at most `ticks` from the first scheduled picture, capped by
    /// the mark's lifetime. No moving suffix is booked until an explicit play.
    /// `last_tick` is the inclusive session timestamp limit, as for pause.
    pub fn cue_preview(
        schedules: &mut [Self],
        camera: usize,
        mark: Hold,
        ticks: u64,
        last_tick: u64,
    ) -> Result<Cue, &'static str> {
        Self::cue_range(
            schedules,
            camera,
            mark,
            mark.start..mark.end,
            ticks,
            last_tick,
        )
    }

    /// Select a subrange without modifying the shared protection on either camera.
    pub fn cue_range(
        schedules: &mut [Self],
        camera: usize,
        mark: Hold,
        range: std::ops::Range<u64>,
        ticks: u64,
        last_tick: u64,
    ) -> Result<Cue, &'static str> {
        if range.is_empty() || range.start < mark.start || range.end > mark.end {
            return Err("selection outside mark");
        }
        if schedules.len() != 2 || camera >= schedules.len() {
            return Err("requires --dual");
        }
        if schedules.iter().any(|s| s.cue.is_some()) {
            return Err("preview already cued");
        }
        if !Self::shared_marks(schedules).any(|h| h == mark) {
            return Err("mark no longer present on all cameras");
        }
        let at = schedules[camera]
            .next
            .checked_add(INSTANT_LEAD)
            .ok_or("presentation overflow")?;
        let duration = ticks.min(mark.until.saturating_sub(at));
        if duration < MIN_CUE_TICKS {
            return Err("cue too short to play");
        }
        let still = Clip::freeze(range.start, at, duration)?;
        if exclusive_end(still) - 1 > last_tick {
            return Err("invalid output timestamp");
        }
        let id = schedules[0]
            .last_cue_id
            .checked_add(1)
            .ok_or("cue IDs exhausted")?;
        Self::sequence(schedules, Bus::Preview, &[(camera, still)])?;
        let cue = Cue {
            id,
            camera,
            mark,
            end: range.end,
            still,
        };
        schedules[0].last_cue_id = id;
        schedules[camera].cue = Some(cue);
        Ok(cue)
    }

    /// Start at the first marked Grain, including its full repeat cadence.
    /// The moving insert owns its delivery windows even beyond mark expiry.
    pub fn play_cue(
        schedules: &mut [Self],
        id: u64,
        speed: Speed,
        last_tick: u64,
    ) -> Result<Clip, &'static str> {
        let cue = Self::matching_cue(schedules, id)?;
        if !matches!(speed, Speed::Half | Speed::Quarter) {
            return Err("expected half or quarter speed");
        }
        let s = &schedules[cue.camera];
        if s.next < cue.still.at || s.storage.ready(cue.still.start).is_none() {
            return Err("cue picture not ready");
        }
        let at = s
            .next
            .checked_add(INSTANT_LEAD)
            .ok_or("presentation overflow")?;
        if at >= exclusive_end(cue.still) {
            return Err("cue expires before playback");
        }
        let moving = Clip {
            start: cue.still.start,
            end: cue.end,
            at,
            speed,
        };
        s.validate(moving)?;
        Self::check_extension(schedules, Bus::Preview, cue.still, moving, last_tick)?;
        let mut proposal = s.clips;
        let line = &mut proposal[Bus::Preview as usize];
        line.remove(cue.still.at)?;
        line.insert(cue.still.excerpt(cue.still.at, at)?)?;
        line.insert(moving)?;
        schedules[cue.camera].apply(proposal)?;
        Ok(moving)
    }

    /// Withdraw only this insert, including an already running still, at the
    /// first unpublished tick. The underlying routing and mark are independent.
    pub fn cancel_cue(schedules: &mut [Self], id: u64) -> Result<Cue, &'static str> {
        let cue = Self::matching_cue(schedules, id)?;
        let s = &mut schedules[cue.camera];
        let mut proposal = s.clips;
        proposal[Bus::Preview as usize].remove(cue.still.at)?;
        s.apply(proposal)?;
        Ok(cue)
    }

    fn matching_cue(schedules: &[Self], id: u64) -> Result<Cue, &'static str> {
        Self::active_cue(schedules)
            .filter(|cue| cue.id == id)
            .ok_or("stale preview cue")
    }

    /// Use this instead of direct storage release for individual camera holds.
    pub fn release_hold(
        schedules: &mut [Self],
        camera: usize,
        hold: Hold,
    ) -> Result<(), &'static str> {
        schedules
            .get_mut(camera)
            .ok_or("requires --dual")?
            .storage
            .release(hold)?;
        Self::invalidate_mark(schedules, hold);
        Ok(())
    }

    // Like recall, an admitted still is independent of the hold. Changing the
    // mark revokes transport authority permanently, leaving an ordinary freeze.
    pub(super) fn invalidate_mark(schedules: &mut [Self], mark: Hold) {
        for s in schedules {
            if s.cue.is_some_and(|cue| cue.mark == mark) {
                s.cue = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::{Cut, MAX_CLIPS, Output, Switcher};
    use replay_engine::residency::Delivery;

    const MARK: Hold = Hold {
        start: 1,
        end: 5,
        until: 22,
    };
    const LAST: u64 = u64::MAX;

    fn advance(pair: &mut [Schedule; 2], until: u64) {
        while pair[0].next() < until {
            for s in &mut *pair {
                let source = s.next();
                s.advance();
                let write = s.storage.capture(source).unwrap();
                s.storage.complete(write.buffer, true);
                while let Some(read) = s.storage.prefetch() {
                    s.storage.complete(read.buffer, true);
                }
                s.storage.assert_consistent();
            }
        }
    }

    fn marked() -> [Schedule; 2] {
        let mut pair = std::array::from_fn(|_| Schedule::delayed(16, 4).unwrap());
        advance(&mut pair, 12);
        Schedule::mark_range(&mut pair, MARK).unwrap();
        pair
    }

    #[test]
    fn local_selection_rolls_only_the_chosen_frames_without_trimming_shared_protection() {
        let mut pair = marked();
        for range in [0..3, 3..6, 3..3] {
            assert_eq!(
                Schedule::cue_range(&mut pair, 1, MARK, range, 6, LAST),
                Err("selection outside mark")
            );
            assert!(Schedule::active_cue(&pair).is_none());
        }
        let cue = Schedule::cue_range(&mut pair, 1, MARK, 2..4, 6, LAST).unwrap();
        assert_eq!(cue.still.start, 2);
        advance(&mut pair, 16);
        let clip = Schedule::play_cue(&mut pair, cue.id, Speed::Quarter, LAST).unwrap();
        assert_eq!((clip.start, clip.end, clip.finish()), (2, 4, Some(27)));
        assert_eq!(Schedule::shared_marks(&pair).collect::<Vec<_>>(), [MARK]);
    }

    #[test]
    fn minimum_park_leaves_one_play_opportunity_after_publication() {
        for capped in [false, true] {
            let mut pair = marked();
            if capped {
                advance(&mut pair, 15);
            }
            let requested = if capped { 1500 } else { 4 };
            assert_eq!(
                Schedule::cue_preview(&mut pair, 0, MARK, requested, LAST),
                Err("cue too short to play")
            );
            assert!(pair[0].timeline(Bus::Preview).next().is_none());
            let mark = if capped {
                Schedule::mark_range(&mut pair, Hold { until: 23, ..MARK }).unwrap()
            } else {
                MARK
            };
            let ticks = if capped { 1500 } else { 5 };
            let cue = Schedule::cue_preview(&mut pair, 0, mark, ticks, LAST).unwrap();
            assert_eq!(cue.still.finish(), Some(cue.still.at + 5));
            advance(&mut pair, cue.still.at);
            assert!(matches!(
                pair[0].on(Bus::Preview),
                Output::Frame { source: 1, .. }
            ));
            advance(&mut pair, cue.still.at + 1);
            let moving = Schedule::play_cue(&mut pair, cue.id, Speed::Half, LAST).unwrap();
            assert_eq!(moving.at + 1, exclusive_end(cue.still));
        }
    }

    #[test]
    fn guarded_clear_protects_adjacent_pending_cue_but_allows_separate_blocks() {
        for (bus, ticks, protected) in [
            (Bus::Preview, 3, true),
            (Bus::Preview, 2, false),
            (Bus::Programme, 3, false),
        ] {
            let mut pair = marked();
            let current = Clip::freeze(2, 12, ticks).unwrap();
            pair[0].book_on(bus, current).unwrap();
            let cue = Schedule::cue_preview(&mut pair, 1, MARK, 6, LAST).unwrap();
            let end = Schedule::block_finish(&pair, bus, current);
            let result = Schedule::clear_inserts(&mut pair, bus, Some(end));
            assert_eq!(result.is_err(), protected);
            assert_eq!(pair[0].timeline(bus).next(), protected.then_some(current));
            assert_eq!(Schedule::active_cue(&pair), Some(cue));
        }
    }

    #[test]
    fn parked_picture_expires_to_underlying_cut_without_rolling() {
        let mut pair = marked();
        let mut switcher = Switcher::new(4);
        let cue = Schedule::cue_preview(&mut pair, 1, MARK, 100, LAST).unwrap();
        assert_eq!(cue.still.at, 12 + INSTANT_LEAD);
        assert_eq!(cue.still.finish(), Some(MARK.until));
        switcher
            .cut(Bus::Preview, Cut { camera: 0, at: 17 }, 12)
            .unwrap();
        advance(&mut pair, cue.still.at);
        let buffer = pair[1].storage.ready(MARK.start).unwrap();
        for tick in cue.still.at..MARK.until {
            assert_eq!(
                switcher.select(&pair, Bus::Preview),
                (
                    1,
                    Output::Frame {
                        source: MARK.start,
                        buffer
                    }
                )
            );
            assert_eq!(
                switcher
                    .decision(&pair, Bus::Programme, tick)
                    .unwrap()
                    .source,
                tick - 4
            );
            advance(&mut pair, tick + 1);
        }
        assert_eq!(Schedule::active_cue(&pair), None);
        assert!(Schedule::play_cue(&mut pair, cue.id, Speed::Half, LAST).is_err());
        assert!(matches!(
            switcher.select(&pair, Bus::Preview),
            (0, Output::Frame { source: 18, .. })
        ));
    }

    #[test]
    fn play_reuses_first_buffer_and_runs_full_mark_beyond_expiry() {
        for (speed, span) in [(Speed::Half, 2), (Speed::Quarter, 4)] {
            let mut pair = marked();
            let cue = Schedule::cue_preview(&mut pair, 0, MARK, 6, LAST).unwrap();
            assert_eq!(cue.still.finish(), Some(cue.still.at + 6));
            advance(&mut pair, 16);
            let buffer = pair[0].storage.ready(MARK.start).unwrap();
            let moving = Schedule::play_cue(&mut pair, cue.id, speed, LAST).unwrap();
            assert_eq!(moving.at, 16 + INSTANT_LEAD);
            assert_eq!(moving.finish(), Some(moving.at + 4 * span));
            assert_eq!(Schedule::active_cue(&pair), None);
            assert!(Schedule::cancel_cue(&mut pair, cue.id).is_err());
            for tick in 16..exclusive_end(moving) {
                let source = MARK.start + tick.saturating_sub(moving.at) / span;
                let Output::Frame {
                    source: actual,
                    buffer: slot,
                } = pair[0].on(Bus::Preview)
                else {
                    panic!("missing tick {tick}");
                };
                assert_eq!(actual, source);
                if source == MARK.start {
                    assert_eq!(slot, buffer);
                }
                advance(&mut pair, tick + 1);
            }
            assert!(pair[0].timeline(Bus::Preview).next().is_none());
        }
    }

    #[test]
    fn rejected_play_preserves_still_and_both_timelines() {
        let mut pair = marked();
        let cue = Schedule::cue_preview(&mut pair, 1, MARK, 50, LAST).unwrap();
        let other = Clip::freeze(2, 23, 5).unwrap();
        Schedule::sequence(&mut pair, Bus::Preview, &[(0, other)]).unwrap();
        advance(&mut pair, 15);
        let picture = pair[1].on(Bus::Preview);
        assert!(Schedule::play_cue(&mut pair, cue.id, Speed::Normal, LAST).is_err());
        assert!(Schedule::play_cue(&mut pair, cue.id, Speed::Half, 24).is_err());
        assert_eq!(
            Schedule::play_cue(&mut pair, cue.id, Speed::Quarter, LAST),
            Err("output overlap")
        );
        pair[0].cancel(Bus::Preview, other.at).unwrap();
        for i in 1..MAX_CLIPS {
            pair[1]
                .book_on(Bus::Preview, Clip::freeze(2, 50 + i as u64, 1).unwrap())
                .unwrap();
        }
        assert_eq!(
            Schedule::play_cue(&mut pair, cue.id, Speed::Half, LAST),
            Err("timeline full")
        );
        assert_eq!(Schedule::active_cue(&pair), Some(cue));
        assert_eq!(pair[1].on(Bus::Preview), picture);
        assert_eq!(pair[1].timeline(Bus::Preview).count(), MAX_CLIPS);
        advance(&mut pair, MARK.until - INSTANT_LEAD);
        assert_eq!(
            Schedule::play_cue(&mut pair, cue.id, Speed::Half, LAST),
            Err("cue expires before playback")
        );
        Schedule::cancel_cue(&mut pair, cue.id).unwrap();
        assert_eq!(pair[1].timeline(Bus::Preview).count(), MAX_CLIPS - 1);
        assert!(Schedule::shared_marks(&pair).any(|h| h == MARK));
    }

    #[test]
    fn cancel_retires_pending_read_and_failed_picture_cannot_play() {
        fn start_read(pair: &mut [Schedule; 2]) -> usize {
            for s in &mut *pair {
                s.advance();
            }
            let store = &mut pair[1].storage;
            loop {
                let read = store.prefetch().unwrap();
                if read.source == MARK.start {
                    return read.buffer;
                }
                // Earlier delayed-feed deadlines take priority.
                store.complete(read.buffer, true);
            }
        }

        let mut pair = marked();
        let cue = Schedule::cue_preview(&mut pair, 1, MARK, 7, LAST).unwrap();
        assert!(Schedule::play_cue(&mut pair, cue.id, Speed::Half, LAST).is_err());
        let buffer = start_read(&mut pair);
        Schedule::cancel_cue(&mut pair, cue.id).unwrap();
        assert_eq!(pair[1].storage.delivery(MARK.start), Delivery::Retiring);
        pair[1].storage.complete(buffer, true);
        assert_eq!(pair[1].storage.delivery(MARK.start), Delivery::Recorded);
        let next = Schedule::cue_preview(&mut pair, 1, MARK, 6, LAST).unwrap();
        let buffer = start_read(&mut pair);
        pair[1].storage.complete(buffer, false);
        advance(&mut pair, next.still.at);
        assert_eq!(
            pair[1].on(Bus::Preview),
            Output::Miss { source: MARK.start }
        );
        assert!(Schedule::play_cue(&mut pair, next.id, Speed::Half, LAST).is_err());
        Schedule::cancel_cue(&mut pair, next.id).unwrap();
        pair[1].storage.assert_consistent();
    }

    #[test]
    fn requirement_overflow_keeps_residency_and_allows_retry() {
        use replay_engine::residency::MAX_FRAMES;
        let mut pair = std::array::from_fn(|_| Schedule::dual(MAX_FRAMES));
        let end = MAX_FRAMES as u64 / 2;
        advance(&mut pair, end);
        let mark = Schedule::mark(&mut pair, end, 50).unwrap();
        let programme = Clip {
            start: 0,
            end,
            at: end + 100,
            speed: Speed::Half,
        };
        pair[0].book(programme).unwrap();
        let cue = Schedule::cue_preview(&mut pair, 0, mark, 20, LAST).unwrap();
        advance(&mut pair, cue.still.at);
        let picture = pair[0].on(Bus::Preview);
        // The two moving ranges fill the plan before the still prefix.
        assert_eq!(
            Schedule::play_cue(&mut pair, cue.id, Speed::Half, LAST),
            Err("too many requirements")
        );
        assert_eq!(Schedule::active_cue(&pair), Some(cue));
        assert_eq!(pair[0].on(Bus::Preview), picture);
        assert_eq!(pair[0].timeline(Bus::Programme).next(), Some(programme));
        pair[0].storage.assert_consistent();
        pair[0].cancel(Bus::Programme, programme.at).unwrap();
        Schedule::play_cue(&mut pair, cue.id, Speed::Half, LAST).unwrap();
    }

    #[test]
    fn identical_rebooking_never_revives_transport_authority() {
        let mut pair = marked();
        let first = Schedule::cue_preview(&mut pair, 0, MARK, 7, LAST).unwrap();
        assert!(Schedule::cue_preview(&mut pair, 1, MARK, 7, LAST).is_err());
        Schedule::cancel_cue(&mut pair, first.id).unwrap();
        let second = Schedule::cue_preview(&mut pair, 0, MARK, 7, LAST).unwrap();
        assert_eq!(second.still, first.still);
        assert_ne!(second.id, first.id);
        assert!(Schedule::cancel_cue(&mut pair, first.id).is_err());
        pair[0].book(second.still).unwrap();
        assert_eq!(Schedule::active_cue(&pair), Some(second));
        Schedule::replace(&mut pair, Bus::Preview, 0, 0, second.still).unwrap();
        assert_eq!(Schedule::active_cue(&pair), None);
        assert!(
            Schedule::clear(&mut pair, Bus::Preview)
                .unwrap()
                .next()
                .is_some()
        );
        let third = Schedule::cue_preview(&mut pair, 1, MARK, 7, LAST).unwrap();
        assert_ne!(third.id, first.id);
        Schedule::replace(&mut pair, Bus::Preview, 1, 0, third.still).unwrap();
        assert_eq!(Schedule::active_cue(&pair), None);
        assert_eq!(pair[0].timeline(Bus::Programme).next(), Some(second.still));
    }

    #[test]
    fn exact_mark_required_and_successful_mark_edits_revoke_cue() {
        for edit in 0..3 {
            let mut pair = marked();
            let different = Hold { until: 23, ..MARK };
            pair[0].hold(different).unwrap();
            assert!(Schedule::cue_preview(&mut pair, 0, different, 7, LAST).is_err());
            assert!(Schedule::cue_preview(&mut pair, 0, MARK, 3, LAST).is_err());
            assert!(Schedule::cue_preview(&mut pair, 0, MARK, 7, 20).is_err());
            let cue = Schedule::cue_preview(&mut pair, 0, MARK, 7, LAST).unwrap();
            assert!(Schedule::revise_mark(&mut pair, MARK, Some(23)).is_err());
            assert_eq!(Schedule::active_cue(&pair), Some(cue));
            match edit {
                0 => Schedule::release_hold(&mut pair, 1, MARK).unwrap(),
                1 => Schedule::revise_mark(&mut pair, MARK, Some(24)).unwrap(),
                _ => {
                    Schedule::trim_mark(&mut pair, MARK, 2..5).unwrap();
                }
            }
            Schedule::mark_range(&mut pair, MARK).unwrap();
            assert_eq!(Schedule::active_cue(&pair), None);
            assert_eq!(pair[0].timeline(Bus::Preview).next(), Some(cue.still));
        }
    }
}
