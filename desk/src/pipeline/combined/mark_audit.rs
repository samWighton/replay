//! Reconstruct the protected-picture checks independently of the
//! interleaved Programme and partner deliveries.
use super::*;

#[derive(Deserialize)]
pub(super) struct Audit {
    first: usize,
    stride: usize,
    verified_bytes: usize,
    checks: Vec<(usize, usize, u64, u64)>,
}

impl Report {
    pub(super) fn valid_audit(&self) -> bool {
        let Some(a) = &self.mark_audit else {
            return true;
        };
        let (Some(entry), Some(mask), Some(slots)) = (
            self.replay_start,
            self.held_camera_mask,
            self.slots_per_input,
        ) else {
            return false;
        };
        let delay = READ + self.retained_extra_ticks;
        let mut limit = entry + delay;
        if let Some(c) = &self.grade.recut {
            limit = limit.min(c.request_turn(entry, delay));
        }
        let length = self.mark_len();
        if a.first != self.mark().end + slots
            || [8, 4, 2, 1]
                .into_iter()
                .find(|&n| a.first + n * length <= limit)
                != Some(a.stride)
            || a.checks.len() != length * mask.count_ones() as usize
            || a.verified_bytes != a.checks.len() * replay_processing::v210::FRAME_BYTES
        {
            return false;
        }
        let width = 8 / self.shards;
        let phase = self.capture_phase_us.unwrap_or(self.hq_phase_us);
        let mut checks = a.checks.iter();
        for tick in a.first..a.first + length * a.stride {
            let Some(&end) = self.capture_finish_us.samples.get(tick) else {
                return false;
            };
            let mut previous = [phase; 8];
            let slow = self
                .capture_finish_us
                .slowest_shards
                .as_ref()
                .and_then(|rows| rows.iter().find(|row| row.source == tick));
            for id in ((tick - a.first) % a.stride..8).step_by(a.stride) {
                if mask & (1 << id) == 0 {
                    continue;
                }
                let Some(&(at, camera, begin, finish)) = checks.next() else {
                    return false;
                };
                let shard = id / width;
                if (at, camera) != (tick, id)
                    || begin < phase + self.shard_shift(id)
                    || begin < previous[shard]
                    || finish < begin
                    || finish > end
                {
                    return false;
                }
                if let Some(row) = slow.filter(|row| row.first_camera == shard * width) {
                    let step = id % width
                        + if self.capture_finish_us.capture_first {
                            width
                        } else {
                            0
                        };
                    let start = if step == 0 {
                        row.start_us
                    } else {
                        row.through_us[step - 1]
                    };
                    if begin < start || finish > row.through_us[step] {
                        return false;
                    }
                }
                previous[shard] = finish;
            }
        }
        checks.next().is_none()
    }
    pub(super) fn audit_receipt(&self, source: usize, id: usize) -> Option<(usize, u64)> {
        let a = self.mark_audit.as_ref()?;
        let tick = a.first + source.checked_sub(self.mark().start)? * a.stride + id % a.stride;
        let i = a
            .checks
            .binary_search_by_key(&(tick, id), |r| (r.0, r.1))
            .ok()?;
        let (_, _, begin, end) = a.checks[i];
        Some((tick, end - begin))
    }
}

#[test]
fn retained_receipts_require_exact_coverage_and_order() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(547);
    r.replay_source = Some(100);
    r.retained_extra_ticks = 23;
    r.slots_per_input = Some(64);
    r.held_camera_mask = Some(0b10000001);
    r.shards = 4;
    r.capture_phase_us = Some(4000);
    r.capture_finish_us.samples = vec![12000; 800];
    r.mark_audit = Some(Audit {
        first: 189,
        stride: 8,
        verified_bytes: 50 * replay_processing::v210::FRAME_BYTES,
        checks: (0..25)
            .flat_map(|i| [0, 7].map(|id| (189 + i * 8 + id, id, 8500, 9200)))
            .collect(),
    });
    assert!(r.valid_audit());
    assert_eq!(r.audit_receipt(124, 7), Some((388, 700)));
    assert_eq!(r.audit_receipt(124, 6), None);
    for bad in [
        (388, 0, 8500, 9200),
        (388, 7, 3999, 9200),
        (388, 7, 8500, 12001),
        (389, 7, 8500, 9200),
        (388, 7, 9200, 9100),
    ] {
        r.mark_audit.as_mut().unwrap().checks[49] = bad;
        assert!(!r.valid_audit());
    }
    r.mark_audit.as_mut().unwrap().checks.pop();
    assert!(!r.valid_audit());
}
