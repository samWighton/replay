//! A replay of already recorded pictures on a running
//! presentation clock. Camera selection remains a separate decision.

/// Number of 50 Hz presentations per recorded picture. This is an
/// editorial choice; neither source timestamps nor Flow rates change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaySpeed {
    Normal,
    Half,
    Quarter,
}

impl ReplaySpeed {
    pub const fn repeats(self) -> u64 {
        match self {
            Self::Normal => 1,
            Self::Half => 2,
            Self::Quarter => 4,
        }
    }
}

/// One complete recorded range inserted at a specific presentation tick.
/// Both clocks use 50 Hz ticks in the same epoch. Endpoints are exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insert {
    first: u64,
    start: u64,
    end: u64,
    speed: ReplaySpeed,
}

/// A single angle change during replay. Callers resolve
/// the selected Source to its own Flow at the original media timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AngleCut<T> {
    insert: Insert,
    change: u64,
    angles: [T; 2],
}

/// Replacing a scheduled angle change is all-or-nothing. A refusal
/// leaves the caller's existing cut in force.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecutRefusal<T> {
    DifferentInsert,
    Unchanged,
    DispatchStarted,
    Incomplete(T),
}

impl<T: Copy + Eq> AngleCut<T> {
    /// The first presentation tick that would require a different Source.
    /// A shared prefix can already be on air. The caller must close
    /// admission by dispatch of this tick, before either read is issued.
    pub fn first_change(self, proposal: Self) -> Result<u64, RecutRefusal<T>> {
        if self.insert != proposal.insert {
            return Err(RecutRefusal::DifferentInsert);
        }
        if self == proposal {
            return Err(RecutRefusal::Unchanged);
        }
        Ok(if self.angles[0] == proposal.angles[0] {
            // Both cuts require distinct outgoing and incoming Sources.
            self.change.min(proposal.change)
        } else {
            self.insert.start
        })
    }

    /// `now` and `first_dispatch` share a clock and unit. Use the dispatch
    /// deadline for `first_change`, or an earlier conservative deadline.
    /// Each proposed Source must have a complete, protected copy of this mark.
    /// No partial segments or proxy-only Sources are eligible.
    pub fn recut(
        self,
        proposal: Self,
        now: u64,
        first_dispatch: u64,
        held: impl Fn(T, std::ops::Range<u64>) -> bool,
    ) -> Result<Self, RecutRefusal<T>> {
        self.first_change(proposal)?;
        if now >= first_dispatch {
            return Err(RecutRefusal::DispatchStarted);
        }
        for source in proposal.angles {
            if !held(source, self.insert.recorded()) {
                return Err(RecutRefusal::Incomplete(source));
            }
        }
        Ok(proposal)
    }

    /// `after` counts output ticks from the first angle. A cut can
    /// switch angle between two presentations of the same timestamp.
    pub fn new(insert: Insert, angles: [T; 2], after: u64) -> Option<Self> {
        let change = insert.start.checked_add(after)?;
        if after == 0 || change >= insert.end || angles[0] == angles[1] {
            return None;
        }
        Some(Self {
            insert,
            change,
            angles,
        })
    }

    pub fn change(self) -> u64 {
        self.change
    }

    pub fn angles(self) -> [T; 2] {
        self.angles
    }

    pub fn select(self, presentation: u64) -> Option<(T, u64)> {
        let timestamp = self.insert.timestamp(presentation)?;
        Some((
            self.angles[usize::from(presentation >= self.change)],
            timestamp,
        ))
    }
}

impl Insert {
    pub fn new(recorded: std::ops::Range<u64>, start: u64) -> Option<Self> {
        Self::at_speed(recorded, start, ReplaySpeed::Normal)
    }

    pub fn at_speed(
        recorded: std::ops::Range<u64>,
        start: u64,
        speed: ReplaySpeed,
    ) -> Option<Self> {
        if recorded.is_empty() || recorded.end > start {
            return None;
        }
        let duration = (recorded.end - recorded.start).checked_mul(speed.repeats())?;
        Some(Self {
            first: recorded.start,
            start,
            end: start.checked_add(duration)?,
            speed,
        })
    }

    pub fn speed(self) -> ReplaySpeed {
        self.speed
    }

    pub fn presentation(self) -> std::ops::Range<u64> {
        self.start..self.end
    }

    pub fn recorded(self) -> std::ops::Range<u64> {
        self.first..self.first + (self.end - self.start) / self.speed.repeats()
    }

    /// Outside the insert the caller continues its original schedule.
    /// A missing picture *inside* the range is still requested by its
    /// original timestamp; never fall through to a newer picture.
    pub fn timestamp(self, presentation: u64) -> Option<u64> {
        self.presentation()
            .contains(&presentation)
            .then(|| self.first + (presentation - self.start) / self.speed.repeats())
    }
}

#[test]
fn repeated_outputs_keep_one_original_timestamp_and_independent_angle_deadlines() {
    for speed in [ReplaySpeed::Half, ReplaySpeed::Quarter] {
        let repeats = speed.repeats();
        let insert = Insert::at_speed(127..139, 574, speed).unwrap();
        assert_eq!(insert.recorded(), 127..139);
        assert_eq!(insert.presentation(), 574..574 + 12 * repeats);
        assert_eq!(insert.speed(), speed);
        let old = AngleCut::new(insert, ['B', 'F'], 1).unwrap();
        let new = AngleCut::new(insert, ['B', 'A'], 2).unwrap();
        assert_eq!(old.select(573), None);
        assert_eq!(old.select(574), Some(('B', 127)));
        assert_eq!(old.select(575), Some(('F', 127)));
        assert_eq!(new.select(575), Some(('B', 127)));
        assert_eq!(old.first_change(new), Ok(575));
        assert_eq!(
            old.recut(new, 574, 575, |_, range| range == (127..139)),
            Ok(new)
        );
        assert_eq!(
            old.recut(new, 575, 575, |_, _| true),
            Err(RecutRefusal::DispatchStarted)
        );
        for i in 0..12 * repeats {
            assert_eq!(insert.timestamp(574 + i), Some(127 + i / repeats));
        }
        assert_eq!(insert.timestamp(574 + 12 * repeats), None);
        let normal = AngleCut::new(Insert::new(127..139, 574).unwrap(), ['B', 'F'], 1).unwrap();
        assert_eq!(old.first_change(normal), Err(RecutRefusal::DifferentInsert));
    }
}

#[test]
fn slow_replay_checks_duration_and_end_overflow_separately() {
    let max = u64::MAX;
    assert!(Insert::at_speed(0..max / 2 + 1, max / 2 + 1, ReplaySpeed::Half).is_none());
    assert!(Insert::at_speed(5..7, max - 7, ReplaySpeed::Quarter).is_none());
    let last = Insert::at_speed(5..7, max - 8, ReplaySpeed::Quarter).unwrap();
    assert_eq!(last.timestamp(max - 1), Some(6));
    assert_eq!(last.timestamp(max), None);
}

#[test]
fn first_affected_dispatch_matches_every_source_in_both_edits() {
    let insert = Insert::new(127..177, 1627).unwrap();
    for a in 1..50 {
        let old = AngleCut::new(insert, ['B', 'F'], a).unwrap();
        for b in 1..50 {
            for pair in [['B', 'F'], ['B', 'G'], ['F', 'B'], ['G', 'F']] {
                let new = AngleCut::new(insert, pair, b).unwrap();
                let expected = insert
                    .presentation()
                    .find(|&i| old.select(i) != new.select(i));
                assert_eq!(
                    old.first_change(new),
                    expected.ok_or(RecutRefusal::Unchanged)
                );
                assert_eq!(old.first_change(new), new.first_change(old));
            }
        }
    }
}

#[test]
fn recut_checks_both_complete_holds_before_the_first_dispatch() {
    let insert = Insert::new(127..152, 627).unwrap();
    let old = AngleCut::new(insert, ['H', 'A'], 14).unwrap();
    let proposed = AngleCut::new(insert, ['B', 'F'], 7).unwrap();
    let held = |id, range| matches!(id, 'B' | 'F') && range == (127..152);
    assert_eq!(old.recut(proposed, 610, 611, held), Ok(proposed));
    for t in [611, 612, u64::MAX] {
        assert_eq!(
            old.recut(proposed, t, 611, |_, _| panic!()),
            Err(RecutRefusal::DispatchStarted)
        );
    }
    for absent in ['B', 'F'] {
        assert_eq!(
            old.recut(proposed, 610, 611, |id, _| id != absent),
            Err(RecutRefusal::Incomplete(absent))
        );
    }
    assert_eq!(old.recut(old, 610, 611, held), Err(RecutRefusal::Unchanged));
    for other in [Insert::new(128..153, 627), Insert::new(127..152, 628)] {
        let wrong = AngleCut::new(other.unwrap(), ['B', 'F'], 7).unwrap();
        assert_eq!(
            old.recut(wrong, 610, 611, held),
            Err(RecutRefusal::DifferentInsert)
        );
    }
    assert_eq!(old.select(634), Some(('H', 134)));
    assert_eq!(proposed.select(634), Some(('F', 134)));
}

#[test]
fn extending_an_on_air_angle_closes_at_the_old_cut() {
    let insert = Insert::new(127..177, 1627).unwrap();
    let old = AngleCut::new(insert, ['B', 'F'], 30).unwrap();
    let new = AngleCut::new(insert, ['B', 'A'], 49).unwrap();
    let deadline = old.first_change(new).unwrap() - 16;
    assert_eq!(deadline, 1641);
    assert_eq!(old.recut(new, 1640, deadline, |_, _| true), Ok(new));
    assert_eq!(
        old.recut(new, 1641, deadline, |_, _| true),
        Err(RecutRefusal::DispatchStarted)
    );
}

#[test]
fn cut_requires_both_angles_and_preserves_the_original_clock() {
    let insert = Insert::new(127..152, 574).unwrap();
    let sources = [12_u128, 45_u128];
    for after in [1, 7, 24] {
        let cut = AngleCut::new(insert, sources, after).unwrap();
        assert_eq!(cut.select(573), None);
        assert_eq!(cut.select(574), Some((12, 127)));
        assert_eq!(cut.select(cut.change() - 1), Some((12, 126 + after)));
        assert_eq!(cut.select(cut.change()), Some((45, 127 + after)));
        assert_eq!(cut.select(598), Some((45, 151)));
        assert_eq!(cut.select(599), None);
    }
    for invalid in [0, 25, u64::MAX] {
        assert!(AngleCut::new(insert, sources, invalid).is_none());
    }
    assert!(AngleCut::new(insert, [12, 12], 7).is_none());
}

#[test]
fn a_cut_changes_source_without_moving_media_or_presentation_time() {
    use crate::{Budget, Decision, Pair};
    let epoch = 89_901_260_000;
    let replay = Insert::new(epoch..epoch + 25, epoch + 1500).unwrap();
    assert_eq!(replay.recorded(), epoch..epoch + 25);
    assert_eq!(replay.timestamp(epoch + 1499), None);
    assert_eq!(replay.timestamp(epoch + 1525), None);
    let budget = Budget {
        read: 1,
        process: 15,
        publish: 1,
        eager: 0,
    };
    for i in 0..25 {
        let presentation = epoch + 1500 + i;
        let timestamp = replay.timestamp(presentation).unwrap();
        let pair = if i < 13 {
            Pair {
                source: 1,
                proxy: 2,
                production: 3,
            }
        } else {
            Pair {
                source: 4,
                proxy: 5,
                production: 6,
            }
        };
        let decision = Decision {
            source: pair.source,
            timestamp,
            presentation,
            transform: 7,
            revision: 1,
        };
        let plan = budget.plan(epoch + 25, pair, decision).unwrap();
        assert_eq!(plan.production.timestamp, epoch + i);
        assert_eq!(plan.production.flow, if i < 13 { 3 } else { 6 });
        assert_eq!(plan.proxy.timestamp, epoch + i);
        assert_eq!(plan.demand().source, epoch + i);
        assert_eq!(plan.delivery, presentation - 16);
    }
}

#[test]
fn only_complete_representable_ranges_can_be_scheduled() {
    assert_eq!(Insert::new(5..5, 10), None);
    assert_eq!(Insert::new(5..11, 10), None);
    assert_eq!(Insert::new(0..2, u64::MAX - 1), None);
    let last = Insert::new(1..2, u64::MAX - 1).unwrap();
    assert_eq!(last.timestamp(u64::MAX - 1), Some(1));
    assert_eq!(last.timestamp(u64::MAX), None);
}
