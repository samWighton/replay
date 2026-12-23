//! A unit-speed replay of already recorded pictures on a running
//! presentation clock. Camera selection remains a separate decision.

/// One complete recorded range inserted at a specific presentation tick.
/// Both clocks use 50 Hz ticks in the same epoch. Endpoints are exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insert {
    first: u64,
    start: u64,
    end: u64,
}

impl Insert {
    pub fn new(recorded: std::ops::Range<u64>, start: u64) -> Option<Self> {
        if recorded.is_empty() || recorded.end > start {
            return None;
        }
        Some(Self {
            first: recorded.start,
            start,
            end: start.checked_add(recorded.end - recorded.start)?,
        })
    }

    pub fn presentation(self) -> std::ops::Range<u64> {
        self.start..self.end
    }

    pub fn recorded(self) -> std::ops::Range<u64> {
        self.first..self.first + (self.end - self.start)
    }

    /// Outside the insert the caller continues its original schedule.
    /// A missing picture *inside* the range is still requested by its
    /// original timestamp; never fall through to a newer picture.
    pub fn timestamp(self, presentation: u64) -> Option<u64> {
        self.presentation()
            .contains(&presentation)
            .then(|| self.first + (presentation - self.start))
    }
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
