//! Distinguish a busy JPEG worker from a wait behind other cameras.
use super::*;

#[derive(Deserialize, Copy, Clone, PartialEq)]
pub(super) struct Timing {
    previous_finish_us: Option<u64>,
    first_check_us: u64,
    between_runqueue_us: Option<u32>,
}

impl Desk {
    pub(super) fn valid_sampler(&self, m: &ProxyMiss, width: usize) -> bool {
        let Some(t) = m.sampler else {
            return true;
        };
        let first = m.camera / width * width;
        let batch = |source| {
            self.slowest_batches
                .as_ref()?
                .iter()
                .find(|(i, b)| *i == source && b.first == first)
                .map(|(_, b)| b)
        };
        if t.first_check_us < self.phase_us
            || t.first_check_us > m.check_us
            || (m.camera == first && t.first_check_us != m.check_us)
            || batch(m.source).is_some_and(|b| b.check_us != t.first_check_us)
            || self.misses(m.source).iter().any(|other| {
                other.camera / width == m.camera / width
                    && (other.sampler != Some(t)
                        || (other.camera < m.camera && other.miss_us > m.check_us))
            })
        {
            return false;
        }
        let Some(previous) = t.previous_finish_us else {
            return m.source == 0 && t.between_runqueue_us.is_none();
        };
        let Some(prior) = m.source.checked_sub(1) else {
            return false;
        };
        let last = self.finish_us.samples[prior];
        let check = PERIOD.saturating_add(t.first_check_us);
        previous >= self.phase_us
            && previous <= last
            && previous <= check
            && (batch(prior).is_none() || previous == last)
            && t.between_runqueue_us
                .is_none_or(|q| u64::from(q) <= clock_allowance(check - previous))
    }

    pub(super) fn sampler_detail(&self, source: usize, selected: usize) -> Option<String> {
        let misses = self.misses(source);
        let m = misses.get(selected.checked_rem(misses.len())?)?;
        let t = m.sampler?;
        let ms = |us: u64| us as f64 / 1000.;
        let previous = t.previous_finish_us.map_or_else(
            || "First batch".into(),
            |last| {
                let over = last.saturating_sub(PERIOD + self.phase_us);
                if over == 0 {
                    "Previous batch clear".into()
                } else {
                    format!("Previous batch ran {:.2} ms into sample", ms(over))
                }
            },
        );
        let queue = t.between_runqueue_us.map_or_else(String::new, |q| {
            format!(" · {:.2} ms queued between batches", ms(q.into()))
        });
        Some(format!(
            "JPEG · {previous} · First check +{:.2} ms{queue} · Earlier reads {:.2} ms",
            ms(t.first_check_us),
            ms(m.check_us - t.first_check_us)
        ))
    }
}

#[test]
fn sampler_separates_previous_work_queue_time_and_sibling_checks() {
    let mut d = super::tests::fixture().desk;
    d.phase_us = 2000;
    d.finish_us.samples[9] = 38500;
    d.finish_us.samples[10] = 19400;
    let t = Timing {
        previous_finish_us: Some(23000),
        first_check_us: 3500,
        between_runqueue_us: Some(300),
    };
    let miss = |camera, check_us, miss_us| ProxyMiss {
        camera,
        check_us,
        miss_us,
        source: 10,
        status: None,
        sampler: Some(t),
        render_start_us: None,
        render_cpu_us: None,
        render_wait_us: None,
        publish_start_us: None,
        published_us: None,
    };
    d.miss_checks = Some(vec![miss(2, 3500, 14100), miss(3, 14200, 14400)]);
    assert!(d.misses(10).iter().all(|m| d.valid_sampler(m, 2)));
    let line = d.sampler_detail(10, 1).unwrap();
    assert!(line.contains("1.00 ms into sample"));
    assert!(line.contains("0.30 ms queued"));
    assert!(line.contains("Earlier reads 10.70 ms"));
    assert!(d.sampler_detail(9, 0).is_none());
    assert!(!d.valid_sampler(&d.misses(10)[1], 1));
    d.miss_checks.as_mut().unwrap()[0].miss_us = 14300;
    assert!(!d.valid_sampler(&d.misses(10)[1], 2));
    d.miss_checks = Some(vec![miss(2, 3500, 14100)]);
    for (previous, queued) in [(None, None), (Some(23501), None), (Some(23000), Some(800))] {
        d.miss_checks.as_mut().unwrap()[0].sampler = Some(Timing {
            previous_finish_us: previous,
            between_runqueue_us: queued,
            ..t
        });
        assert!(!d.valid_sampler(&d.misses(10)[0], 2));
    }
    let mut first = miss(2, 3500, 14100);
    first.source = 0;
    first.sampler = Some(Timing {
        previous_finish_us: None,
        between_runqueue_us: None,
        ..t
    });
    assert!(d.valid_sampler(&first, 2));
    first.sampler = Some(t);
    assert!(!d.valid_sampler(&first, 2));
}
