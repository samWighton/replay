//! One Flow and a shared local delivery pool. The caller advances session time in 50 Hz ticks.
//! Pure state machine shared by Linux storage and the offline pipeline rehearsal.
//! All storage and scratch space is allocated at construction.
#![forbid(unsafe_code)]

use std::ops::Range;

mod coverage;

#[test]
fn committed_lower_bound_survives_holes_and_reordered_writes_at_both_clock_limits() {
    for base in [0, u64::MAX - 127] {
        let mut s = Residency::new(32);
        let mut committed = Vec::new();
        for first in (0..128).step_by(4) {
            let writes = [0, 1, 2, 3].map(|i| {
                let (request, evicted) = s.capture_with_eviction(base + first + i).unwrap();
                if let Some(old) = evicted {
                    assert_eq!(committed.remove(0), old);
                }
                request
            });
            for i in [3, 0, 2, 1] {
                let request = writes[i];
                let ok = first >= 64 || request.source % 5 != 2;
                s.complete(request.buffer, ok);
                if ok {
                    committed.push(request.source);
                    committed.sort_unstable();
                }
                for tick in (0..128).map(|n| base + n).chain([0, u64::MAX]) {
                    assert_eq!(s.before(tick), committed.partition_point(|&n| n < tick));
                    assert_eq!(s.contains(tick), committed.contains(&tick));
                }
            }
        }
        s.assert_consistent();
    }
}

#[test]
fn an_early_edit_after_unopened_feed_windows_remains_dispatchable() {
    let mut store = Residency::new(128);
    for source in 0..128 {
        let write = store.capture(source).unwrap();
        store.complete(write.buffer, true);
    }
    let req = |source, earliest| Requirement {
        source,
        window: Window {
            earliest,
            deadline: Some(earliest),
            expiry: earliest + 2,
        },
    };
    let mut plan = vec![req(95, 0)];
    plan.extend((0..100).map(|i| req(i, 10 + i)));
    store.replace(&plan).unwrap();
    assert!(store.active_by_open > 90);
    assert_eq!(store.next_prefetch(), Some(plan[0]));
    assert_eq!(store.backlog().due, 1);
    assert_eq!(store.read_queue().hard, 1);
    assert_eq!(store.occupancy().demanded_only, 100);
    assert_eq!(store.demand_span(), Some(0..100));
    // Repeated windows cannot justify extending a live subscription.
    assert_eq!(store.continuous_demand(), None);
    store.assert_consistent();
    // An inversion inside the feed invalidates the opening-time hint.
    plan[43] = req(42, 0);
    store.replace(&plan).unwrap();
    assert_eq!(store.next_prefetch(), Some(plan[43]));
    assert_eq!(store.read_queue().hard, 2);
    store.advance_to(2);
    assert_eq!(store.next_prefetch(), None);
    assert_eq!(store.occupancy().demanded_only, 99);
    store.advance_to(105);
    assert_eq!(store.read_queue().hard, 2);
    store.assert_consistent();
}

#[test]
fn mixed_occupancy_counts_each_held_source_once_and_preserves_holes() {
    let mut store = Residency::new(128);
    for source in 0..128 {
        let w = store.capture(source).unwrap();
        store.complete(w.buffer, source != 40);
    }
    store
        .hold(Hold {
            start: 90,
            end: 105,
            until: 300,
        })
        .unwrap();
    let requirement = |source, earliest| Requirement {
        source,
        window: Window {
            earliest,
            expiry: earliest + 3,
            deadline: None,
        },
    };
    for omitted in [None, Some(8), Some(96), Some(95)] {
        let mut plan = vec![requirement(95, 1), requirement(95, 5)];
        plan.extend(
            (0..100)
                .filter(|&i| Some(i) != omitted)
                .map(|i| requirement(i, i + 10)),
        );
        store.replace(&plan).unwrap();
        let dense = matches!(omitted, None | Some(95));
        assert_eq!(store.demand_span(), dense.then_some(0..100));
        let used = store.occupancy();
        assert_eq!(
            used.held_and_demanded,
            10 - usize::from(omitted == Some(96))
        );
        assert_eq!(used.held_only, 5 + usize::from(omitted == Some(96)));
        assert_eq!(used.demanded_only, 89 - usize::from(omitted == Some(8)));
        assert_eq!(
            used.oldest_evictable,
            Some(if omitted == Some(8) { 8 } else { 105 })
        );
        store.assert_consistent();
    }
    store.advance_to(8);
    assert_eq!(store.demand_span(), None);
    store.assert_consistent();
}

#[test]
fn live_feed_prefix_matches_sort_and_coalesce_with_expired_edits() {
    let mut store = Residency::new(MAX_FRAMES);
    let key = |r: &Requirement| (r.source, r.window.earliest);
    for size in [5, 63, 1520] {
        for at in [0, 1, 2, 17, size / 2, size - 1, size] {
            for expiry in [0, 1, 2, 5, 16, 127, 1500] {
                let mut plan: Vec<_> = (0..size)
                    .map(|i| Requirement {
                        source: i,
                        window: Window {
                            earliest: i,
                            deadline: Some(i + 3),
                            expiry: i + 4,
                        },
                    })
                    .collect();
                for (start, end) in [(1, 3), (4, 9), (10, 15), (3, 7)] {
                    plan.insert(
                        0,
                        Requirement {
                            source: at,
                            window: Window {
                                earliest: start,
                                deadline: Some(start),
                                expiry: end,
                            },
                        },
                    );
                }
                store.next = expiry;
                store.prepare(&plan, None).unwrap();
                let mut expected = Vec::<Requirement>::new();
                plan.sort_unstable_by_key(key);
                for r in plan.into_iter().filter(|r| r.window.expiry > expiry) {
                    if let Some(prev) = expected.last_mut()
                        && prev.source == r.source
                        && prev.window.expiry >= r.window.earliest
                    {
                        prev.window.expiry = prev.window.expiry.max(r.window.expiry);
                        prev.window.deadline = prev.window.deadline.min(r.window.deadline);
                    } else {
                        expected.push(r);
                    }
                }
                assert_eq!(store.scratch, expected);
                store.commit();
                let open = |r: &&Requirement| r.window.contains(expiry);
                assert!(store.demand().filter(open).eq(expected.iter().filter(open)));
                store.assert_consistent();
                for next in [
                    expiry + 1,
                    expiry + 4,
                    expiry + 10,
                    expiry + 17,
                    expiry + 1510,
                    expiry + 1600,
                ] {
                    store.advance_to(next);
                    expected.retain(|r| r.window.expiry > next);
                    assert_eq!(&*store.active, &expected);
                    let open = |r: &&Requirement| r.window.contains(next);
                    assert!(store.demand().filter(open).eq(expected.iter().filter(open)));
                    store.assert_consistent();
                }
            }
        }
    }
}

#[test]
fn mixed_window_order_matches_full_sort_before_coalescing() {
    let mut store = Residency::new(MAX_FRAMES);
    let key = |r: &Requirement| (r.source, r.window.earliest);
    for length in [0, 1, 2, 3, 9, 32, 127, 1500, MAX_FRAMES] {
        for prefix in [0, 1, 3, 19, length / 2, length / 2 + 1, length] {
            let mut plan: Vec<_> = (0..length as u64)
                .map(|i| {
                    let earliest = (i * 17) % 11;
                    Requirement {
                        source: (i * 37) % 71,
                        window: Window {
                            earliest,
                            deadline: Some(earliest),
                            expiry: earliest + 1 + i,
                        },
                    }
                })
                .collect();
            plan[prefix.min(length)..].sort_unstable_by_key(key);
            let split = plan
                .windows(2)
                .rposition(|w| w[0].source >= w[1].source)
                .map_or(0, |i| i + 1);
            let all = |r: &Requirement| (key(r), r.window.expiry);
            let mut expected = plan.clone();
            expected.sort_unstable_by_key(all);
            for retained in [0, length / 2, length, MAX_FRAMES] {
                store.scratch.clear();
                store.scratch.resize(
                    retained,
                    Requirement {
                        source: u64::MAX,
                        window: Window {
                            earliest: 0,
                            deadline: None,
                            expiry: 1,
                        },
                    },
                );
                store.order_windows(&plan, split);
                assert!(store.scratch.is_sorted_by_key(key));
                store.scratch.sort_unstable_by_key(all);
                assert_eq!(store.scratch, expected);
            }
        }
    }
}

pub const WRITES: usize = 4;
pub const MAX_WRITES: usize = 12;
pub const READS: usize = 8;
pub const MAX_READS: usize = 12;
pub const SLOTS: usize = WRITES + READS;
pub const MAX_FRAMES: usize = 1800;
pub const MAX_HOLDS: usize = 16;
const EVICTION_HISTORY: usize = 64;

/// Disk protection only. A hold never requests a delivery buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hold {
    pub start: u64,
    pub end: u64,
    pub until: u64,
}

/// Observable storage state when the consumer requires a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Missing,
    Writing,
    Recorded,
    Reading,
    Retiring,
    Failed,
    Ready,
}

fn held(holds: &[Hold], source: u64) -> bool {
    holds.iter().any(|h| (h.start..h.end).contains(&source))
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Requirement {
    pub source: u64,
    pub window: Window,
}

/// Open hard-deadline windows still awaiting delivery. Overlapping
/// subscriptions for one Grain count once, just as for dispatch.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Backlog {
    pub overdue: usize,
    pub due: usize,
    pub upcoming: usize,
    pub first: Option<Requirement>,
}

/// Recorded, open demand eligible for dispatch apart from buffer capacity.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct ReadQueue {
    pub hard: usize,
    /// Subset of hard reads whose deadline is now or earlier.
    pub due_or_overdue: usize,
    pub best_effort: usize,
    pub first: Option<Requirement>,
}

/// Deadline affects dispatch priority, never expiry.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Window {
    pub earliest: u64,
    pub deadline: Option<u64>,
    pub expiry: u64,
}

impl Window {
    fn contains(self, tick: u64) -> bool {
        (self.earliest..self.expiry).contains(&tick)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Request {
    pub buffer: usize,
    pub disk: usize,
    pub source: u64,
    // None denotes a write.
    pub window: Option<Window>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Buffer {
    Free,
    Busy(Request),
    Retired(Request),
    Ready(Request),
    Failed(Request),
}

fn lookup(plan: &[Requirement], source: u64) -> Option<Window> {
    // Only the first unexpired window for this Grain can be eligible now.
    plan.get(plan.partition_point(|r| r.source < source))
        .filter(|r| r.source == source)
        .map(|r| r.window)
}

#[derive(Clone, Copy)]
enum Cell {
    Empty,
    Writing,
    Recorded(u64),
    Reading(u64),
}

impl Cell {
    fn committed(self) -> u64 {
        match self {
            Self::Recorded(source) | Self::Reading(source) => source,
            Self::Empty | Self::Writing => unreachable!("uncommitted slot in source index"),
        }
    }
}

// A sliding plan often replaces the entire subscription immediately
// after expiry. Leave the expired prefix in its preallocated backing
// buffer and expose only live windows to all ownership checks.
struct Active {
    entries: Vec<Requirement>,
    skipped: usize,
}

impl std::ops::Deref for Active {
    type Target = [Requirement];
    fn deref(&self) -> &Self::Target {
        &self.entries[self.skipped..]
    }
}

pub struct Residency {
    holds: Vec<Hold>,
    disk: Box<[Cell]>,
    buffers: Box<[Buffer]>,
    writes: usize,
    active: Active,
    scratch: Vec<Requirement>,
    // Length of the prefix with strictly increasing sources and ordered
    // opening times. Commit the hint only after all Flows pass admission.
    active_by_open: usize,
    scratch_by_open: usize,
    // Once coalesced, a window can retain a deadline from an expired
    // constituent. Only a full replacement can recover that boundary.
    separate: bool,
    scratch_separate: bool,
    // An empty dispatch scan remains valid until time, demand or I/O changes.
    idle: bool,
    next: u64,
    last_capture: Option<u64>,
    // Committed disk slot numbers in source order, including active reads.
    // The disk table remains the only owner of each slot's timestamp.
    by_source: Vec<u16>,
    evicted: u64,
    recent_evictions: [(u64, u64); EVICTION_HISTORY],
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Occupancy {
    pub empty: usize,
    pub writing: usize,
    pub evictable: usize,
    /// Oldest unprotected recorded tick, even when empty slots remain.
    pub oldest_evictable: Option<u64>,
    pub protected: usize,
    /// Disjoint reasons for protection, counting each recorded slot once.
    pub held_only: usize,
    pub demanded_only: usize,
    pub held_and_demanded: usize,
    pub io_only: usize,
    pub reading: usize,
    pub ready: usize,
    pub retired: usize,
    pub failed: usize,
    /// Earliest expiry and number of completed read buffers released then,
    /// assuming no subscription revision. Kernel-owned reads have no ETA.
    pub next_read_release: Option<(u64, usize)>,
}

impl Residency {
    pub fn new(frames: usize) -> Self {
        Self::with_buffers(frames, WRITES, READS)
    }

    /// Choose a fixed capture partition before accepting any ownership.
    /// Read capacity is independent of the write burst budget.
    pub fn with_buffers(frames: usize, writes: usize, reads: usize) -> Self {
        assert!((WRITES..=MAX_WRITES).contains(&writes));
        assert!((READS..=MAX_READS).contains(&reads));
        assert!((writes + 1..=MAX_FRAMES).contains(&frames));
        Self {
            holds: Vec::with_capacity(MAX_HOLDS),
            disk: vec![Cell::Empty; frames].into_boxed_slice(),
            buffers: vec![Buffer::Free; writes + reads].into_boxed_slice(),
            writes,
            active: Active {
                entries: Vec::with_capacity(MAX_FRAMES),
                skipped: 0,
            },
            scratch: Vec::with_capacity(MAX_FRAMES),
            active_by_open: 0,
            scratch_by_open: 0,
            separate: true,
            scratch_separate: true,
            idle: true,
            next: 0,
            last_capture: None,
            by_source: Vec::with_capacity(frames),
            evicted: 0,
            recent_evictions: [(0, 0); EVICTION_HISTORY],
        }
    }
    pub fn write_capacity(&self) -> usize {
        self.writes
    }
    pub fn read_capacity(&self) -> usize {
        self.buffers.len() - self.writes
    }
    pub fn stored(&self) -> usize {
        self.by_source.len()
    }
    // The ordered admission path guarantees strictly increasing sources.
    // Expiry can punch holes, so also check the surviving endpoints.
    fn continuous_demand(&self) -> Option<Range<u64>> {
        if self.active.is_empty() {
            return Some(0..0);
        }
        let start = self.active.first()?.source;
        let end = self.active.last()?.source.checked_add(1)?;
        (self.active_by_open == self.active.len() && end - start == self.active.len() as u64)
            .then_some(start..end)
    }

    fn oldest_evictable_index(&self) -> Option<usize> {
        self.oldest_outside(self.continuous_demand())
    }

    fn oldest_outside(&self, continuous: Option<Range<u64>>) -> Option<usize> {
        let mut i = 0;
        while let Some(&slot) = self.by_source.get(i) {
            let cell = self.disk[usize::from(slot)];
            let source = cell.committed();
            if let Some(h) = self
                .holds
                .iter()
                .find(|h| h.start <= source && source < h.end)
            {
                // Complete holds are contiguous in the ordered index even
                // when physical slots wrap or a read is still in flight.
                // Recheck at the boundary for adjacent or overlapping holds.
                i += usize::try_from(h.end - source).unwrap();
            } else if let Some(range) = continuous.as_ref().filter(|r| r.contains(&source)) {
                // Demand can include missing or still-writing pictures.
                // Skip only the committed slots before the endpoint.
                i = self.before(range.end);
            } else if matches!(cell, Cell::Recorded(_))
                && (continuous.is_some() || lookup(&self.active, source).is_none())
            {
                return Some(i);
            } else {
                i += 1;
            }
        }
        None
    }
    pub fn occupancy(&self) -> Occupancy {
        let writing = self.writing();
        let mut used = Occupancy {
            writing,
            empty: self.disk.len() - self.stored() - writing,
            ..Occupancy::default()
        };
        self.count_slots(&mut used);
        for b in &self.buffers[self.writes..] {
            match b {
                Buffer::Free => {}
                Buffer::Busy(_) => used.reading += 1,
                Buffer::Retired(_) => used.retired += 1,
                Buffer::Ready(r) | Buffer::Failed(r) => {
                    if matches!(b, Buffer::Ready(_)) {
                        used.ready += 1;
                    } else {
                        used.failed += 1;
                    }
                    let expiry = r.window.expect("read window").expiry;
                    used.next_read_release = Some(match used.next_read_release {
                        Some((at, count)) if at == expiry => (at, count + 1),
                        Some(old) if old.0 < expiry => old,
                        _ => (expiry, 1),
                    });
                }
            }
        }
        used.protected =
            used.held_only + used.demanded_only + used.held_and_demanded + used.io_only;
        assert_eq!(used.evictable + used.protected, self.stored());
        assert_eq!(used.empty + used.writing + self.stored(), self.disk.len());
        assert_eq!(used.writing + used.reading + used.retired, self.inflight());
        used
    }
    // A replay can add a second delivery window for a live Grain.
    // Occupancy depends only on the union of sources. Prove the
    // distinct prefix from its endpoints, then check each adjacent
    // pair across the boundary and through the short edited tail.
    fn demand_span(&self) -> Option<Range<u64>> {
        let prefix = self.active_by_open;
        if prefix == self.active.len() {
            return self.continuous_demand();
        }
        if prefix < self.active.len() - prefix {
            return None;
        }
        let start = self.active[0].source;
        let tail = &self.active[prefix - 1..];
        if tail[0].source - start != (prefix - 1) as u64
            || tail.windows(2).any(|p| p[1].source - p[0].source > 1)
        {
            return None;
        }
        Some(start..tail.last()?.source.checked_add(1)?)
    }

    fn count_slots(&self, used: &mut Occupancy) {
        if let Some(range) = self.demand_span() {
            let demanded = self.before(range.end) - self.before(range.start);
            let distinct = usize::try_from(range.end - range.start).unwrap();
            let (held_only, overlap) = self.hold_counts(&self.active, distinct);
            used.held_only = held_only;
            used.held_and_demanded = overlap;
            used.demanded_only = demanded - overlap;
            used.io_only = self.uncovered_reads(&self.active);
            used.evictable = self.stored() - demanded - held_only - used.io_only;
            used.oldest_evictable = self
                .oldest_outside(Some(range))
                .map(|i| self.tick(self.by_source[i]));
        } else {
            self.scan_slots(used);
        }
    }

    fn scan_slots(&self, used: &mut Occupancy) {
        // Both streams are ordered. Advance past all earlier windows,
        // counting a Grain only once even with several future uses.
        let mut plan = &self.active[..];
        for &slot in &self.by_source {
            let cell = self.disk[usize::from(slot)];
            let n = cell.committed();
            while plan.first().is_some_and(|r| r.source < n) {
                plan = &plan[1..];
            }
            match (
                held(&self.holds, n),
                plan.first().is_some_and(|r| r.source == n),
            ) {
                (true, true) => used.held_and_demanded += 1,
                (true, false) => used.held_only += 1,
                (false, true) => used.demanded_only += 1,
                (false, false) if matches!(cell, Cell::Reading(_)) => used.io_only += 1,
                (false, false) => {
                    used.evictable += 1;
                    used.oldest_evictable.get_or_insert(n);
                }
            }
        }
    }
    pub fn holds(&self) -> &[Hold] {
        &self.holds
    }

    pub fn hold(&mut self, h: Hold) -> Result<(), &'static str> {
        if h.start >= h.end || h.until <= self.next {
            return Err("invalid hold range or expiry");
        }
        if self.holds.contains(&h) {
            return Ok(());
        }
        if self.holds.len() == MAX_HOLDS {
            return Err("hold list full");
        }
        if !self.recorded(h.start..h.end) {
            return Err("range is not fully recorded");
        }
        let grains = self.active.chunk_by(|a, b| a.source == b.source).count();
        self.holds.push(h);
        if self.reserved(&self.active, grains) + self.uncovered_reads(&self.active)
            > self.disk.len() - self.writes
        {
            self.holds.pop();
            return Err("no room for ingest");
        }
        Ok(())
    }

    pub fn release(&mut self, h: Hold) -> Result<(), &'static str> {
        self.revise_hold(None, h, None)
    }

    /// Renew or release an exact hold across one or two Flows. An extension
    /// changes no protected ranges, so it needs neither read slots nor
    /// additional disk budget, even when both hold tables are full.
    pub fn revise_hold(
        &mut self,
        other: Option<&mut Self>,
        old: Hold,
        until: Option<u64>,
    ) -> Result<(), &'static str> {
        if until.is_some_and(|t| t <= old.until) {
            return Err("expected a later expiry");
        }
        self.replace_hold(other, old, until.map(|until| Hold { until, ..old }))
    }

    /// Shrinking a live hold cannot increase the protected set. Keep the
    /// original table slot so a trim also works at the hold limit.
    pub fn trim_hold(
        &mut self,
        other: Option<&mut Self>,
        old: Hold,
        range: Range<u64>,
    ) -> Result<Hold, &'static str> {
        if range.is_empty()
            || range.start < old.start
            || range.end > old.end
            || range == (old.start..old.end)
        {
            return Err("expected a shorter interval inside the mark");
        }
        let new = Hold {
            start: range.start,
            end: range.end,
            ..old
        };
        self.replace_hold(other, old, Some(new))?;
        Ok(new)
    }

    fn replace_hold(
        &mut self,
        other: Option<&mut Self>,
        old: Hold,
        replacement: Option<Hold>,
    ) -> Result<(), &'static str> {
        let locate = |store: &Self| {
            if replacement.is_some_and(|h| store.holds.contains(&h)) {
                return Err("another hold has that range and expiry");
            }
            store
                .holds
                .iter()
                .position(|&h| h == old)
                .ok_or("no matching hold")
        };
        let commit = |store: &mut Self, i: usize| {
            assert_eq!(store.holds[i], old);
            if let Some(h) = replacement {
                assert!(old.start <= h.start && h.end <= old.end && h.until >= old.until);
                store.holds[i] = h;
            } else {
                store.holds.remove(i);
            }
        };
        let first = locate(self)?;
        if let Some(second) = other {
            assert_eq!(self.next, second.next);
            let i = locate(second)?;
            commit(second, i);
        }
        commit(self, first);
        Ok(())
    }

    fn reserved(&self, plan: &[Requirement], grains: usize) -> usize {
        grains + self.hold_counts(plan, grains).0
    }
    // Unique held Grains outside the plan and within it, respectively.
    fn hold_counts(&self, plan: &[Requirement], grains: usize) -> (usize, usize) {
        if self.holds.is_empty() {
            return (0, 0);
        }
        // A hold is admitted only for complete, committed media. Count
        // the union of those ranges without walking the recording index.
        // Keep the public hold table in its original admission order.
        let mut ranges = [(0, 0); MAX_HOLDS];
        let ranges = &mut ranges[..self.holds.len()];
        for (range, h) in ranges.iter_mut().zip(&self.holds) {
            *range = (h.start, h.end);
        }
        ranges.sort_unstable();
        let mut outside = 0;
        let mut inside = 0;
        let mut covered_until = 0;
        for &(start, end) in ranges.iter() {
            let start = start.max(covered_until);
            if start >= end {
                continue;
            }
            covered_until = end;
            let first = plan.partition_point(|r| r.source < start);
            let after = plan.partition_point(|r| r.source < end);
            // One tick can have several disjoint delivery windows.
            let overlap = if grains == plan.len() {
                after - first
            } else {
                plan[first..after]
                    .chunk_by(|a, b| a.source == b.source)
                    .count()
            };
            outside += usize::try_from(end - start).unwrap() - overlap;
            inside += overlap;
        }
        (outside, inside)
    }

    // Busy reads removed by the proposal will retire on commit. Both they
    // and previously retired reads pin their disk cells until completion.
    fn uncovered_reads(&self, plan: &[Requirement]) -> usize {
        self.pending_reads()
            .filter(|&source| !held(&self.holds, source) && lookup(plan, source).is_none())
            .count()
    }

    pub fn pending_reads(&self) -> impl Iterator<Item = u64> + '_ {
        self.buffers[self.writes..].iter().filter_map(|b| match b {
            Buffer::Busy(r) | Buffer::Retired(r) => Some(r.source),
            _ => None,
        })
    }
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Source tick which reclaimed this Grain's slot, if still in the
    /// bounded history. Replacement can fail after the old Grain is lost.
    pub fn evicted_by(&self, source: u64) -> Option<u64> {
        self.recent_evictions
            .iter()
            .find_map(|&(old, new)| (old == source && new > old).then_some(new))
    }
    pub fn inflight(&self) -> usize {
        self.buffers
            .iter()
            .filter(|b| matches!(b, Buffer::Busy(_) | Buffer::Retired(_)))
            .count()
    }
    /// A retired read still owns its slot until the terminal completion.
    pub fn outstanding(&self, buffer: usize) -> Option<Request> {
        match self.buffers[buffer] {
            Buffer::Busy(r) | Buffer::Retired(r) => Some(r),
            Buffer::Free | Buffer::Ready(_) | Buffer::Failed(_) => None,
        }
    }
    fn tick(&self, slot: u16) -> u64 {
        self.disk[usize::from(slot)].committed()
    }
    fn before(&self, source: u64) -> usize {
        let Some((&last, earlier)) = self.by_source.split_last() else {
            return 0;
        };
        let newest = self.tick(last);
        if source > newest {
            return self.by_source.len();
        }
        // Unique ordered timestamps are at least one tick apart. On a
        // continuous tail this distance gives the exact index. A gap
        // moves the lower bound to the right, never to the left.
        let distance = newest - source;
        let start = if distance <= earlier.len() as u64 {
            let i = earlier.len() - usize::try_from(distance).unwrap();
            if self.tick(self.by_source[i]) == source {
                return i;
            }
            i + 1
        } else {
            0
        };
        start + earlier[start..].partition_point(|&slot| self.tick(slot) < source)
    }
    fn find(&self, source: u64) -> Option<usize> {
        let &slot = self.by_source.get(self.before(source))?;
        (self.tick(slot) == source).then_some(usize::from(slot))
    }
    pub fn contains(&self, source: u64) -> bool {
        self.find(source).is_some()
    }
    pub fn newest(&self) -> Option<u64> {
        self.by_source.last().map(|&i| self.tick(i))
    }
    pub fn recorded(&self, range: Range<u64>) -> bool {
        range.start <= range.end
            && range.end - range.start == (self.before(range.end) - self.before(range.start)) as u64
    }

    /// Longest uninterrupted committed run ending exactly at `end`
    /// (exclusive). In the ordered committed prefix, a tick has no
    /// subsequent gap iff its distance to `end` equals the number of
    /// remaining cells, including itself. Once true it stays true.
    pub fn recorded_suffix(&self, end: u64) -> Range<u64> {
        let count = self.before(end);
        if count == 0 || self.tick(self.by_source[count - 1]) != end - 1 {
            return end..end;
        }
        let first = self.tick(self.by_source[0]);
        if end - first == count as u64 {
            return first..end;
        }
        let (mut lo, mut hi) = (0, count);
        while lo < hi {
            let i = lo + (hi - lo) / 2;
            if end - self.tick(self.by_source[i]) == (count - i) as u64 {
                hi = i;
            } else {
                lo = i + 1;
            }
        }
        end - (count - lo) as u64..end
    }

    /// Snapshot maximal half-open recorded ranges in source-time order.
    /// Reading cells are still resident. Pending writes are never advertised.
    pub fn available<'a>(
        &self,
        range: Range<u64>,
        scratch: &'a mut [u64; MAX_FRAMES],
    ) -> impl Iterator<Item = Range<u64>> + 'a + use<'a> {
        Self::runs(self.sorted(range, scratch))
    }

    /// Intersect two committed snapshots in source order. Never walk the
    /// timestamp span: both cursors are bounded by physical slot counts.
    pub fn common<'a>(
        &self,
        other: &Self,
        range: Range<u64>,
        scratch: &'a mut [[u64; MAX_FRAMES]; 2],
    ) -> impl Iterator<Item = Range<u64>> + 'a + use<'a> {
        let [a, b] = scratch;
        let left = self.sorted(range.clone(), a);
        let right = other.sorted(range, b);
        let (mut j, mut count) = (0, 0);
        for i in 0..left.len() {
            while j < right.len() && right[j] < left[i] {
                j += 1
            }
            if j == right.len() {
                break;
            }
            if right[j] == left[i] {
                assert!(count <= i);
                left[count] = left[i];
                count += 1;
                j += 1;
            }
        }
        Self::runs(&left[..count])
    }

    fn sorted<'a>(&self, range: Range<u64>, scratch: &'a mut [u64; MAX_FRAMES]) -> &'a mut [u64] {
        if range.is_empty() {
            return &mut scratch[..0];
        }
        let slots = &self.by_source[self.before(range.start)..self.before(range.end)];
        for (&slot, tick) in slots.iter().zip(scratch.iter_mut()) {
            *tick = self.tick(slot);
        }
        &mut scratch[..slots.len()]
    }

    fn runs(ticks: &[u64]) -> impl Iterator<Item = Range<u64>> + '_ {
        // Each tick is strictly below range.end, even at u64::MAX.
        ticks
            .chunk_by(|a, b| *a + 1 == *b)
            .map(|run| run[0]..run[run.len() - 1] + 1)
    }

    /// Replace all requirements atomically. An empty snapshot cancels delivery.
    /// Missing Grains become eligible on write completion.
    pub fn replace(&mut self, plan: &[Requirement]) -> Result<(), &'static str> {
        self.prepare(plan, None)?;
        self.commit();
        Ok(())
    }

    /// Advance an already reserved continuous feed. Even if old reads have
    /// outlived their deadlines, its next source must stay on the clock.
    /// Only the just-elapsed capture tick may be added under such pressure.
    pub fn slide(&mut self, plan: &[Requirement]) -> Result<(), &'static str> {
        self.slide_offset(plan, 0)
    }

    /// Slide a continuous feed whose source clock trails the local clock.
    /// During startup no source qualifies for the late-read exception.
    pub fn slide_offset(&mut self, plan: &[Requirement], offset: u64) -> Result<(), &'static str> {
        let elapsed = self.next.checked_sub(1).ok_or("no elapsed tick")?;
        self.prepare(plan, elapsed.checked_sub(offset))?;
        self.commit();
        Ok(())
    }

    /// Append only the just-elapsed source to a continuous subscription.
    /// The caller owns the timing of every window. Existing windows are
    /// left unchanged, including any reads in flight. Fall back to a full
    /// slide when an edit changed the prefix or the order of openings.
    pub fn extend_elapsed(
        &mut self,
        offset: u64,
        start: u64,
        window: Window,
    ) -> Result<(), &'static str> {
        self.append_elapsed(offset, start, window, false)
    }

    /// Append one elapsed source while preserving independent extra
    /// deliveries inside the same dense source interval. Reject plans
    /// that combined windows, even after one of them would have expired.
    pub fn extend_separate(
        &mut self,
        offset: u64,
        start: u64,
        window: Window,
    ) -> Result<(), &'static str> {
        if !self.separate {
            return Err("coalesced delivery windows");
        }
        self.append_elapsed(offset, start, window, true)
    }

    fn append_elapsed(
        &mut self,
        offset: u64,
        start: u64,
        window: Window,
        mixed: bool,
    ) -> Result<(), &'static str> {
        let source = self
            .next
            .checked_sub(1)
            .and_then(|tick| tick.checked_sub(offset))
            .ok_or("no elapsed source")?;
        let matches_prefix = if self.active.is_empty() {
            start == source
        } else if mixed {
            self.demand_span() == Some(start..source)
        } else {
            self.continuous_demand() == Some(start..source)
        };
        if !matches_prefix {
            return Err("different subscription prefix");
        }
        if window.earliest >= window.expiry
            || window.expiry <= self.next
            || window.deadline.is_some_and(|d| !window.contains(d))
            || self
                .active
                .last()
                .is_some_and(|r| r.window.earliest > window.earliest)
        {
            return Err("invalid subscription extension");
        }
        // As in slide_offset, retiring reads may consume the reserve
        // only because this single new source is the elapsed tick.
        let grains = usize::try_from(source - start).unwrap();
        let reserved =
            self.reserved(&self.active, grains) + usize::from(!held(&self.holds, source));
        if reserved > self.disk.len() - self.writes {
            return Err("no room for ingest");
        }
        if self.active.len() == MAX_FRAMES {
            return Err("too many requirements");
        }
        if self.active.entries.len() == MAX_FRAMES {
            let len = self.active.len();
            self.active.entries.copy_within(self.active.skipped.., 0);
            self.active.entries.truncate(len);
            self.active.skipped = 0;
        }
        if self.active_by_open == self.active.len() {
            self.active_by_open += 1;
        }
        self.active.entries.push(Requirement { source, window });
        self.idle = false;
        Ok(())
    }

    /// Replace two subscriptions on the same session clock.
    pub fn replace_pair(
        a: &mut Self,
        first: &[Requirement],
        b: &mut Self,
        second: &[Requirement],
    ) -> Result<(), &'static str> {
        Self::replace_group(&mut [(a, first), (b, second)]).map_err(|(_, reason)| reason)
    }

    /// Atomic, local subscription update across distinct Flows. The caller
    /// owns the slice; each store validates in its own preallocated scratch.
    /// An error names the first failed entry (zero based). Neither existing
    /// deliveries nor eviction protection change on any Flow on failure.
    /// An empty group does nothing; an empty plan cancels that Flow's demand.
    pub fn replace_group(
        updates: &mut [(&mut Self, &[Requirement])],
    ) -> Result<(), (usize, &'static str)> {
        let Some((first, _)) = updates.first() else {
            return Ok(());
        };
        let tick = first.next;
        for (index, (store, plan)) in updates.iter_mut().enumerate() {
            if store.next != tick {
                return Err((index, "flows must share a clock"));
            }
            store
                .prepare(plan, None)
                .map_err(|reason| (index, reason))?;
        }
        for (store, _) in updates {
            store.commit();
        }
        Ok(())
    }

    fn prepare(&mut self, plan: &[Requirement], sliding: Option<u64>) -> Result<(), &'static str> {
        if plan.len() > MAX_FRAMES {
            return Err("too many requirements");
        }
        // A continuous feed already has one live window per source in
        // increasing order. Validate before copying, and leave those
        // windows untouched. Edits can still supply any order or overlap.
        let mut split = 0;
        let mut previous = None;
        let mut ordered_from = 0;
        let mut last_open = 0;
        for (i, r) in plan.iter().enumerate() {
            let w = r.window;
            if w.earliest >= w.expiry || w.deadline.is_some_and(|d| !w.contains(d)) {
                return Err("invalid residency window");
            }
            // The suffix after the last expired entry or source
            // inversion contains only live, distinct increasing Grains.
            if w.expiry <= self.next {
                split = i + 1;
            } else if previous.is_some_and(|n| n >= r.source) {
                split = i;
            }
            previous = Some(r.source);
            if last_open > w.earliest {
                ordered_from = i;
            }
            last_open = w.earliest;
        }
        let grains = if split == 0 {
            self.scratch_by_open = if ordered_from == 0 { plan.len() } else { 0 };
            self.scratch.clear();
            self.scratch.extend_from_slice(plan);
            plan.len()
        } else {
            let unique = self.order_windows(plan, split);
            // Only the untouched part of the feed is safe to search.
            // An edit can open much earlier than either neighbour.
            self.scratch_by_open = if ordered_from <= split { unique } else { 0 };
            self.merge_windows(unique)
        };
        let proposal = self.scratch.as_slice();
        self.scratch_separate = proposal.len() == plan.len();
        let reserved = self.reserved(proposal, grains);
        let limit = self.disk.len() - self.writes;
        if reserved > limit {
            return Err("no room for ingest");
        }
        // Expired feed reads may temporarily consume the write reserve.
        // Always allow cancellations, but never admit fresh reservations
        // against that space until the terminal completions arrive.
        if reserved + self.uncovered_reads(proposal) > limit
            && proposal.iter().any(|r| {
                Some(r.source) != sliding
                    && lookup(&self.active, r.source).is_none()
                    && !held(&self.holds, r.source)
            })
        {
            return Err("reads still occupy recording slots");
        }
        Ok(())
    }

    fn order_windows(&mut self, plan: &[Requirement], split: usize) -> usize {
        // Edits commonly precede a long ordered feed. Sort only the
        // prefix, then merge backwards from the borrowed tail. The
        // unread prefix always fits below the next destination.
        let key = |r: &Requirement| (r.source, r.window.earliest);
        if split > plan.len() / 2 {
            self.scratch.clear();
            self.scratch.extend_from_slice(plan);
            if !plan.is_sorted_by_key(key) {
                self.scratch.sort_unstable_by_key(key);
            }
            return 0;
        }
        // The previous active vector is already initialised. The merge
        // overwrites every entry after the prefix from the borrowed plan,
        // so only initialise new space when the plan has grown.
        self.scratch.truncate(plan.len());
        self.scratch.extend_from_slice(&plan[self.scratch.len()..]);
        self.scratch[..split].copy_from_slice(&plan[..split]);
        self.scratch[..split].sort_unstable_by_key(key);
        let mut tail = &plan[split..];
        for i in (0..split).rev() {
            let item = self.scratch[i];
            let pos = tail.partition_point(|r| key(r) < key(&item));
            self.scratch[i + pos + 1..i + tail.len() + 1].copy_from_slice(&tail[pos..]);
            self.scratch[i + pos] = item;
            tail = &tail[..pos];
        }
        self.scratch[..tail.len()].copy_from_slice(tail);
        // This leading part of the borrowed suffix precedes every
        // sorted edit. Only its last Grain could overlap an edit.
        tail.len().saturating_sub(1)
    }

    fn merge_windows(&mut self, unique: usize) -> usize {
        let mut count = unique;
        let mut grains = unique;
        for i in unique..self.scratch.len() {
            let req = self.scratch[i];
            let w = req.window;
            if w.expiry <= self.next {
                continue;
            }
            let same = count > 0 && self.scratch[count - 1].source == req.source;
            if same && w.earliest <= self.scratch[count - 1].window.expiry {
                let prev = &mut self.scratch[count - 1].window;
                prev.expiry = prev.expiry.max(w.expiry);
                prev.deadline = prev.deadline.into_iter().chain(w.deadline).min();
            } else {
                grains += usize::from(!same);
                self.scratch[count] = req;
                count += 1;
            }
        }
        self.scratch.truncate(count);
        grains
    }

    fn commit(&mut self) {
        std::mem::swap(&mut self.active.entries, &mut self.scratch);
        self.active.skipped = 0;
        self.active_by_open = self.scratch_by_open;
        self.separate = self.scratch_separate;
        self.idle = false;
        for b in &mut self.buffers[self.writes..] {
            let (Buffer::Busy(r) | Buffer::Ready(r) | Buffer::Failed(r)) = b else {
                continue;
            };
            if let Some(w) = lookup(&self.active, r.source).filter(|w| w.contains(self.next)) {
                r.window = Some(w);
            } else {
                *b = match *b {
                    Buffer::Busy(r) => Buffer::Retired(r),
                    _ => Buffer::Free,
                };
            }
        }
    }
    fn free(&self, mut range: Range<usize>) -> Option<usize> {
        range.find(|&i| self.buffers[i] == Buffer::Free)
    }
    /// Stage an input copy without evicting anything. The caller must not
    /// change storage state between inspecting the slot and calling capture.
    pub fn write_buffer(&self) -> Option<usize> {
        self.free(0..self.writes)
    }
    fn writing(&self) -> usize {
        self.buffers[..self.writes]
            .iter()
            .filter(|b| matches!(b, Buffer::Busy(_)))
            .count()
    }

    pub fn capture(&mut self, source: u64) -> Option<Request> {
        self.capture_with_eviction(source)
            .map(|(request, _)| request)
    }

    /// Report the displaced Grain at reservation, not write completion.
    /// A failed or partial replacement cannot restore the previous contents.
    pub fn capture_with_eviction(&mut self, source: u64) -> Option<(Request, Option<u64>)> {
        assert!(self.last_capture.is_none_or(|last| source > last));
        self.last_capture = Some(source);
        let buffer = self.write_buffer()?;
        let disk = if self.stored() + self.writing() < self.disk.len() {
            self.disk
                .iter()
                .position(|c| matches!(c, Cell::Empty))
                .expect("missing empty cell")
        } else {
            let index = self.oldest_evictable_index()?;
            usize::from(self.by_source.remove(index))
        };
        let evicted = if let Cell::Recorded(previous) = self.disk[disk] {
            let slot = usize::try_from(self.evicted % EVICTION_HISTORY as u64)
                .expect("bounded eviction slot");
            self.recent_evictions[slot] = (previous, source);
            self.evicted += 1;
            Some(previous)
        } else {
            None
        };
        self.disk[disk] = Cell::Writing;
        let req = Request {
            buffer,
            disk,
            source,
            window: None,
        };
        self.buffers[buffer] = Buffer::Busy(req);
        Some((req, evicted))
    }
    // Future windows still protect disk slots. Only delivery and
    // backlog scans can ignore unopened entries in the ordered prefix.
    // Always inspect the remaining windows, including earlier edits.
    fn open_prefix(&self) -> &[Requirement] {
        let prefix = &self.active[..self.active_by_open];
        let n = prefix.partition_point(|r| r.window.earliest <= self.next);
        &prefix[..n]
    }

    fn demand(&self) -> impl Iterator<Item = &Requirement> {
        self.open_prefix()
            .iter()
            .chain(&self.active[self.active_by_open..])
    }

    fn read_candidates(&self) -> impl Iterator<Item = (usize, u64, Window)> + '_ {
        // Reading cells (including cancelled I/O) are never candidates.
        self.demand().filter_map(|&Requirement { source, window }| {
            if !window.contains(self.next)
                || self.buffers[self.writes..]
                    .iter()
                    .any(|b| matches!(b,Buffer::Ready(r)|Buffer::Failed(r) if r.source==source))
            {
                return None;
            }
            let i = self.find(source)?;
            matches!(self.disk[i], Cell::Recorded(_)).then_some((i, source, window))
        })
    }

    fn priority(&(_, source, w): &(usize, u64, Window)) -> (u64, u64, u64) {
        (w.deadline.unwrap_or(u64::MAX), w.expiry, source)
    }

    /// The specific Grain could be dispatched except for buffer capacity.
    /// This also covers candidates behind the head of the queue.
    pub fn read_blocked(&self, source: u64) -> bool {
        self.free(self.writes..self.buffers.len()).is_none()
            && lookup(&self.active, source).is_some_and(|w| w.contains(self.next))
            && self.delivery(source) == Delivery::Recorded
    }

    pub fn read_queue(&self) -> ReadQueue {
        let mut q = ReadQueue::default();
        if !self.idle && !self.active.is_empty() {
            q.first = self
                .read_candidates()
                .inspect(|(_, _, w)| {
                    if let Some(deadline) = w.deadline {
                        q.hard += 1;
                        q.due_or_overdue += usize::from(deadline <= self.next);
                    } else {
                        q.best_effort += 1;
                    }
                })
                .min_by_key(Self::priority)
                .map(|(_, source, window)| Requirement { source, window });
        }
        q
    }

    /// Observe what prefetch could actually dispatch, without reserving a
    /// buffer or changing the idle hint. Missing demand does not block reads.
    pub fn next_prefetch(&self) -> Option<Requirement> {
        self.free(self.writes..self.buffers.len())?;
        self.next_recorded_read()
    }

    /// Highest priority recorded demand, ignoring read-buffer availability.
    /// An occupied pool alone does not imply a blocked read.
    pub fn next_recorded_read(&self) -> Option<Requirement> {
        if self.idle || self.active.is_empty() {
            return None;
        }
        self.read_candidates()
            .min_by_key(Self::priority)
            .map(|(_, source, window)| Requirement { source, window })
    }

    pub fn prefetch(&mut self) -> Option<Request> {
        if self.idle || self.active.is_empty() {
            return None;
        }
        let buffer = self.free(self.writes..self.buffers.len())?;
        let candidate = self.read_candidates().min_by_key(Self::priority);
        let Some((disk, source, window)) = candidate else {
            self.idle = true;
            return None;
        };
        self.disk[disk] = Cell::Reading(source);
        assert!(window.contains(self.next));
        assert!(self.ready(source).is_none());
        let req = Request {
            buffer,
            disk,
            source,
            window: Some(window),
        };
        self.buffers[buffer] = Buffer::Busy(req);
        Some(req)
    }
    pub fn complete(&mut self, buffer: usize, ok: bool) -> Request {
        self.idle = false;
        let retired = matches!(self.buffers[buffer], Buffer::Retired(_));
        let (Buffer::Busy(req) | Buffer::Retired(req)) = self.buffers[buffer] else {
            panic!("completion for idle slot")
        };
        self.buffers[buffer] = Buffer::Free;
        assert_eq!(req.buffer, buffer);
        assert_eq!(req.window.is_some(), buffer >= self.writes);
        let cell = &mut self.disk[req.disk];
        if let Some(window) = req.window {
            assert!(matches!(*cell,Cell::Reading(n) if n==req.source));
            *cell = Cell::Recorded(req.source);
            if !retired && self.next < window.expiry {
                self.buffers[buffer] = if ok {
                    Buffer::Ready(req)
                } else {
                    Buffer::Failed(req)
                };
            }
        } else {
            assert!(matches!(*cell, Cell::Writing));
            *cell = if ok {
                Cell::Recorded(req.source)
            } else {
                Cell::Empty
            };
            if ok {
                // Completions can arrive in any order. The newly committed
                // slot was removed from the index before issuing this write.
                let pos = self.before(req.source);
                assert!(self.stored() < self.disk.len());
                self.by_source
                    .insert(pos, u16::try_from(req.disk).expect("bounded slot"));
            }
        }
        assert!(self.stored() <= self.disk.len());
        req
    }
    pub fn ready(&self, source: u64) -> Option<usize> {
        self.buffers[self.writes..].iter().find_map(|b| match b {
            Buffer::Ready(r) if r.source == source => Some(r.buffer),
            _ => None,
        })
    }
    /// Count consecutive resident Grains from the start of a source range.
    /// Each success needs a distinct read buffer, so even a very long
    /// request stops after at most read_capacity() successes and one failed lookup.
    pub fn ready_prefix(&self, range: Range<u64>) -> u64 {
        let mut end = range.start;
        while end < range.end && self.ready(end).is_some() {
            end += 1;
        }
        end - range.start
    }

    /// The earliest hard deadline in an open window without a ready
    /// delivery, even if the Grain has not arrived or a read already failed.
    /// This observes demand, not dispatch eligibility or an on-air miss.
    pub fn first_unready(&self) -> Option<Requirement> {
        self.backlog().first
    }

    pub fn backlog(&self) -> Backlog {
        let mut backlog = Backlog::default();
        let priority = |r: Requirement| (r.window.deadline, r.window.expiry, r.source);
        for &r in self.demand() {
            let Some(deadline) = r.window.deadline else {
                continue;
            };
            if !r.window.contains(self.next) || self.ready(r.source).is_some() {
                continue;
            }
            match deadline.cmp(&self.next) {
                std::cmp::Ordering::Less => backlog.overdue += 1,
                std::cmp::Ordering::Equal => backlog.due += 1,
                std::cmp::Ordering::Greater => backlog.upcoming += 1,
            }
            if backlog.first.is_none_or(|old| priority(r) < priority(old)) {
                backlog.first = Some(r);
            }
        }
        backlog
    }

    pub fn delivery(&self, source: u64) -> Delivery {
        for &buffer in &self.buffers {
            match buffer {
                Buffer::Busy(r) if r.source == source => {
                    return if r.window.is_some() {
                        Delivery::Reading
                    } else {
                        Delivery::Writing
                    };
                }
                Buffer::Retired(r) if r.source == source => return Delivery::Retiring,
                Buffer::Ready(r) if r.source == source => return Delivery::Ready,
                Buffer::Failed(r) if r.source == source => return Delivery::Failed,
                _ => {}
            }
        }
        if self.contains(source) {
            Delivery::Recorded
        } else {
            Delivery::Missing
        }
    }
    /// Release expired deliveries, but never recycle a kernel-owned buffer.
    pub fn advance_to(&mut self, tick: u64) {
        assert!(tick >= self.next);
        self.next = tick;
        self.idle = false;
        for b in &mut self.buffers[self.writes..] {
            match *b {
                Buffer::Ready(r) | Buffer::Failed(r) if r.window.unwrap().expiry <= self.next => {
                    *b = Buffer::Free
                }
                Buffer::Busy(r) if r.window.unwrap().expiry <= self.next => *b = Buffer::Retired(r),
                _ => {}
            }
        }
        self.expire_windows();
        self.holds.retain(|h| h.until > self.next);
    }

    fn expire_windows(&mut self) {
        // Unopened windows cannot expire. A continuous subscription
        // usually loses one leading Grain per turn.
        // An edit may let a later window expire ahead of a longer one.
        let expired = |r: &Requirement| r.window.expiry <= self.next;
        let ordered = self.active_by_open == self.active.len();
        if self.active_by_open != 0 {
            let open = self.open_prefix();
            let count = open.iter().take_while(|r| expired(r)).count();
            if !open[count..].iter().any(expired) {
                if !ordered {
                    // Later edits may expire independently. Compact only
                    // their tail; preserve unopened feed windows in place.
                    let tail = self.active.skipped + self.active_by_open;
                    self.active
                        .entries
                        .extract_if(tail.., |r| expired(r))
                        .for_each(drop);
                }
                self.active.skipped += count;
                self.active_by_open -= count;
                return;
            }
        }
        // Session time never decreases. Retaining the backing array
        // removes the previously skipped prefix as well as new holes.
        self.active.entries.retain(|r| !expired(r));
        self.active.skipped = 0;
        self.active_by_open = if ordered { self.active.len() } else { 0 };
    }

    /// Full cross-table audit for simulation and shutdown, not the dispatch
    /// path. Reconstruct ownership independently of the cached counters.
    pub fn assert_consistent(&self) {
        let prefix = &self.active[..self.active_by_open];
        assert!(prefix.is_sorted_by_key(|r| r.window.earliest));
        assert!(prefix.windows(2).all(|w| w[0].source < w[1].source));
        let mut indexed = Occupancy::default();
        let mut scanned = Occupancy::default();
        self.count_slots(&mut indexed);
        self.scan_slots(&mut scanned);
        assert_eq!(indexed, scanned);
        assert!(self.active.len() <= MAX_FRAMES && self.holds.len() <= MAX_HOLDS);
        for req in self.active.iter() {
            let w = req.window;
            assert!(w.earliest < w.expiry && self.next < w.expiry);
            assert!(w.deadline.is_none_or(|d| w.contains(d)));
        }
        for pair in self.active.windows(2) {
            let [a, b] = pair else { unreachable!() };
            assert!(
                a.source < b.source
                    || (a.source == b.source && a.window.expiry < b.window.earliest)
            );
        }
        for h in &self.holds {
            assert!(h.start < h.end && self.next < h.until);
            assert!(self.recorded(h.start..h.end));
        }
        let grains = self.active.chunk_by(|a, b| a.source == b.source).count();
        let reserved = self.reserved(&self.active, grains);
        assert!(reserved <= self.disk.len() - self.writes);
        let extra = self
            .by_source
            .iter()
            .map(|&i| self.tick(i))
            .filter(|&n| held(&self.holds, n) && lookup(&self.active, n).is_none())
            .count();
        assert_eq!(reserved, grains + extra);
        let mut ticks = [0; MAX_FRAMES];
        let mut n = 0;
        let mut kernel = 0;
        for cell in &self.disk {
            match *cell {
                Cell::Empty => continue,
                Cell::Writing => kernel += 1,
                Cell::Recorded(source) | Cell::Reading(source) => {
                    kernel += usize::from(matches!(cell, Cell::Reading(_)));
                    ticks[n] = source;
                    n += 1;
                }
            }
        }
        assert_eq!(kernel, self.inflight());
        assert_eq!(n, self.stored());
        ticks[..n].sort_unstable();
        assert!(ticks[..n].windows(2).all(|p| p[0] < p[1]));
        assert!(
            self.by_source
                .iter()
                .map(|&i| self.tick(i))
                .eq(ticks[..n].iter().copied())
        );
        self.assert_owners();
    }

    fn assert_owners(&self) {
        let mut owners = [false; MAX_FRAMES];
        for (i, &buffer) in self.buffers.iter().enumerate() {
            let req = match buffer {
                Buffer::Free => continue,
                Buffer::Busy(r) | Buffer::Retired(r) | Buffer::Ready(r) | Buffer::Failed(r) => r,
            };
            assert_eq!(req.buffer, i);
            assert!(!owners[req.disk], "two buffers refer to one disk slot");
            owners[req.disk] = true;
            let cell = self.disk[req.disk];
            if i < self.writes {
                assert!(req.window.is_none() && matches!(buffer, Buffer::Busy(_)));
                assert!(matches!(cell, Cell::Writing));
                continue;
            }
            let w = req.window.expect("read window");
            if !matches!(buffer, Buffer::Retired(_)) {
                assert!(w.contains(self.next));
                assert_eq!(lookup(&self.active, req.source), Some(w));
            }
            match buffer {
                Buffer::Busy(_) | Buffer::Retired(_) => {
                    assert!(matches!(cell,Cell::Reading(s) if s==req.source))
                }
                Buffer::Ready(_) | Buffer::Failed(_) => {
                    assert!(matches!(cell,Cell::Recorded(s) if s==req.source))
                }
                Buffer::Free => unreachable!(),
            }
        }
    }
}
