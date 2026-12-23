use super::{PERIOD, Programme, is_cut, ordered};
use serde::Deserialize;

// Staging is relative to the preceding tick. The publication decision
// and completion of byte verification are relative to presentation.
#[derive(Deserialize)]
pub(super) struct Turn(u64, u64, Option<u64>);

impl super::packed::Row for Turn {
    const WIDTH: usize = 3;
    fn read(mut next: impl FnMut() -> u64) -> Self {
        Self(next(), next(), Some(next()))
    }
}

impl Programme {
    pub(super) fn valid_turns(&self) -> bool {
        let (turns, busy) = match (&self.turn_us, &self.slot_busy) {
            (None, None) => {
                return self.cut_slip_us == 0 && self.phase_us == 0 && self.early_copy_us.is_none();
            }
            (Some(turns), Some(busy)) => (turns, busy),
            _ => return false,
        };
        if self.cut_slip_us > 40_000
            || self.phase_us >= PERIOD
            || (self.phase_us != 0 && self.cut_slip_us != 0)
            || turns.len() != self.offset_us.len()
            || self
                .early_copy_us
                .as_ref()
                .is_some_and(|rows| rows.len() != turns.len())
            || !ordered(busy, turns.len())
            || busy
                .iter()
                .any(|i| self.black_staged.binary_search(i).is_err())
        {
            return false;
        }
        let mut previous = 0;
        for (i, (&Turn(stage, start, checked), &published)) in
            turns.iter().zip(&self.offset_us).enumerate()
        {
            if start < self.phase_us || (is_cut(i) && start < self.cut_slip_us) {
                return false;
            }
            // One clocked output thread: it must finish checking (or
            // skipping) i-1 before it can stage i, on the same boundary.
            if previous > stage || stage.saturating_sub(PERIOD) > start {
                return false;
            }
            if let Some((begin, finish)) = self.early_copy_us.as_ref().and_then(|rows| rows[i])
                && (begin < stage
                    || begin >= PERIOD
                    || finish < begin
                    || finish.saturating_sub(PERIOD) > start)
            {
                return false;
            }
            previous = match (published, checked) {
                (Some(end), Some(check)) if start < PERIOD && start <= end && end <= check => check,
                (None, None) if start >= PERIOD => start,
                _ => return false,
            };
        }
        true
    }

    pub(super) fn turn_detail(&self, source: usize) -> Option<String> {
        let &Turn(stage, start, checked) = self.turn_us.as_ref()?.get(source)?;
        let label = if self.slot_busy.as_ref()?.binary_search(&source).is_ok() {
            "Slot busy → black"
        } else if self.black_staged.binary_search(&source).is_ok() {
            "Black staged"
        } else {
            "Staged"
        };
        let ms = |t: u64| t as f64 / 1000.;
        let mut line = format!("{label} {:+.3} ms", ms(stage) - ms(PERIOD));
        let write = if let Some((begin, finish)) =
            self.early_copy_us.as_ref().and_then(|rows| rows[source])
        {
            line.push_str(&format!(" · Copy {:.3}", ms(finish - begin)));
            "Commit"
        } else {
            "Write"
        };
        if let (Some(end), Some(check)) = (self.offset_us[source], checked) {
            line.push_str(&format!(
                " · Start +{:.3} · {write} {:.3} · Verify {:.3} ms",
                ms(start),
                ms(end - start),
                ms(check - end)
            ));
        } else {
            line.push_str(&format!(" · Skipped at +{:.3} ms", ms(start)));
        }
        Some(line)
    }
}

#[test]
fn an_output_slip_can_skip_a_cut_and_its_successor_without_staging_black() {
    let mut p = Programme {
        early_copy_us: None,
        monitor: None,
        proof: None,
        flow: None,
        first: 1000,
        phase_us: 0,
        cut_slip_us: 40_000,
        turn_us: Some(
            (0..16)
                .map(|i| match i {
                    13 => Turn(3000, 40_000, None),
                    14 => Turn(40_010, 20_020, None),
                    15 => Turn(20_030, 40, Some(3000)),
                    _ => Turn(3000, 100, Some(3000)),
                })
                .collect(),
        ),
        slot_busy: Some(vec![]),
        offset_us: (0..16)
            .map(|i| (!(13..=14).contains(&i)).then_some(2000))
            .collect(),
        black_staged: vec![],
        read_back: 14,
        skipped: 2,
        late: 0,
        clean: false,
    };
    assert!(p.valid_turns());
    let c = p.continuity(is_cut);
    assert_eq!((c.start, c.longest, c.timely), (13, 2, 14));
    assert_eq!(c.missed_cuts, [13]);
    assert!(p.turn_detail(15).unwrap().contains("Staged +0.030 ms"));
    // Still a skip, but not consistent with the declared injection.
    p.turn_us.as_mut().unwrap()[13].1 = 39_999;
    assert!(!p.valid_turns());
}

#[test]
fn readback_can_run_into_the_next_tick_but_not_past_the_next_stage() {
    let mut p = Programme {
        early_copy_us: None,
        monitor: None,
        proof: None,
        flow: None,
        first: 1000,
        phase_us: 500,
        cut_slip_us: 0,
        turn_us: Some(vec![
            Turn(10, 500, Some(41_000)),
            Turn(41_100, 21_200, None),
        ]),
        slot_busy: Some(vec![1]),
        offset_us: vec![Some(1500), None],
        black_staged: vec![1],
        read_back: 1,
        skipped: 1,
        late: 0,
        clean: false,
    };
    assert!(p.valid_turns());
    p.early_copy_us = Some(vec![Some((12, 1012)), None]);
    assert!(p.valid_turns());
    assert!(
        p.turn_detail(0)
            .unwrap()
            .contains("Copy 1.000 · Start +0.500 · Commit 1.000")
    );
    for bad in [(9, 11), (13, 12), (20_000, 20_100), (15, 20_501)] {
        p.early_copy_us = Some(vec![Some(bad), None]);
        assert!(!p.valid_turns());
    }
    p.early_copy_us = Some(vec![None]);
    assert!(!p.valid_turns());
    p.early_copy_us = None;
    p.phase_us = 501;
    assert!(!p.valid_turns());
    p.phase_us = 500;
    assert!(p.turn_detail(0).unwrap().contains("Verify 39.500"));
    assert!(
        p.turn_detail(1)
            .unwrap()
            .contains("Slot busy → black +21.100 ms · Skipped")
    );
    p.turn_us.as_mut().unwrap()[0].2 = Some(41_101);
    assert!(!p.valid_turns());
    p.turn_us.as_mut().unwrap()[0].2 = Some(41_000);
    p.turn_us.as_mut().unwrap()[1].1 = 21_099;
    assert!(!p.valid_turns());
    p.turn_us.as_mut().unwrap()[1].1 = 21_200;
    p.slot_busy = Some(vec![0]);
    assert!(!p.valid_turns());
}
