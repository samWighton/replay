//! The programme publisher may succeed even when an independent monitor
//! samples too early or finishes its JPEG too late.
use super::*;

#[derive(Deserialize)]
pub(super) struct Monitor {
    pub phase_us: u64,
    pub turn_us: Vec<(u64, u64, Option<u64>, usize)>,
    received: usize,
    late: usize,
    black: Vec<usize>,
    pub clean: bool,
}

impl Programme {
    pub(super) fn valid_monitor(&self) -> bool {
        let Some(m) = &self.monitor else { return true };
        let n = self.offset_us.len();
        if m.phase_us >= PERIOD || m.turn_us.len() != n || !ordered(&m.black, n) {
            return false;
        }
        let mut received = 0;
        let mut late = 0;
        for (i, &(start, read, end, bytes)) in m.turn_us.iter().enumerate() {
            if start < m.phase_us || read < start {
                return false;
            }
            let black = m.black.binary_search(&i).is_ok();
            if let Some(end) = end {
                if self.offset_us[i].is_none()
                    || start >= PERIOD
                    || end < read
                    || !(1..=replay_processing::proxy::MAX_JPEG).contains(&bytes)
                    || black != self.black_staged.binary_search(&i).is_ok()
                {
                    return false;
                }
                received += 1;
                late += usize::from(end >= PERIOD);
            } else if bytes != 0 || black {
                return false;
            }
        }
        received == m.received && late == m.late && m.clean == (late == 0 && received == n)
    }

    pub(super) fn monitor_detail(&self, i: usize) -> gpui::Div {
        let monitor = self.monitor.as_ref().unwrap();
        let (start, read, end, bytes) = monitor.turn_us[i];
        let ms = |us: u64| us as f64 / 1000.;
        let prefix = format!("Return · Check +{:.3} ms", ms(start));
        let Some(end) = end else {
            let why = match self.offset_us[i] {
                None => "Output skipped",
                Some(_) if start >= PERIOD => "Check missed its tick",
                Some(t) if read < t => "Check ended before publisher returned",
                Some(_) => "Grain unavailable at check",
            };
            return text(format!("{prefix} · No JPEG · {why}"), AMBER);
        };
        let black = monitor.black.binary_search(&i).is_ok();
        let label = if black { "Black JPEG" } else { "JPEG" };
        text(
            format!(
                "{prefix} · Read {:.3} ms · {label} {:.3} ms · {bytes} B",
                ms(read - start),
                ms(end - read)
            ),
            if black || end >= PERIOD { AMBER } else { BLUE },
        )
    }
}

#[test]
fn monitor_misses_follow_output_on_both_clocks_without_changing_cut_continuity() {
    let mut r = super::tests::fixture();
    let p = &mut r.grade.programme;
    let n = p.offset_us.len();
    let mut rows = vec![(4000, 5000, Some(8000), 20000); n];
    rows[13] = (4000, 4100, None, 0);
    rows[14].2 = Some(PERIOD);
    p.monitor = Some(Monitor {
        phase_us: 4000,
        turn_us: rows,
        received: n - 1,
        late: 1,
        black: vec![],
        clean: false,
    });
    assert_eq!(p.continuity().timely, n);
    r.clean = false;
    r.validate().unwrap();
    assert_eq!(r.anchor(13), 6);
    assert_eq!(
        Axis::new(&r).incidents[6].runs.as_slice(),
        std::slice::from_ref(&(13..15))
    );
    let (turn, lane) = r.change_axis(13, 6);
    assert_eq!((turn, lane), (13 + r.delay(5), 6));
    assert_eq!(r.counterpart(turn, 6), Some((turn, 5)));
    assert_eq!(r.change_axis(turn, lane), (13, 6));
    assert_eq!(r.link_target(12), (12, 1));
    assert_eq!(r.link_target(r.programme_delay() + 12), (12, 6));
    assert_eq!(r.link_target(r.programme_delay() + n - 1), (n - 1, 6));
    r.release = true;
    assert_eq!(
        r.link_target(r.programme_delay() + 12),
        (r.programme_delay() + 12, 6)
    );
    r.release = false;
    r.grade.programme.monitor.as_mut().unwrap().turn_us[13].3 = 1;
    assert!(r.validate().is_err());
}
