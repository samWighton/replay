//! Borrow committed ranges directly for synchronous status requests.
//! The snapshot API remains available when the store must be mutated
//! before the caller has finished consuming its ranges.
use super::{Range, Residency};

impl Residency {
    /// Prefer a linear snapshot for status scans with many short
    /// intervals. Count actual gaps so a long break between a protected
    /// mark and the rolling tail still takes the direct path.
    pub fn fragmented(&self, range: Range<u64>) -> bool {
        let end = self.before(range.end);
        let start = self.before(range.start).min(end);
        let count = end - start;
        if count <= 64 {
            return false;
        }
        let span = self.tick(self.by_source[end - 1]) - self.tick(self.by_source[start]);
        // At most one new run per missing tick.
        span >= count as u64 + 63 && self.coverage(range).nth(16).is_some()
    }

    /// Maximal committed intervals within `range`, including cells on
    /// loan to readers. Work is bounded by committed cells, even across
    /// very large timestamp gaps.
    pub fn coverage(&self, range: Range<u64>) -> impl Iterator<Item = Range<u64>> + '_ {
        let end = self.before(range.end);
        let mut slots = &self.by_source[self.before(range.start).min(end)..end];
        std::iter::from_fn(move || {
            let start = self.tick(*slots.first()?);
            let len = slots.len();
            // In a sorted unique index the distance from the first
            // tick equals the index up to (and only up to) the first gap.
            let contiguous = |i: usize| self.tick(slots[i]) - start == i as u64;
            let count = if len == 1 || !contiguous(1) {
                1
            } else if contiguous(len - 1) {
                len
            } else {
                // Grow the search with this run, not the entire store.
                let (mut lo, mut hi) = (1, 2);
                while hi < len && contiguous(hi) {
                    lo = hi;
                    hi *= 2;
                }
                hi = hi.min(len - 1);
                while lo + 1 < hi {
                    let mid = lo + (hi - lo) / 2;
                    if contiguous(mid) {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                hi
            };
            slots = &slots[count..];
            Some(start..start + count as u64)
        })
    }

    /// Intersect committed runs without copying both indexes into
    /// scratch space. A longer run can overlap several shorter runs.
    pub fn common_coverage<'a>(
        &'a self,
        other: &'a Self,
        range: Range<u64>,
    ) -> impl Iterator<Item = Range<u64>> + 'a {
        let mut left = self.coverage(range.clone()).peekable();
        let mut right = other.coverage(range).peekable();
        std::iter::from_fn(move || {
            loop {
                let (a, b) = (left.peek()?, right.peek()?);
                let overlap = a.start.max(b.start)..a.end.min(b.end);
                let (advance_left, advance_right) = (a.end <= b.end, b.end <= a.end);
                if advance_left {
                    left.next();
                }
                if advance_right {
                    right.next();
                }
                if !overlap.is_empty() {
                    return Some(overlap);
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_FRAMES;

    fn store(bits: u64, origin: u64) -> Residency {
        let mut s = Residency::new(64);
        for i in 0..64 {
            if bits & (1 << i) != 0 {
                let req = s.capture(origin + i).unwrap();
                s.complete(req.buffer, true);
            }
        }
        s
    }

    #[test]
    fn a_distant_mark_is_not_a_fragmented_tail() {
        let mut s = Residency::new(256);
        for i in (0..50).chain(10_000..10_100) {
            let w = s.capture(i).unwrap();
            s.complete(w.buffer, true);
        }
        assert!(!s.fragmented(0..u64::MAX));
        for i in (10_101..10_201).step_by(2) {
            let w = s.capture(i).unwrap();
            s.complete(w.buffer, true);
        }
        assert!(s.fragmented(0..u64::MAX));
        assert!(!s.fragmented(0..10_100));
        assert!(!s.fragmented(10_150..u64::MAX));
    }

    #[test]
    fn borrowed_runs_match_snapshots_for_every_gap_and_clipped_range() {
        let mut scratch = [[0; MAX_FRAMES]; 2];
        for origin in [0, u64::MAX - 64] {
            let full = store(u64::MAX, origin);
            let fragmented = store(0xaaaa_0fff_0103_5555, origin);
            for n in 0..64 {
                let a = store(u64::MAX ^ (1 << n), origin);
                for b in [&full, &fragmented] {
                    for (from, to) in [(0, 64), (0, n), (n, 64), (5, 51), (42, 17), (27, 27)] {
                        let bounds = origin + from..origin + to;
                        assert!(
                            a.coverage(bounds.clone())
                                .eq(a.available(bounds.clone(), &mut scratch[0]))
                        );
                        assert!(a.common_coverage(b, bounds.clone()).eq(a.common(
                            b,
                            bounds.clone(),
                            &mut scratch
                        )));
                        assert!(b.common_coverage(&a, bounds.clone()).eq(a.common(
                            b,
                            bounds,
                            &mut scratch
                        )));
                    }
                }
            }
        }
    }
}
