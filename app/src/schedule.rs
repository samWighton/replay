//! Per-camera playout decisions. All times are session ticks.
#![forbid(unsafe_code)]

use replay_engine::residency::{Hold, MAX_HOLDS};
use replay_engine::residency::{
    MAX_FRAMES, MAX_READS, MAX_WRITES, READS, Requirement, Residency, WRITES, Window,
};

mod park;
pub use park::{Cue, MIN_CUE_TICKS};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Bus {
    Programme,
    Preview,
}

impl Bus {
    pub const ALL: [Self; 2] = [Self::Programme, Self::Preview];
}

const _: () = assert!(READS.is_multiple_of(Bus::ALL.len()));
// A delayed camera has three concurrent consumers: its continuous feed
// and up to two independent inserts. Include the due tick in each budget.
pub const FEED_TICKS: usize = 2;
pub const MAX_FEED_TICKS: usize = FEED_TICKS + MAX_READS - READS;
const INSERT_TICKS: usize = (READS - FEED_TICKS) / Bus::ALL.len();
const _: () = assert!(INSERT_TICKS >= 2);

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Speed {
    Normal,
    Half,
    Quarter,
    Freeze(std::num::NonZeroU16),
}

impl Speed {
    pub fn freeze(ticks: u64) -> Result<Self, &'static str> {
        u16::try_from(ticks)
            .ok()
            .and_then(std::num::NonZeroU16::new)
            .map(Self::Freeze)
            .ok_or("freeze must last 1 to 65535 ticks")
    }

    fn ticks_per_grain(self) -> u64 {
        match self {
            Self::Normal => 1,
            Self::Half => 2,
            Self::Quarter => 4,
            Self::Freeze(ticks) => u64::from(ticks.get()),
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Clip {
    pub start: u64,
    pub end: u64,
    pub at: u64,
    pub speed: Speed,
}

impl Clip {
    /// A still consumes one Grain regardless of the duration on air.
    pub fn freeze(source: u64, at: u64, ticks: u64) -> Result<Self, &'static str> {
        let speed = Speed::freeze(ticks)?;
        let clip = Self {
            start: source,
            end: source.checked_add(1).ok_or("source overflow")?,
            at,
            speed,
        };
        clip.finish().ok_or("presentation overflow")?;
        Ok(clip)
    }

    pub fn finish(self) -> Option<u64> {
        if matches!(self.speed, Speed::Freeze(_)) && self.end.checked_sub(self.start) != Some(1) {
            return None;
        }
        let duration = self
            .end
            .checked_sub(self.start)?
            .checked_mul(self.speed.ticks_per_grain())?;
        self.at.checked_add(duration)
    }

    // Roll edits keep the mapping on either side fixed, including the
    // phase of repeated frames. A boundary cannot bisect a repeated Grain.
    fn boundary(self, tick: u64) -> Result<u64, &'static str> {
        if matches!(self.speed, Speed::Freeze(_)) {
            return Err("cannot roll a freeze against a moving shot");
        }
        let span = self.speed.ticks_per_grain();
        let delta = tick.abs_diff(self.at);
        if !delta.is_multiple_of(span) {
            return Err("cut would split a repeated grain");
        }
        if tick < self.at {
            self.start.checked_sub(delta / span)
        } else {
            self.start.checked_add(delta / span)
        }
        .ok_or("source boundary out of range")
    }

    fn source(self, tick: u64) -> Option<u64> {
        self.start
            .checked_add(tick.checked_sub(self.at)? / self.speed.ticks_per_grain())
            .filter(|&s| s < self.end)
    }

    fn excerpt(self, start: u64, end: u64) -> Result<Self, &'static str> {
        assert!(self.at <= start && start < end && end <= exclusive_end(self));
        if matches!(self.speed, Speed::Freeze(_)) {
            return Self::freeze(self.start, start, end - start);
        }
        let clip = Self {
            start: self.boundary(start)?,
            end: self.boundary(end)?,
            at: start,
            speed: self.speed,
        };
        assert_eq!(clip.finish(), Some(end));
        Ok(clip)
    }

    /// Earliest interior cut at or after `from` that preserves cadence.
    /// Both pieces must be nonempty. Stills can be split at any tick.
    pub fn next_split(self, from: u64) -> Option<u64> {
        let step = match self.speed {
            Speed::Freeze(_) => 1,
            speed => speed.ticks_per_grain(),
        };
        let offset = from
            .saturating_sub(self.at)
            .max(1)
            .checked_next_multiple_of(step)?;
        let cut = self.at.checked_add(offset)?;
        (cut < self.finish()?).then_some(cut)
    }

    fn split(self, cut: u64) -> Result<(Self, Self), &'static str> {
        if cut <= self.at || cut >= exclusive_end(self) {
            return Err("cut must be inside the shot");
        }
        Ok((
            self.excerpt(self.at, cut)?,
            self.excerpt(cut, exclusive_end(self))?,
        ))
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Output {
    Black,
    Frame { source: u64, buffer: usize },
    Miss { source: u64 },
}

pub const MAX_CLIPS: usize = 16;
pub const INSTANT_LEAD: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Promotion {
    WholeShots,
    Range,
}

/// Packed, chronologically sorted prefix. Copying a proposal has fixed cost.
#[derive(Clone, Copy)]
struct Timeline([Option<Clip>; MAX_CLIPS], Option<Clip>);

impl Timeline {
    fn iter(&self) -> impl Iterator<Item = Clip> + '_ {
        self.0.iter().flatten().copied()
    }

    fn insert(&mut self, clip: Clip) -> Result<(), &'static str> {
        if self.0[MAX_CLIPS - 1].is_some() {
            return Err("timeline full");
        }
        let i = self
            .0
            .partition_point(|item| item.is_some_and(|c| c.at < clip.at));
        self.0[i..].rotate_right(1);
        self.0[i] = Some(clip);
        Ok(())
    }

    fn remove(&mut self, at: u64) -> Result<Clip, &'static str> {
        let slot = self
            .iter()
            .position(|c| c.at == at)
            .ok_or("no clip at that tick")?;
        let clip = self.0[slot].take().expect("matched clip");
        self.0[slot..].rotate_left(1);
        Ok(clip)
    }

    fn expire(&mut self, next: u64) {
        // Keep only the mapping at the current cut. It owns no storage and
        // consumes no booking slot, but the incoming tick is still editable.
        self.1 = None;
        if self.0[0].is_some_and(|c| exclusive_end(c) <= next) {
            self.1 = self.0[0].take();
            self.0.rotate_left(1);
        }
    }

    fn outgoing(&self, tick: u64) -> Option<Clip> {
        self.iter()
            .chain(self.1)
            .find(|c| exclusive_end(*c) == tick)
    }

    fn revise_outgoing(&mut self, clip: Clip, next: u64) -> Result<(), &'static str> {
        if self.1.is_some_and(|c| c.at == clip.at) {
            self.1 = None;
        } else {
            self.remove(clip.at)?;
        }
        self.retain_outgoing(clip, next)
    }

    // A live split at `next` has the same editable boundary as a shot
    // that just finished naturally. Never subscribe to its aired prefix.
    fn retain_outgoing(&mut self, clip: Clip, next: u64) -> Result<(), &'static str> {
        let end = exclusive_end(clip);
        assert!(end >= next);
        if end == next {
            self.1 = Some(clip);
            Ok(())
        } else {
            self.insert(clip)
        }
    }
}

pub struct Schedule {
    next: u64,
    capture_lag: u64,
    publication_offset: usize,
    pub storage: Residency,
    clips: [Timeline; 2],
    preview_edits: u64,
    cue: Option<Cue>,
    // The first camera issues IDs for both angles, including same-tick re-cues.
    last_cue_id: u64,
    lookahead: u64,
    plan: Vec<Requirement>,
    delay: usize,
    frames: usize,
}

impl Schedule {
    pub fn new(frames: usize) -> Self {
        Self::with_storage(Residency::new(frames), frames)
    }

    fn with_storage(storage: Residency, frames: usize) -> Self {
        Self {
            next: 0,
            capture_lag: 0,
            publication_offset: 0,
            storage,
            clips: [Timeline([None; MAX_CLIPS], None); 2],
            preview_edits: 0,
            cue: None,
            last_cue_id: 0,
            lookahead: READS as u64,
            plan: Vec::with_capacity(MAX_FRAMES),
            delay: 0,
            frames,
        }
    }

    pub fn dual(frames: usize) -> Self {
        let mut s = Self::new(frames);
        s.lookahead /= Bus::ALL.len() as u64;
        s
    }

    /// Both camera partitions follow the live edge, regardless of selection.
    /// Keep enough history for every delay tick plus concurrent writes.
    pub fn delayed(frames: usize, delay: usize) -> Result<Self, &'static str> {
        if delay == 0 {
            return Err("delay must be at least two ticks");
        }
        Self::configured(frames, true, delay, WRITES, FEED_TICKS)
    }

    pub fn configured(
        frames: usize,
        dual: bool,
        delay: usize,
        writes: usize,
        feed_ticks: usize,
    ) -> Result<Self, &'static str> {
        if !(WRITES..=MAX_WRITES).contains(&writes)
            || !(FEED_TICKS..=MAX_FEED_TICKS).contains(&feed_ticks)
            || (feed_ticks != FEED_TICKS && feed_ticks > delay)
            || !(writes + 1..=MAX_FRAMES).contains(&frames)
            || (delay != 0 && (!dual || !(2..=frames - writes).contains(&delay)))
        {
            return Err("invalid capture partition or delay");
        }
        let reads = READS + feed_ticks - FEED_TICKS;
        let mut s = Self::with_storage(Residency::with_buffers(frames, writes, reads), frames);
        s.delay = delay;
        if delay > 0 {
            s.lookahead = INSERT_TICKS as u64;
        } else if dual {
            s.lookahead /= Bus::ALL.len() as u64;
        }
        Ok(s)
    }

    pub fn next(&self) -> u64 {
        self.next
    }

    /// Only pictures between scheduled HQ publication and presentation
    /// can occupy the sliding disk reservation. Keep all sampling slack.
    pub fn external(
        frames: usize,
        dual: bool,
        delay: usize,
        writes: usize,
        feed_ticks: usize,
        offset: usize,
        lag: u64,
    ) -> Result<Self, &'static str> {
        if lag <= offset as u64
            || lag > MAX_FRAMES as u64
            || delay > MAX_FRAMES
            || (delay != 0 && (delay as u64) < lag + 2)
        {
            return Err("invalid external timing");
        }
        let mut s = Self::configured(
            frames,
            dual,
            delay.saturating_sub(offset),
            writes,
            feed_ticks,
        )?;
        s.delay = delay;
        s.publication_offset = if delay == 0 { 0 } else { offset };
        Ok(s.with_capture_lag(lag))
    }

    fn feed_span(&self) -> usize {
        self.delay - self.publication_offset
    }
    fn protection_limit(&self) -> usize {
        self.frames - self.storage.write_capacity() - self.feed_span()
    }
    fn feed_window(&self) -> std::ops::Range<u64> {
        self.next.saturating_sub(self.delay as u64)
            ..self.next.saturating_sub(self.publication_offset as u64)
    }

    pub fn with_capture_lag(mut self, lag: u64) -> Self {
        assert_eq!(self.next, 0);
        assert!(lag <= MAX_FRAMES as u64);
        assert!(self.publication_offset == 0 || lag > self.publication_offset as u64);
        assert!(self.delay == 0 || self.delay as u64 >= lag + 2);
        self.capture_lag = lag;
        self
    }
    pub fn capture_lag(&self) -> u64 {
        self.capture_lag
    }

    fn recent_end(&self) -> Result<u64, &'static str> {
        let end = self
            .storage
            .newest()
            .ok_or("no complete frames")?
            .checked_add(1)
            .ok_or("source overflow")?;
        let expected = self.next.saturating_sub(self.capture_lag);
        // Extra write capacity absorbs stalls, not older instant replays.
        if end > expected || expected - end > 4 {
            return Err("recording is too far behind");
        }
        Ok(end)
    }

    pub fn book(&mut self, clip: Clip) -> Result<(), &'static str> {
        self.book_on(Bus::Programme, clip)
    }

    pub fn timeline(&self, bus: Bus) -> impl Iterator<Item = Clip> + '_ {
        self.clips[bus as usize].iter()
    }

    /// First tick outside the contiguous block containing `current`.
    /// Walk the two sorted timelines once, regardless of freeze duration.
    pub fn block_finish(schedules: &[Self], bus: Bus, current: Clip) -> u64 {
        assert!((1..=2).contains(&schedules.len()));
        let mut end = exclusive_end(current);
        let mut slots = [0; 2];
        for (camera, schedule) in schedules.iter().enumerate() {
            slots[camera] = schedule.clips[bus as usize]
                .0
                .partition_point(|c| c.is_some_and(|clip| clip.at < end));
        }
        for _ in 0..MAX_CLIPS * schedules.len() {
            let mut adjacent = false;
            for (camera, schedule) in schedules.iter().enumerate() {
                let line = &schedule.clips[bus as usize].0;
                if let Some(Some(clip)) = line.get(slots[camera])
                    && clip.at == end
                {
                    end = exclusive_end(*clip);
                    slots[camera] += 1;
                    adjacent = true;
                    break;
                }
            }
            if !adjacent {
                return end;
            }
        }
        unreachable!("current clip occupies at least one timeline slot")
    }

    pub fn hold(&mut self, h: Hold) -> Result<(), &'static str> {
        if self.storage.holds().contains(&h) {
            return Ok(());
        }
        self.storage.hold(h)?;
        if self.delay != 0 && self.reservations(&self.clips, true) > self.protection_limit() {
            self.storage.release(h).expect("just inserted hold");
            return Err("insufficient delayed-playout capacity");
        }
        Ok(())
    }

    /// Anchor to the most recent capture, not the current delayed selection.
    /// Leave three ticks for retrieval before the first presentation.
    pub fn instant(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        frames: u64,
        speed: Speed,
    ) -> Result<Clip, &'static str> {
        let schedule = schedules.get(camera).ok_or("requires --dual")?;
        let end = schedule.recent_end()?;
        Self::instant_ending(schedules, bus, camera, frames, speed, end)
    }

    /// Replay one angle of the elapsed delayed feed without requiring a mark.
    pub fn instant_feed(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        frames: u64,
        speed: Speed,
    ) -> Result<Clip, &'static str> {
        let end = Self::feed_end(schedules)?;
        Self::instant_ending(schedules, bus, camera, frames, speed, end)
    }

    /// Replay the same elapsed interval twice, atomically switching angles.
    pub fn double_feed(
        schedules: &mut [Self],
        bus: Bus,
        cameras: [usize; 2],
        frames: u64,
        speed: Speed,
    ) -> Result<[Clip; 2], &'static str> {
        let end = Self::feed_end(schedules)?;
        let [a, b] = cameras;
        if a == b || matches!(speed, Speed::Freeze(_)) {
            return Err("expected two distinct angles at a moving speed");
        }
        let first = Self::instant_clip(schedules, a, frames, speed, end)?;
        let second = Clip {
            at: first.finish().ok_or("invalid output interval")?,
            ..first
        };
        Self::sequence(schedules, bus, &[(a, first), (b, second)])?;
        Ok([first, second])
    }

    fn instant_ending(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        frames: u64,
        speed: Speed,
        end: u64,
    ) -> Result<Clip, &'static str> {
        let clip = Self::instant_clip(schedules, camera, frames, speed, end)?;
        Self::sequence(schedules, bus, &[(camera, clip)])?;
        Ok(clip)
    }

    fn instant_clip(
        schedules: &[Self],
        camera: usize,
        frames: u64,
        speed: Speed,
        end: u64,
    ) -> Result<Clip, &'static str> {
        let schedule = schedules.get(camera).ok_or("requires --dual")?;
        Ok(Clip {
            start: end
                .checked_sub(frames)
                .ok_or("insufficient recorded history")?,
            end,
            at: schedule
                .next
                .checked_add(INSTANT_LEAD)
                .ok_or("presentation overflow")?,
            speed,
        })
    }

    /// The same exact hold (including expiry) must exist on every angle.
    pub fn shared_marks(schedules: &[Self]) -> impl Iterator<Item = Hold> + '_ {
        let [first, others @ ..] = schedules else {
            unreachable!("at least one camera")
        };
        first
            .storage
            .holds()
            .iter()
            .copied()
            .filter(move |h| others.iter().all(|s| s.storage.holds().contains(h)))
    }

    /// Book a live mark without consuming it. Once accepted, the insert
    /// owns its own storage requirements even if the mark expires.
    pub fn recall(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        mark: Hold,
        speed: Speed,
    ) -> Result<Clip, &'static str> {
        if !Self::shared_marks(schedules).any(|h| h == mark) {
            return Err("mark no longer present on all cameras");
        }
        let frames = mark.end.checked_sub(mark.start).ok_or("invalid mark")?;
        Self::instant_ending(schedules, bus, camera, frames, speed, mark.end)
    }

    /// Protect a single source interval across all angles in this turn.
    /// Never search past a gap for an older, unrelated highlight.
    pub fn mark(schedules: &mut [Self], frames: u64, ttl: u64) -> Result<Hold, &'static str> {
        assert!((1..=2).contains(&schedules.len()));
        let next = schedules[0].next;
        let mut end = next;
        for s in schedules.iter() {
            assert_eq!(s.next, next);
            assert_eq!(s.capture_lag, schedules[0].capture_lag);
            end = end.min(s.recent_end()?);
        }
        Self::mark_ending(schedules, end, frames, ttl)
    }

    /// Protect the last `frames` elapsed delayed-feed ticks on both angles,
    /// even when a replay insert obscured the underlying selection.
    pub fn mark_feed(schedules: &mut [Self], frames: u64, ttl: u64) -> Result<Hold, &'static str> {
        let end = Self::feed_end(schedules)?;
        Self::mark_ending(schedules, end, frames, ttl)
    }

    /// Exclusive source boundary of the elapsed underlying delayed feed.
    pub fn feed_end(schedules: &[Self]) -> Result<u64, &'static str> {
        let [a, b] = schedules else {
            return Err("requires delayed mode");
        };
        assert_eq!(a.delay, b.delay);
        assert_eq!(a.next, b.next);
        if a.delay == 0 {
            return Err("requires delayed mode");
        }
        a.next.checked_sub(a.delay as u64).ok_or("feed not started")
    }

    fn mark_ending(
        schedules: &mut [Self],
        end: u64,
        frames: u64,
        ttl: u64,
    ) -> Result<Hold, &'static str> {
        let next = schedules[0].next;
        let h = Hold {
            start: end
                .checked_sub(frames)
                .ok_or("insufficient recorded history")?,
            end,
            until: next.checked_add(ttl).ok_or("expiry overflow")?,
        };
        Self::mark_range(schedules, h)
    }

    /// Recheck an operator-selected interval on every camera, even if
    /// coverage has changed since the last common snapshot.
    pub fn mark_range(schedules: &mut [Self], h: Hold) -> Result<Hold, &'static str> {
        assert!((1..=2).contains(&schedules.len()));
        let [first, rest @ ..] = schedules else {
            unreachable!()
        };
        let existing = first.storage.holds().contains(&h);
        first.hold(h)?;
        if let Some(second) = rest.first_mut()
            && let Err(e) = second.hold(h)
        {
            if !existing {
                first.storage.release(h).expect("just inserted hold")
            }
            return Err(e);
        }
        Ok(h)
    }

    pub fn trim_mark(
        schedules: &mut [Self],
        old: Hold,
        range: std::ops::Range<u64>,
    ) -> Result<Hold, &'static str> {
        let new = match schedules {
            [a] => a.storage.trim_hold(None, old, range),
            [a, b] => a.storage.trim_hold(Some(&mut b.storage), old, range),
            _ => unreachable!("one or two cameras"),
        }?;
        Self::invalidate_mark(schedules, old);
        Ok(new)
    }

    pub fn revise_mark(
        schedules: &mut [Self],
        old: Hold,
        until: Option<u64>,
    ) -> Result<(), &'static str> {
        match schedules {
            [a] => a.storage.revise_hold(None, old, until),
            [a, b] => a.storage.revise_hold(Some(&mut b.storage), old, until),
            _ => unreachable!("one or two cameras"),
        }?;
        Self::invalidate_mark(schedules, old);
        Ok(())
    }

    // Reserve the full sliding delay even if it currently overlaps a hold
    // or an insert. Union the fixed ranges so held clips can still be aired.
    fn check_delay_budget(&self, proposed: &[Timeline; 2]) -> Result<(), &'static str> {
        if self.delay == 0 {
            return Ok(());
        }
        let limit = self.protection_limit();
        let used = self.reservations(proposed, true);
        // A late feed read can age out of the sliding range. Let the
        // clock and reductions proceed, but never increase the overage.
        if used > limit
            && (self.reservations(proposed, false) > limit
                || used > self.reservations(&self.clips, true))
        {
            return Err("insufficient delayed-playout capacity");
        }
        Ok(())
    }

    pub fn additional_frames(&self) -> usize {
        self.headroom(None)
    }

    /// Longest suffix of a committed feed run that fits the disk budget.
    /// Output conflicts and delivery-window admission are separate checks.
    pub fn protectable_suffix(&self, run: std::ops::Range<u64>) -> u64 {
        let limit = self.protection_limit();
        let used = self.reservations(&self.clips, true);
        let mut high = run.end.saturating_sub(run.start).min(self.frames as u64);
        let mut low = high.min(limit.saturating_sub(used) as u64);
        // Adding earlier ticks cannot reduce the union. Mirror the late
        // read exception in check_delay_budget without changing either plan.
        while low < high {
            let length = low + (high - low).div_ceil(2);
            let extra = Some((run.end - length, run.end));
            if self.count_reserved(&self.clips, true, None, extra) <= used.max(limit)
                && (used <= limit || self.count_reserved(&self.clips, false, None, extra) <= limit)
            {
                low = length;
            } else {
                high = length - 1;
            }
        }
        low
    }

    /// Snapshot headroom after releasing one exact hold. Reads and all
    /// independently booked portions of that interval still count.
    pub fn additional_frames_without(&self, hold: Hold) -> usize {
        assert!(self.storage.holds().contains(&hold));
        self.headroom(Some(hold))
    }

    fn headroom(&self, omitted: Option<Hold>) -> usize {
        self.protection_limit().saturating_sub(self.count_reserved(
            &self.clips,
            true,
            omitted,
            None,
        ))
    }

    fn reservations(&self, proposed: &[Timeline; 2], include_reads: bool) -> usize {
        self.count_reserved(proposed, include_reads, None, None)
    }

    fn count_reserved(
        &self,
        proposed: &[Timeline; 2],
        include_reads: bool,
        omitted: Option<Hold>,
        extra: Option<(u64, u64)>,
    ) -> usize {
        let mut ranges = [(0, 0); 2 * MAX_CLIPS + MAX_HOLDS + 1];
        let mut n = 0;
        if let Some(range) = extra {
            ranges[n] = range;
            n += 1;
        }
        for h in self.storage.holds() {
            if Some(*h) == omitted {
                continue;
            }
            ranges[n] = (h.start, h.end);
            n += 1;
        }
        for c in proposed.iter().flat_map(Timeline::iter) {
            let start = c.start + self.next.saturating_sub(c.at) / c.speed.ticks_per_grain();
            ranges[n] = (start, c.end);
            n += 1;
        }
        ranges[..n].sort_unstable();
        let mut end = 0;
        let mut total = 0;
        for &(a, b) in &ranges[..n] {
            total += b.saturating_sub(a.max(end));
            end = end.max(b);
        }
        if include_reads {
            let feed = self.feed_window();
            for source in self.storage.pending_reads() {
                if !feed.contains(&source)
                    && !ranges[..n].iter().any(|&(a, b)| (a..b).contains(&source))
                {
                    total += 1
                }
            }
        }
        usize::try_from(total).expect("bounded requirements")
    }

    /// Interrupt all inserts on this bus at the next unpublished tick, even
    /// mid-repeat. Return the removed bookings only after both plans commit.
    pub fn clear(
        schedules: &mut [Self],
        bus: Bus,
    ) -> Result<impl Iterator<Item = (usize, Clip)> + use<>, &'static str> {
        Self::clear_inserts(schedules, bus, None)
    }

    /// With an expected return tick, interrupt only the contiguous block
    /// covering `next`. Validate both cameras before changing either plan.
    pub fn clear_inserts(
        schedules: &mut [Self],
        bus: Bus,
        expected_return: Option<u64>,
    ) -> Result<impl Iterator<Item = (usize, Clip)> + use<>, &'static str> {
        assert!((1..=2).contains(&schedules.len()));
        let index = bus as usize;
        if index >= schedules.len() {
            return Err("requires --dual");
        }
        let next = schedules[0].next;
        if let Some(end) = expected_return {
            let current = schedules
                .iter()
                .filter_map(|s| s.clips[index].0[0])
                .find(|c| c.at <= next)
                .ok_or("no current insert")?;
            if Self::block_finish(schedules, bus, current) != end {
                return Err("replay return tick changed");
            }
            Self::check_block_edit(schedules, bus, end)?;
        }
        let empty = Timeline([None; MAX_CLIPS], None);
        let mut removed = [empty; 2];
        let mut proposed = [[empty; 2]; 2];
        for (camera, s) in schedules.iter().enumerate() {
            assert_eq!(s.next, schedules[0].next);
            proposed[camera] = s.clips;
            let line = &mut proposed[camera][index];
            let count = line.0.partition_point(|slot| {
                slot.is_some_and(|c| c.at < expected_return.unwrap_or(u64::MAX))
            });
            removed[camera].0[..count].copy_from_slice(&line.0[..count]);
            line.0.copy_within(count.., 0);
            line.0[MAX_CLIPS - count..].fill(None);
            line.1 = None;
        }
        if schedules.len() == 1 {
            schedules[0].apply(proposed[0])?;
        } else {
            Self::apply_pair(schedules, 0, proposed[0], proposed[1])?;
        }
        Ok(removed
            .into_iter()
            .enumerate()
            .flat_map(|(i, line)| line.0.into_iter().flatten().map(move |clip| (i, clip))))
    }

    pub fn cancel(&mut self, bus: Bus, at: u64) -> Result<Clip, &'static str> {
        if at < self.next {
            return Err("clip already started");
        }
        let mut proposed = self.clips;
        let clip = proposed[bus as usize].remove(at)?;
        self.apply(proposed)?;
        Ok(clip)
    }

    /// Trim a shot's tail without shifting later decisions. The previously
    /// published prefix may already have rolled off disk.
    pub fn trim(&mut self, bus: Bus, at: u64, until: u64) -> Result<Clip, &'static str> {
        if until < self.next {
            return Err("out point already aired");
        }
        let mut proposed = self.clips;
        let timeline = &mut proposed[bus as usize];
        let mut clip = timeline.remove(at)?;
        if until <= at || until >= exclusive_end(clip) {
            return Err("out point must be inside the shot");
        }
        if matches!(clip.speed, Speed::Freeze(_)) {
            clip = Clip::freeze(clip.start, at, until - at)?;
        } else {
            clip.end = clip.boundary(until)?;
        }
        assert_eq!(clip.finish(), Some(until));
        timeline.retain_outgoing(clip, self.next)?;
        self.apply(proposed)?;
        Ok(clip)
    }

    pub fn conflicts(&self, bus: Bus, clip: Clip) -> bool {
        self.clips[bus as usize].iter().any(|current| {
            current.at < clip.finish().unwrap_or(u64::MAX) && clip.at < exclusive_end(current)
        })
    }

    pub fn book_on(&mut self, bus: Bus, clip: Clip) -> Result<(), &'static str> {
        self.validate(clip)?;
        if self.conflicts(bus, clip) {
            return Err("output overlap");
        }
        let mut proposed = self.clips;
        proposed[bus as usize].insert(clip)?;
        self.apply(proposed)
    }

    /// Admit a contiguous sequence in one transaction. Each shot must
    /// abut its predecessor, so only existing bookings can conflict.
    pub fn sequence(
        schedules: &mut [Self],
        bus: Bus,
        shots: &[(usize, Clip)],
    ) -> Result<(), &'static str> {
        assert!((1..=2).contains(&schedules.len()));
        if bus as usize >= schedules.len() {
            return Err("requires --dual");
        }
        if shots.is_empty() || shots.len() > MAX_CLIPS {
            return Err("invalid sequence length");
        }
        if let &[(camera, clip)] = shots {
            if schedules
                .iter()
                .enumerate()
                .any(|(i, s)| i != camera && s.conflicts(bus, clip))
            {
                return Err("output overlap");
            }
            return schedules
                .get_mut(camera)
                .ok_or("requires --dual")?
                .book_on(bus, clip);
        }
        let mut proposed = [schedules[0].clips, schedules[0].clips];
        if let Some(b) = schedules.get(1) {
            proposed[1] = b.clips
        }
        let mut next = shots[0].1.at;
        for &(camera, clip) in shots {
            if clip.at != next {
                return Err("sequence is not contiguous");
            }
            schedules
                .get(camera)
                .ok_or("requires --dual")?
                .validate(clip)?;
            if schedules.iter().any(|s| s.conflicts(bus, clip)) {
                return Err("output overlap");
            }
            proposed[camera][bus as usize].insert(clip)?;
            next = exclusive_end(clip);
        }
        if schedules.len() == 1 {
            return schedules[0].apply(proposed[0]);
        }
        Self::apply_pair(schedules, 0, proposed[0], proposed[1])
    }

    /// Copy whole, contiguous preview shots. Return the committed programme
    /// decisions in presentation order so the caller can report each edit.
    pub fn promote(
        schedules: &mut [Self],
        start: u64,
        end: u64,
        at: u64,
    ) -> Result<impl Iterator<Item = (usize, Clip)> + use<>, &'static str> {
        Self::copy_preview(schedules, start, end, at, Promotion::WholeShots)
    }

    /// Copy an unpublished preview interval. Range mode permits cropping
    /// the outer shots, but never changes the phase of a repeated Grain.
    pub fn copy_preview(
        schedules: &mut [Self],
        start: u64,
        end: u64,
        at: u64,
        mode: Promotion,
    ) -> Result<impl Iterator<Item = (usize, Clip)> + use<>, &'static str> {
        if schedules.len() != 2 {
            return Err("requires --dual");
        }
        if start >= end || start < schedules[0].next() {
            return Err("expected an upcoming preview range");
        }
        let find = |tick| {
            schedules
                .iter()
                .enumerate()
                .find_map(|(camera, s)| {
                    s.timeline(Bus::Preview)
                        .find(|clip| clip.at <= tick && tick < exclusive_end(*clip))
                        .map(|clip| (camera, clip))
                })
                .ok_or("expected contiguous preview clips")
        };
        let mut shots = [find(start)?; MAX_CLIPS];
        let mut cursor = start;
        for i in 0..MAX_CLIPS {
            let (camera, clip) = find(cursor)?;
            let finish = exclusive_end(clip).min(end);
            let clip = match mode {
                Promotion::WholeShots if cursor != clip.at || finish != exclusive_end(clip) => {
                    return Err("range splits a preview clip");
                }
                Promotion::WholeShots => clip,
                Promotion::Range => clip.excerpt(cursor, finish)?,
            };
            let target = at
                .checked_add(cursor - start)
                .ok_or("presentation overflow")?;
            shots[i] = (camera, Clip { at: target, ..clip });
            cursor = finish;
            if cursor == end {
                Self::sequence(schedules, Bus::Programme, &shots[..=i])?;
                return Ok(shots.into_iter().take(i + 1));
            }
        }
        Err("too many preview clips")
    }

    fn validate(&self, clip: Clip) -> Result<(), &'static str> {
        let length = clip.end.checked_sub(clip.start).ok_or("reversed range")?;
        if length == 0 || length > self.plan.capacity() as u64 {
            return Err("invalid length");
        }
        if clip.at < self.next() || clip.finish().is_none() {
            return Err("invalid presentation time");
        }
        // This CLI only books recorded footage. Storage also supports gaps.
        if !self.storage.recorded(clip.start..clip.end) {
            return Err("range is not fully recorded");
        }
        Ok(())
    }

    /// Split a named insert and take its remaining pictures from the other
    /// camera. Only the suffix needs to be available on the incoming angle.
    pub fn angle(
        schedules: &mut [Self],
        bus: Bus,
        from: usize,
        at: u64,
        cut: u64,
    ) -> Result<(Clip, Clip), &'static str> {
        if schedules.len() != 2 || from >= 2 {
            return Err("requires --dual");
        }
        let next = schedules[from].next;
        let to = 1 - from;
        assert_eq!(next, schedules[to].next);
        if cut < next {
            return Err("cut already aired");
        }
        let index = bus as usize;
        let mut first = schedules[from].clips;
        let old = first[index].remove(at)?;
        let (left, right) = old.split(cut)?;
        schedules[to].validate(right)?;
        if schedules[to].conflicts(bus, right) {
            return Err("output overlap");
        }
        first[index].retain_outgoing(left, next)?;
        let mut second = schedules[to].clips;
        second[index].insert(right)?;
        Self::apply_pair(schedules, from, first, second)?;
        Ok((left, right))
    }

    /// Replace one moving Grain with a timed still, resuming the original
    /// cadence on the following Grain. Commit all parts or none.
    pub fn pause(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        at: u64,
        cut: u64,
        duration: u64,
        last_tick: u64,
    ) -> Result<(Clip, Clip, Option<Clip>), &'static str> {
        if camera >= schedules.len() || bus as usize >= schedules.len() {
            return Err("requires --dual");
        }
        let next = schedules[camera].next;
        if cut < next {
            return Err("cut already aired");
        }
        let mut proposal = schedules[camera].clips;
        let timeline = &mut proposal[bus as usize];
        let old = timeline.remove(at)?;
        if matches!(old.speed, Speed::Freeze(_)) || duration <= old.speed.ticks_per_grain() {
            return Err("pause must extend a moving grain");
        }
        let (left, right) = old.split(cut)?;
        let still = Clip::freeze(right.start, cut, duration)?;
        let resume = (still.end < right.end).then(|| Clip {
            start: still.end,
            at: exclusive_end(still),
            ..right
        });
        Self::check_extension(schedules, bus, old, resume.unwrap_or(still), last_tick)?;
        timeline.retain_outgoing(left, next)?;
        timeline.insert(still)?;
        if let Some(shot) = resume {
            timeline.insert(shot)?;
        }
        schedules[camera].apply(proposal)?;
        Ok((left, still, resume))
    }

    /// Find the moving shot eligible for an early resume on this camera.
    pub fn continuation(&self, bus: Bus, still: Clip) -> Option<Clip> {
        if !matches!(still.speed, Speed::Freeze(_)) {
            return None;
        }
        let at = still.finish()?;
        self.timeline(bus).find(|shot| {
            shot.at == at && shot.start == still.end && !matches!(shot.speed, Speed::Freeze(_))
        })
    }

    /// Shorten a freeze and bring its contiguous moving suffix forward.
    /// The old resume point is a precondition, not a search hint.
    pub fn resume(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        at: u64,
        old: u64,
        new: u64,
    ) -> Result<(Clip, Clip), &'static str> {
        if new >= old {
            return Err("expected an earlier resume tick");
        }
        Self::move_resume(schedules, bus, camera, at, old, new, u64::MAX)
    }

    /// Lengthen a pause without moving any booking beyond its continuation.
    pub fn extend_pause(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        at: u64,
        old: u64,
        new: u64,
        last_tick: u64,
    ) -> Result<(Clip, Clip), &'static str> {
        if new <= old {
            return Err("expected a later resume tick");
        }
        Self::move_resume(schedules, bus, camera, at, old, new, last_tick)
    }

    fn move_resume(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        at: u64,
        old: u64,
        new: u64,
        last_tick: u64,
    ) -> Result<(Clip, Clip), &'static str> {
        if camera >= schedules.len() || bus as usize >= schedules.len() {
            return Err("requires --dual");
        }
        let schedule = &schedules[camera];
        if new < schedule.next || new <= at || old <= schedule.next {
            return Err("expected an unpublished resume tick and unexpired freeze");
        }
        let mut proposal = schedule.clips;
        let timeline = &mut proposal[bus as usize];
        let still = timeline.remove(at)?;
        if !matches!(still.speed, Speed::Freeze(_)) || exclusive_end(still) != old {
            return Err("no matching freeze");
        }
        let expected = schedule
            .continuation(bus, still)
            .ok_or("expected moving continuation on the next grain")?;
        let suffix = timeline.remove(old)?;
        assert_eq!(suffix, expected);
        let left = Clip::freeze(still.start, at, new - at)?;
        let right = Clip { at: new, ..suffix };
        Self::check_extension(schedules, bus, suffix, right, last_tick)?;
        assert_eq!(exclusive_end(right) - new, exclusive_end(suffix) - old);
        timeline.retain_outgoing(left, schedule.next)?;
        timeline.insert(right)?;
        schedules[camera].apply(proposal)?;
        Ok((left, right))
    }

    /// Change speed from a whole Grain boundary. The source out point
    /// stays fixed; only the output end moves, never neighbouring shots.
    pub fn retime(
        schedules: &mut [Self],
        bus: Bus,
        camera: usize,
        at: u64,
        cut: u64,
        speed: Speed,
        last_tick: u64,
    ) -> Result<(Clip, Clip), &'static str> {
        if camera >= schedules.len() || bus as usize >= schedules.len() {
            return Err("requires --dual");
        }
        let next = schedules[camera].next;
        if cut < next {
            return Err("cut already aired");
        }
        let mut proposal = schedules[camera].clips;
        let timeline = &mut proposal[bus as usize];
        let old = timeline.remove(at)?;
        if matches!(old.speed, Speed::Freeze(_)) || matches!(speed, Speed::Freeze(_)) {
            return Err("speed edits require moving shots");
        }
        if speed == old.speed {
            return Err("speed unchanged");
        }
        let (left, mut right) = old.split(cut)?;
        right.speed = speed;
        Self::check_extension(schedules, bus, old, right, last_tick)?;
        timeline.retain_outgoing(left, next)?;
        timeline.insert(right)?;
        schedules[camera].apply(proposal)?;
        Ok((left, right))
    }

    fn check_extension(
        schedules: &[Self],
        bus: Bus,
        old: Clip,
        right: Clip,
        last_tick: u64,
    ) -> Result<(), &'static str> {
        let end = right.finish().ok_or("presentation overflow")?;
        if end - 1 > last_tick {
            return Err("invalid output timestamp");
        }
        // Only the extension can conflict. The original shot's remaining
        // source range is already protected, including across a live edit.
        let previous_end = exclusive_end(old);
        if end > previous_end
            && schedules
                .iter()
                .any(|s| s.timeline(bus).any(|c| c.at >= previous_end && c.at < end))
        {
            return Err("output overlap");
        }
        Ok(())
    }

    /// Replace an upcoming shot in place. The occupied interval on the
    /// output must stay identical, so neither neighbouring cut can move.
    pub fn replace(
        schedules: &mut [Self],
        bus: Bus,
        from: usize,
        to: usize,
        clip: Clip,
    ) -> Result<(), &'static str> {
        if from >= schedules.len() || to >= schedules.len() || bus as usize >= schedules.len() {
            return Err("requires --dual");
        }
        let mut first = schedules[from].clips;
        let old = first[bus as usize].remove(clip.at)?;
        schedules[to].validate(clip)?;
        if clip.finish() != old.finish() {
            return Err("replacement must preserve output duration");
        }
        if from == to {
            first[bus as usize].insert(clip)?;
            schedules[from].apply(first)?;
            // Even a byte-identical replacement is a new booking.
            if bus == Bus::Preview && clip == old {
                let s = &mut schedules[from];
                s.preview_edits = s.preview_edits.wrapping_add(1);
                if s.cue.is_some_and(|cue| cue.still == old) {
                    s.cue = None;
                }
            }
            return Ok(());
        }
        if schedules[to].conflicts(bus, clip) {
            return Err("output overlap");
        }
        let mut second = schedules[to].clips;
        second[bus as usize].insert(clip)?;
        Self::apply_pair(schedules, from, first, second)
    }

    fn apply(&mut self, proposed: [Timeline; 2]) -> Result<(), &'static str> {
        self.prepare(&proposed)?;
        self.storage.replace(&self.plan)?;
        self.commit_clips(proposed);
        Ok(())
    }

    fn commit_clips(&mut self, proposed: [Timeline; 2]) {
        // Only committed changes to unpublished bookings count. Expiry in
        // advance() and the outgoing boundary cache are not operator edits.
        let preview = Bus::Preview as usize;
        if self.clips[preview].0 != proposed[preview].0 {
            self.preview_edits = self.preview_edits.wrapping_add(1);
        }
        self.clips = proposed;
        if let Some(cue) = self.cue
            && !self.timeline(Bus::Preview).any(|clip| clip == cue.still)
        {
            self.cue = None;
        }
    }

    fn prepare(&mut self, proposed: &[Timeline; 2]) -> Result<(), &'static str> {
        self.plan.clear();
        for timeline in proposed {
            let mut end = 0;
            for c in timeline.iter() {
                assert!(c.at >= end && c.start < c.end);
                end = exclusive_end(c);
                self.append(c, self.lookahead)?;
            }
        }
        if self.delay != 0 {
            self.check_delay_budget(proposed)?;
            if self.plan.len() > MAX_FRAMES - self.feed_span() {
                return Err("too many requirements");
            }
            let delay = self.delay as u64;
            let lead = self.feed_lookahead() - 1;
            let feed = self.feed_window();
            // Each feed Grain owns exactly one output tick. Check the
            // exclusive end once before filling the reserved suffix.
            feed.end.checked_add(delay).ok_or("feed time overflow")?;
            self.plan.extend(feed.map(|source| {
                let due = source + delay;
                Requirement {
                    source,
                    window: Window {
                        earliest: due.saturating_sub(lead),
                        deadline: Some(due),
                        expiry: due + 1,
                    },
                }
            }));
        }
        Ok(())
    }

    /// Move a contiguous cut, preserving the outer edit points. `old` is
    /// also a precondition: a stale edit must not move a different cut.
    pub fn roll(schedules: &mut [Self], bus: Bus, old: u64, new: u64) -> Result<(), &'static str> {
        assert!((1..=2).contains(&schedules.len()));
        if old.min(new) < schedules[0].next {
            return Err("cut already aired");
        }
        let index = bus as usize;
        let (from, mut left) = schedules
            .iter()
            .enumerate()
            .find_map(|(camera, s)| s.clips[index].outgoing(old).map(|c| (camera, c)))
            .ok_or("no adjacent cut at that tick")?;
        let (to, j, mut right) = schedules
            .iter()
            .enumerate()
            .find_map(|(camera, s)| {
                s.clips[index]
                    .iter()
                    .enumerate()
                    .find(|(_, c)| c.at == old)
                    .map(|(slot, c)| (camera, slot, c))
            })
            .ok_or("no adjacent cut at that tick")?;
        let finish = exclusive_end(right);
        if new <= left.at || new >= finish {
            return Err("cut must leave both clips nonempty");
        }
        if matches!(
            (left.speed, right.speed),
            (Speed::Freeze(_), Speed::Freeze(_))
        ) {
            // At the first unpublished tick the outgoing still may already
            // have lost its reservation. Recheck it before extending.
            if new > old && !schedules[from].storage.recorded(left.start..left.end) {
                return Err("extension is not fully recorded");
            }
            left = Clip::freeze(left.start, left.at, new - left.at)?;
            right = Clip::freeze(right.start, new, finish - new)?;
        } else {
            let left_end = left.boundary(new)?;
            let right_start = right.boundary(new)?;
            // Only the extension needs checking. Aired footage may be gone.
            let available = if new > old {
                schedules[from].storage.recorded(left.end..left_end)
            } else {
                schedules[to].storage.recorded(right_start..right.start)
            };
            if !available {
                return Err("extension is not fully recorded");
            }
            left.end = left_end;
            right.start = right_start;
            right.at = new;
        }
        assert_eq!(left.finish(), Some(new));
        assert_eq!(right.finish(), Some(finish));
        let mut first = schedules[from].clips;
        if from == to {
            first[index].0[j] = Some(right);
            first[index].revise_outgoing(left, schedules[from].next)?;
            return schedules[from].apply(first);
        }
        first[index].revise_outgoing(left, schedules[from].next)?;
        let mut second = schedules[to].clips;
        second[index].0[j] = Some(right);
        Self::apply_pair(schedules, from, first, second)
    }

    fn apply_pair(
        schedules: &mut [Self],
        from: usize,
        first: [Timeline; 2],
        second: [Timeline; 2],
    ) -> Result<(), &'static str> {
        let [a, b] = schedules else { unreachable!() };
        let (outgoing, incoming) = if from == 0 { (a, b) } else { (b, a) };
        outgoing.prepare(&first)?;
        incoming.prepare(&second)?;
        Residency::replace_pair(
            &mut outgoing.storage,
            &outgoing.plan,
            &mut incoming.storage,
            &incoming.plan,
        )?;
        outgoing.commit_clips(first);
        incoming.commit_clips(second);
        Ok(())
    }

    fn append(&mut self, clip: Clip, lookahead: u64) -> Result<(), &'static str> {
        let span = clip.speed.ticks_per_grain();
        let start = clip.start + self.next.saturating_sub(clip.at) / span;
        if clip.end - start > (MAX_FRAMES - self.plan.len()) as u64 {
            return Err("too many requirements");
        }
        for source in start..clip.end {
            let first = clip.at + (source - clip.start) * span;
            self.plan.push(Requirement {
                source,
                window: Window {
                    earliest: first.saturating_sub(lookahead - 1),
                    deadline: Some(first),
                    expiry: first + span,
                },
            });
        }
        Ok(())
    }

    pub fn output(&self) -> Output {
        self.on(Bus::Programme)
    }
    pub fn on(&self, bus: Bus) -> Output {
        let Some(source) = self.clips[bus as usize].0[0].and_then(|c| c.source(self.next())) else {
            return Output::Black;
        };
        self.picture(source)
    }

    fn picture(&self, source: u64) -> Output {
        match self.storage.ready(source) {
            Some(buffer) => Output::Frame { source, buffer },
            None => Output::Miss { source },
        }
    }

    fn feed_lookahead(&self) -> u64 {
        (self.storage.read_capacity() - INSERT_TICKS * Bus::ALL.len()) as u64
    }

    fn extend_feed(&mut self) -> bool {
        let range = self.feed_window();
        let Some(source) = range.end.checked_sub(1) else {
            return false;
        };
        let due = source + self.delay as u64;
        let window = Window {
            earliest: due.saturating_sub(self.feed_lookahead() - 1),
            deadline: Some(due),
            expiry: due + 1,
        };
        let offset = self.publication_offset as u64;
        // Independent insert windows expire on their existing schedule.
        // When they overlap, rebuild to remove stale opening times and
        // deadlines, including on the first tick after the final clip.
        if self.clips.iter().any(|t| t.0[0].is_some() || t.1.is_some()) {
            self.storage
                .extend_separate(offset, range.start, window)
                .is_ok()
        } else {
            self.storage
                .extend_elapsed(offset, range.start, window)
                .is_ok()
        }
    }

    /// Only advance after the programme writer has finished using the buffer.
    pub fn advance(&mut self) {
        self.next += 1;
        self.storage.advance_to(self.next);
        for timeline in &mut self.clips {
            timeline.expire(self.next);
        }
        if self
            .cue
            .is_some_and(|cue| exclusive_end(cue.still) <= self.next)
        {
            self.cue = None;
        }
        if self.delay != 0 && !self.extend_feed() {
            let clips = self.clips;
            self.prepare(&clips)
                .expect("delay budget reserved at admission");
            self.storage
                .slide_offset(&self.plan, self.publication_offset as u64)
                .expect("advance reserved delay");
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub camera: usize,
    pub at: u64,
}

/// A planned picture identity, independent of current storage readiness.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Decision {
    pub camera: usize,
    pub source: u64,
    pub insert: Option<Clip>,
}

/// Each bus has an underlying delayed camera selection. A scheduled clip
/// overrides it for its own duration, including any missed frames.
#[derive(Clone)]
pub struct Switcher {
    selected: [usize; 2],
    pending: [[Option<Cut>; MAX_CLIPS]; 2],
    preview_route_edits: u64,
    delay: usize,
}

impl Switcher {
    pub fn new(delay: usize) -> Self {
        Self {
            selected: [0, 1],
            pending: [[None; MAX_CLIPS]; 2],
            preview_route_edits: 0,
            delay,
        }
    }

    pub fn delay(&self) -> usize {
        self.delay
    }
    pub fn selected(&self, bus: Bus) -> usize {
        self.selected[bus as usize]
    }
    pub fn cuts(&self, bus: Bus) -> impl Iterator<Item = Cut> + '_ {
        self.pending[bus as usize].iter().flatten().copied()
    }

    /// Session-local guard for Preview block edits. The upper 63 bits count
    /// edits across both cameras and routing, including edits later undone.
    /// The low bit tracks the feed End would reveal, even under an insert.
    pub fn preview_revision(&self, schedules: &[Schedule]) -> u64 {
        let edits = schedules.iter().fold(self.preview_route_edits, |n, s| {
            n.wrapping_add(s.preview_edits)
        });
        (edits << 1) | self.planned_camera(Bus::Preview, schedules[0].next()) as u64
    }

    pub fn cut(&mut self, bus: Bus, cut: Cut, next: u64) -> Result<(), &'static str> {
        if self.delay == 0 {
            return Err("requires delayed mode");
        }
        if cut.camera >= 2 {
            return Err("unknown camera");
        }
        if cut.at < next {
            return Err("cut already aired");
        }
        let entries = &mut self.pending[bus as usize];
        let i = entries.partition_point(|c| c.is_some_and(|c| c.at < cut.at));
        if entries.get(i) == Some(&Some(cut)) {
            return Ok(());
        }
        if !entries
            .get(i)
            .is_some_and(|c| c.is_some_and(|c| c.at == cut.at))
        {
            if entries[MAX_CLIPS - 1].is_some() {
                return Err("cut queue full");
            }
            entries[i..].rotate_right(1);
        }
        entries[i] = Some(cut);
        if bus == Bus::Preview {
            self.preview_route_edits = self.preview_route_edits.wrapping_add(1);
        }
        Ok(())
    }

    /// Change only the current replay's return, without replacing a queued cut.
    pub fn return_cut(
        &mut self,
        schedules: &[Schedule],
        bus: Bus,
        cut: Cut,
    ) -> Result<(), &'static str> {
        use replay_engine::residency::Delivery;
        if self.delay == 0 || schedules.len() != 2 {
            return Err("requires delayed mode");
        }
        let next = schedules[0].next();
        let current = self
            .decision(schedules, bus, next)
            .and_then(|d| d.insert)
            .ok_or("no current replay")?;
        if Schedule::block_finish(schedules, bus, current) != cut.at {
            return Err("replay return changed");
        }
        Schedule::check_block_edit(schedules, bus, cut.at)?;
        if self.cuts(bus).any(|c| c.at == cut.at) {
            return Err("another cut occupies that tick");
        }
        let feed = self
            .underlying(bus, cut.at)
            .ok_or("no delayed feed at return")?;
        if cut.camera != 1 - feed.camera {
            return Err("expected alternate return camera");
        }
        if !matches!(
            schedules[cut.camera].storage.delivery(feed.source),
            Delivery::Recorded | Delivery::Reading | Delivery::Ready
        ) {
            return Err("alternate return grain not available");
        }
        self.cut(bus, cut, next)
    }

    /// Remove a specific pending selection, or retime it without overwriting
    /// a neighbouring decision. The source is part of the precondition.
    pub fn revise(
        &mut self,
        bus: Bus,
        old: Cut,
        new: Option<u64>,
        next: u64,
    ) -> Result<(), &'static str> {
        if self.delay == 0 {
            return Err("requires delayed mode");
        }
        if old.at < next {
            return Err("cut already aired");
        }
        let mut proposal = self.clone();
        let entries = &mut proposal.pending[bus as usize];
        let i = entries
            .iter()
            .position(|entry| *entry == Some(old))
            .ok_or("no matching pending cut")?;
        if new == Some(old.at) {
            return Ok(());
        }
        entries[i] = None;
        entries[i..].rotate_left(1);
        if let Some(at) = new {
            if proposal.cuts(bus).any(|c| c.at == at) {
                return Err("another cut occupies that tick");
            }
            proposal.cut(bus, Cut { at, ..old }, next)?;
        } else if bus == Bus::Preview {
            proposal.preview_route_edits = proposal.preview_route_edits.wrapping_add(1);
        }
        *self = proposal;
        Ok(())
    }

    /// Exchange the current underlying programme and preview selections
    /// on the next output tick. Clip inserts are independent of routing.
    pub fn take(&mut self, next: u64) -> Result<(), &'static str> {
        self.take_at(next, next)
    }

    fn planned_camera(&self, bus: Bus, tick: u64) -> usize {
        self.cuts(bus)
            .take_while(|c| c.at <= tick)
            .last()
            .map_or(self.selected(bus), |c| c.camera)
    }

    /// Snapshot the planned routes as two ordinary cuts. Resolve both
    /// against the original queues, never the partially edited proposal.
    pub fn take_at(&mut self, at: u64, next: u64) -> Result<(), &'static str> {
        let mut proposal = self.clone();
        for (bus, other) in [
            (Bus::Programme, Bus::Preview),
            (Bus::Preview, Bus::Programme),
        ] {
            if self.cuts(bus).any(|cut| cut.at == at) {
                return Err("another cut occupies that tick");
            }
            proposal.cut(
                bus,
                Cut {
                    at,
                    camera: self.planned_camera(other, at),
                },
                next,
            )?;
        }
        *self = proposal;
        Ok(())
    }

    /// Both explicit selections are preconditions. Retiming preserves the
    /// accepted snapshot even if other cuts now precede the new tick.
    pub fn revise_take(
        &mut self,
        cameras: [usize; 2],
        old: u64,
        new: Option<u64>,
        next: u64,
    ) -> Result<(), &'static str> {
        let mut proposal = self.clone();
        for (bus, camera) in Bus::ALL.into_iter().zip(cameras) {
            proposal.revise(bus, Cut { camera, at: old }, new, next)?;
        }
        *self = proposal;
        Ok(())
    }

    /// Resolve inserts and pending cuts without consuming either queue.
    /// Callers supply an unpublished tick on an enabled bus.
    pub fn decision(&self, schedules: &[Schedule], bus: Bus, tick: u64) -> Option<Decision> {
        assert!(tick >= schedules[0].next());
        assert!((bus as usize) < schedules.len());
        let mut inserts = schedules.iter().enumerate().filter_map(|(camera, s)| {
            assert_eq!(s.delay, self.delay);
            let timeline = &s.clips[bus as usize].0;
            let i = timeline.partition_point(|c| c.is_some_and(|clip| exclusive_end(clip) <= tick));
            let clip = (*timeline.get(i)?)?;
            Some(Decision {
                camera,
                source: clip.source(tick)?,
                insert: Some(clip),
            })
        });
        if let Some(clip) = inserts.next() {
            assert!(inserts.next().is_none(), "overlapping output decisions");
            return Some(clip);
        }
        self.underlying(bus, tick)
    }

    /// Route visible if inserts were cleared, including cuts hidden by replay.
    /// For unpublished ticks only; the switcher retains no routing history.
    pub fn underlying(&self, bus: Bus, tick: u64) -> Option<Decision> {
        if self.delay == 0 {
            return None;
        }
        let source = tick.checked_sub(self.delay as u64)?;
        let camera = self.planned_camera(bus, tick);
        Some(Decision {
            camera,
            source,
            insert: None,
        })
    }

    pub fn select(&mut self, schedules: &[Schedule], bus: Bus) -> (usize, Output) {
        let (camera, out, _) = self.select_with_origin(schedules, bus);
        (camera, out)
    }

    /// The third value identifies an insert, even when its source and
    /// timestamp coincide with the underlying delayed feed or delivery fails.
    pub fn select_with_origin(
        &mut self,
        schedules: &[Schedule],
        bus: Bus,
    ) -> (usize, Output, bool) {
        let entries = &mut self.pending[bus as usize];
        let next = schedules[0].next();
        if let Some(cut) = entries[0]
            && cut.at <= next
        {
            assert_eq!(cut.at, next);
            self.selected[bus as usize] = cut.camera;
            entries[0] = None;
            entries.rotate_left(1);
        }
        match self.decision(schedules, bus, next) {
            Some(d) => (
                d.camera,
                schedules[d.camera].picture(d.source),
                d.insert.is_some(),
            ),
            None if self.delay != 0 => (self.selected(bus), Output::Black, false),
            None => (0, Output::Black, false),
        }
    }
}

fn exclusive_end(admitted: Clip) -> u64 {
    admitted.finish().expect("validated exclusive end")
}
