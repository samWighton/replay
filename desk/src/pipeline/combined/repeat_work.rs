//! A grade may be shared only within one original picture and look.
//! Every output still has its own delivery and deadline.
use super::{Grade, PERIOD, Report, clock_allowance};

impl Grade {
    fn saved(&self, i: usize) -> bool {
        self.cached_grades
            .as_ref()
            .is_some_and(|rows| rows.binary_search(&i).is_ok())
    }

    fn valid_saved(&self) -> bool {
        let Some(saved) = &self.cached_grades else {
            return true;
        };
        let Some(shared) = &self.shared_grades else {
            return false;
        };
        // The spare is retained only for a verified batch which had
        // at least one in-flight follower of its own.
        shared.len() <= 200
            && saved.len() <= shared.len()
            && saved.windows(2).all(|p| p[0] < p[1])
            && saved.iter().all(|&i| {
                self.shared_from(i).is_some_and(|from| {
                    shared
                        .iter()
                        .any(|&(other, leader)| leader == from && !self.saved(other))
                })
            })
    }

    pub(super) fn shared_from(&self, i: usize) -> Option<usize> {
        let rows = self.shared_grades.as_ref()?;
        let at = rows.binary_search_by_key(&i, |pair| pair.0).ok()?;
        Some(rows[at].1)
    }
}

impl Report {
    pub(super) fn valid_repeat_work(&self) -> bool {
        let g = &self.grade;
        if !g.valid_saved() {
            return false;
        }
        let Some(work) = &g.replay_work else {
            return g.shared_grades.is_none() && g.repeat_copy_cpu_us.is_none();
        };
        let Some(start) = self.replay_start.filter(|_| g.replay_repeats.is_some()) else {
            return false;
        };
        let range = start..start + g.replay_ticks();
        let samples = &g.finish_us.samples;
        if !work
            .iter()
            .map(|&(i, _)| i)
            .eq(range.clone().filter(|&i| samples[i].is_some()))
            || !work.iter().all(|&(i, cpu)| {
                cpu <= clock_allowance(samples[i].unwrap())
                    && g.job(i).is_none_or(|job| job.render_cpu_us == cpu)
            })
        {
            return false;
        }
        let Some(shared) = &g.shared_grades else {
            return g.repeat_copy_cpu_us.is_none();
        };
        let Some(copy_us) = g.repeat_copy_cpu_us else {
            return false;
        };
        let look = |i| g.look.as_ref().is_some_and(|l| l.contains(i));
        let paired = |&(i, from): &(usize, usize)| {
            if from >= i || !range.contains(&from) || !range.contains(&i) {
                return false;
            }
            let (Some(finish), Some(leader)) = (samples[i], samples[from]) else {
                return false;
            };
            self.replayed(i) == self.replayed(from)
                && g.camera(i) == g.camera(from)
                && look(i) == look(from)
                && shared.binary_search_by_key(&from, |row| row.0).is_err()
                && leader.saturating_sub(finish) <= (i - from) as u64 * PERIOD
        };
        shared.len() <= work.len()
            && (!shared.is_empty() || copy_us == 0)
            && shared.windows(2).all(|p| p[0].0 < p[1].0)
            && shared.iter().all(paired)
            && copy_us
                <= work
                    .iter()
                    .filter(|(i, _)| shared.iter().any(|pair| pair.1 == *i))
                    .map(|&(i, cpu)| clock_allowance(samples[i].unwrap()).saturating_sub(cpu))
                    .fold(0, u64::saturating_add)
    }

    pub(super) fn repeat_detail(&self, i: usize) -> Option<String> {
        let g = &self.grade;
        let (_, cpu) = g.replay_work.as_ref()?.iter().find(|row| row.0 == i)?;
        let finish = g.finish_us.samples[i]?;
        let operation = match g.shared_from(i) {
            Some(from) if g.saved(i) => {
                format!("Saved grade from {} · Transfer", self.replay_position(from))
            }
            Some(from) => format!(
                "Shared grade from {} · Transfer",
                self.replay_position(from)
            ),
            None if g.job(i).is_some() => return None,
            None => "Render".to_string(),
        };
        Some(format!(
            "{} {} · {operation} CPU {:.3} ms · Verified +{:.3} ms",
            g.angle(i),
            self.replay_position(i),
            *cpu as f64 / 1000.,
            finish as f64 / 1000.
        ))
    }
}

#[test]
fn joining_a_render_does_not_prove_queue_delay() {
    let row = super::GradeJob {
        source: 12,
        camera: Some(0),
        alternate: None,
        worker: 0,
        submitted_us: 10,
        started_us: 100,
        rendered_us: 120,
        finish_us: 140,
        render_cpu_us: 15,
        sleep_us: 0,
    };
    assert_eq!(row.crossed(50, true), Some("before repeat transfer"));
    assert_eq!(row.crossed(50, false), Some("in queue"));
    assert_eq!(row.crossed(110, true), Some("during repeat transfer"));
    assert_eq!(row.crossed(120, true), Some("during repeat transfer"));
    assert_eq!(row.crossed(121, true), Some("at check + offer"));
}

#[test]
fn repeats_require_prior_verified_output_with_same_angle_timestamp_and_look() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_len = Some(2);
    r.grade.replay_repeats = Some(4);
    r.grade.replay_cut = Some((50, 1, 52, 5));
    r.grade.replay_work = Some((50..58).map(|i| (i, 1)).collect());
    r.grade.repeat_copy_cpu_us = Some(100);
    for invalid in [
        vec![(52, 51)],
        vec![(54, 53)],
        vec![(55, 55)],
        vec![(55, 56)],
        vec![(55, 54), (56, 55)],
        vec![(55, 54), (55, 54)],
        vec![(usize::MAX, 54)],
    ] {
        r.grade.shared_grades = Some(invalid);
        assert!(!r.valid_repeat_work());
    }
    r.grade.shared_grades = Some(vec![(51, 50), (53, 52), (55, 54), (56, 54)]);
    assert!(r.valid_repeat_work());
    for invalid in [
        vec![54],
        vec![56, 56],
        vec![55, 56],
        vec![51],
        vec![usize::MAX],
    ] {
        r.grade.cached_grades = Some(invalid);
        assert!(!r.valid_repeat_work());
    }
    r.grade.cached_grades = Some(vec![56]);
    assert!(r.valid_repeat_work());
    assert!(
        r.repeat_detail(56)
            .unwrap()
            .contains("Saved grade from 9 (1/4)")
    );
    r.grade.repeat_copy_cpu_us = Some(u64::MAX);
    assert!(!r.valid_repeat_work());
    r.grade.repeat_copy_cpu_us = Some(100);
    assert!(
        r.repeat_detail(55)
            .unwrap()
            .contains("Shared grade from 9 (1/4)")
    );
    r.grade.look = Some(
        serde_json::from_value(
            serde_json::json!({"start":55,"end":58,"process_list":"different","verified":3}),
        )
        .unwrap(),
    );
    assert!(!r.valid_repeat_work());
    r.grade.look = None;
    r.grade.finish_us.samples[54] = None;
    assert!(!r.valid_repeat_work());
}
