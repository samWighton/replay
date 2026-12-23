//! Camera decisions on the presentation clock of a single held insert.
use crate::{Insert, RecutRefusal};

/// A fixed number of cuts. The Source can recur after an intervening
/// shot. Every presentation keeps the insert's original media time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AngleSequence<T, const N: usize> {
    insert: Insert,
    first: T,
    changes: [(u64, T); N],
}

impl<T: Copy + Eq, const N: usize> AngleSequence<T, N> {
    /// Offsets count output ticks since entry, including repeats.
    /// Require an actual camera change and at least one output per shot.
    pub fn new(insert: Insert, first: T, mut offsets: [(u64, T); N]) -> Option<Self> {
        let range = insert.presentation();
        let mut previous = (range.start, first);
        for (tick, camera) in &mut offsets {
            *tick = range.start.checked_add(*tick)?;
            if *tick <= previous.0 || *tick >= range.end || *camera == previous.1 {
                return None;
            }
            previous = (*tick, *camera);
        }
        Some(Self {
            insert,
            first,
            changes: offsets,
        })
    }

    pub fn first(&self) -> T {
        self.first
    }

    /// Absolute presentation tick and incoming Source for each cut.
    pub fn changes(&self) -> &[(u64, T); N] {
        &self.changes
    }

    pub fn select(&self, presentation: u64) -> Option<(T, u64)> {
        let timestamp = self.insert.timestamp(presentation)?;
        let n = self.changes.partition_point(|&(at, _)| at <= presentation);
        let source = self.changes[..n].last().map_or(self.first, |&(_, s)| s);
        Some((source, timestamp))
    }

    /// Find the first affected dispatch without walking a long clip.
    /// Matching prefixes can stay on air while later cuts are changed.
    pub fn first_change<const M: usize>(
        &self,
        proposal: &AngleSequence<T, M>,
    ) -> Result<u64, RecutRefusal<T>> {
        if self.insert != proposal.insert {
            return Err(RecutRefusal::DifferentInsert);
        }
        if self.first != proposal.first {
            return Ok(self.insert.presentation().start);
        }
        let common = self
            .changes
            .iter()
            .zip(&proposal.changes)
            .take_while(|(a, b)| a == b)
            .count();
        self.changes
            .get(common)
            .into_iter()
            .chain(proposal.changes.get(common))
            .map(|&(at, _)| at)
            .min()
            .ok_or(RecutRefusal::Unchanged)
    }

    /// Resolve the dispatch deadline from the first changed presentation.
    /// Admission is atomic across all proposed angles. A held Source
    /// must cover the whole mark even if only one of its shots survives.
    pub fn recut<const M: usize>(
        &self,
        proposal: AngleSequence<T, M>,
        now: u64,
        dispatch: impl FnOnce(u64) -> u64,
        held: impl Fn(T, std::ops::Range<u64>) -> bool,
    ) -> Result<AngleSequence<T, M>, RecutRefusal<T>> {
        let first = self.first_change(&proposal)?;
        if now >= dispatch(first) {
            return Err(RecutRefusal::DispatchStarted);
        }
        for camera in
            std::iter::once(proposal.first).chain(proposal.changes.iter().map(|&(_, s)| s))
        {
            if !held(camera, self.insert.recorded()) {
                return Err(RecutRefusal::Incomplete(camera));
            }
        }
        Ok(proposal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AngleCut, ReplaySpeed};

    #[test]
    fn three_angles_can_present_one_grain_then_return_to_the_first() {
        let clip = Insert::at_speed(100..150, 547, ReplaySpeed::Quarter).unwrap();
        let shots = AngleSequence::new(clip, 'B', [(97, 'F'), (98, 'H'), (99, 'B')]).unwrap();
        assert_eq!(shots.changes(), &[(644, 'F'), (645, 'H'), (646, 'B')]);
        assert_eq!(
            [643, 644, 645, 646].map(|t| shots.select(t).unwrap()),
            [('B', 124), ('F', 124), ('H', 124), ('B', 124)]
        );
        assert_eq!(shots.select(546), None);
        assert_eq!(shots.select(747), None);
        assert_eq!(shots.select(746), Some(('B', 149)));
        for after in [0, 97, 96, 200, u64::MAX] {
            assert!(AngleSequence::new(clip, 'B', [(97, 'F'), (after, 'A')]).is_none());
        }
        assert!(AngleSequence::new(clip, 'B', [(97, 'F'), (98, 'F')]).is_none());
    }

    #[test]
    fn first_change_matches_selection_even_when_adding_or_removing_a_cut() {
        let clip = Insert::new(1..9, 100).unwrap();
        let prior = AngleSequence::new(clip, 'B', [(3, 'F')]).unwrap();
        let single = AngleCut::new(clip, ['B', 'F'], 3).unwrap();
        for tick in 99..110 {
            assert_eq!(prior.select(tick), single.select(tick));
        }
        for a in 1..7 {
            for b in a + 1..8 {
                for cameras in [['B', 'F', 'B'], ['B', 'G', 'H'], ['G', 'F', 'B']] {
                    let new =
                        AngleSequence::new(clip, cameras[0], [(a, cameras[1]), (b, cameras[2])])
                            .unwrap();
                    let tick = (100..108)
                        .find(|&t| prior.select(t) != new.select(t))
                        .unwrap();
                    assert_eq!(prior.first_change(&new), Ok(tick));
                    assert_eq!(new.first_change(&prior), Ok(tick));
                }
            }
        }
    }

    #[test]
    fn suffix_admission_requires_notice_and_all_sources() {
        let clip = Insert::new(1..9, 100).unwrap();
        let prior = AngleSequence::new(clip, 'B', [(3, 'F')]).unwrap();
        let next = AngleSequence::new(clip, 'B', [(3, 'F'), (7, 'A')]).unwrap();
        let dispatch = |tick| tick - 2;
        assert_eq!(
            prior.recut(next, 104, dispatch, |_, r| r == (1..9)),
            Ok(next)
        );
        assert_eq!(
            prior.recut(next, 105, dispatch, |_, _| panic!()),
            Err(RecutRefusal::DispatchStarted)
        );
        assert_eq!(
            prior.recut(next, 104, dispatch, |s, _| s != 'A'),
            Err(RecutRefusal::Incomplete('A'))
        );
        assert_eq!(prior.first_change(&prior), Err(RecutRefusal::Unchanged));
        assert_eq!(prior.select(107), Some(('F', 8)));
    }
}
