//! The programme publisher may succeed even when an independent monitor
//! samples too early or finishes its JPEG too late.
use super::*;
type Replay = (u64, Vec<(u64, usize, usize)>);

#[derive(Deserialize)]
pub(super) struct Monitor {
    pub images: Option<returns::Images>,
    replay: Option<Replay>,
    slowest: Option<Vec<Cost>>,
    wait_until_us: Option<u64>,
    slice_rechecks: Option<Vec<usize>>,
    miss_checks: Option<Vec<(usize, Option<ProxyStatus>)>>,
    miss_costs: Option<Vec<ReadCost>>,
    pub phase_us: u64,
    #[serde(deserialize_with = "packed::series")]
    pub turn_us: Vec<(u64, u64, Option<u64>, usize)>,
    received: usize,
    late: usize,
    black: Vec<usize>,
    pub clean: bool,
}

#[derive(Deserialize)]
struct ReadCost {
    source: usize,
    read_wait_us: Option<u32>,
    read_cpu_us: Option<u64>,
    read_faults: Option<[u32; 2]>,
}

impl ReadCost {
    fn valid(&self, wall: u64) -> bool {
        self.read_cpu_us
            .unwrap_or_default()
            .saturating_add(u64::from(self.read_wait_us.unwrap_or_default()))
            <= clock_allowance(wall)
    }
    fn detail(&self, encode_faults: Option<[u32; 2]>) -> Option<String> {
        let cpu = self.read_cpu_us?;
        let mut label = format!("MXL read CPU {:.3} ms", cpu as f64 / 1000.);
        if let Some(wait) = self.read_wait_us {
            label.push_str(&format!(" · Queued {:.3} ms", f64::from(wait) / 1000.));
        }
        for (stage, faults) in [("Read", self.read_faults), ("JPEG", encode_faults)] {
            if let Some([minor, major]) = faults
                && (minor != 0 || major != 0)
            {
                label.push_str(&format!(" · {stage} faults {minor} minor / {major} major"));
            }
        }
        Some(label)
    }
}

#[derive(Deserialize)]
struct Cost {
    #[serde(flatten)]
    read: ReadCost,
    encode_faults: Option<[u32; 2]>,
    encode_cpu_us: u64,
    encode_wait_us: Option<u32>,
}

impl Cost {
    fn label(&self) -> String {
        let mut line = format!("JPEG CPU {:.3}", self.encode_cpu_us as f64 / 1000.);
        let ms = |v: Option<u32>| {
            v.map_or_else(
                || "—".to_owned(),
                |n| format!("{:.3}", f64::from(n) / 1000.),
            )
        };
        if self.read.read_cpu_us.is_some() {
            if self.encode_wait_us.is_some() {
                line.push_str(&format!(" · Queued {}", ms(self.encode_wait_us)));
            }
        } else if self.read.read_wait_us.is_some() || self.encode_wait_us.is_some() {
            line.push_str(&format!(
                " · Queued read/encode {}/{}",
                ms(self.read.read_wait_us),
                ms(self.encode_wait_us)
            ));
        }
        line.push_str(" ms");
        line
    }
}

impl Report {
    pub(super) fn valid_replay_returns(&self) -> bool {
        let p = &self.grade.programme;
        let Some(m) = &p.monitor else {
            return self.replay_start.is_none();
        };
        let Some(start) = self.replay_start else {
            return m.replay.is_none() && m.images.is_none();
        };
        let Some((first, rows)) = &m.replay else {
            return false;
        };
        *first == p.first + start as u64
            && m.images.as_ref().is_none_or(|images| {
                p.proof.is_some() && images.matches(m, start, self.grade.replay_ticks())
            })
            && rows
                .iter()
                .copied()
                .eq((start..start + self.grade.replay_ticks())
                    .filter(|&i| {
                        m.turn_us[i].2.is_some() && p.black_staged.binary_search(&i).is_err()
                    })
                    .map(|i| {
                        (
                            p.first + i as u64,
                            self.grade.camera(i),
                            self.replayed(i).unwrap(),
                        )
                    }))
    }
}

impl Monitor {
    fn valid_costs(&self) -> bool {
        if let Some(rows) = &self.miss_costs {
            let Some(checks) = &self.miss_checks else {
                return false;
            };
            if rows.len() != checks.len()
                || !rows.iter().zip(checks).all(|(cost, &(i, _))| {
                    cost.source == i
                        && cost.read_cpu_us.is_some()
                        && self.turn_us.get(i).is_some_and(|&(start, read, ..)| {
                            cost.valid(read.saturating_sub(start))
                        })
                })
            {
                return false;
            }
        }
        let Some(costs) = &self.slowest else {
            return true;
        };
        let mut ranked = self
            .turn_us
            .iter()
            .enumerate()
            .filter_map(|(i, turn)| Some((std::cmp::Reverse(turn.2?), i)))
            .collect::<Vec<_>>();
        ranked.sort_unstable();
        costs.len() == ranked.len().min(32)
            && costs
                .iter()
                .zip(ranked)
                .all(|(c, (std::cmp::Reverse(end), i))| {
                    let (start, read, ..) = self.turn_us[i];
                    c.read.source == i
                        && c.read.valid(read - start)
                        && c.encode_cpu_us
                            .saturating_add(u64::from(c.encode_wait_us.unwrap_or_default()))
                            <= clock_allowance(end - read)
                })
    }
    pub(super) fn label(&self) -> String {
        let ms = |us: u64| us as f64 / 1000.;
        match self.wait_until_us {
            Some(end) if end > self.phase_us => {
                format!("Return JPEG {}–{} ms", ms(self.phase_us), ms(end))
            }
            _ => format!("Return JPEG +{} ms", ms(self.phase_us)),
        }
    }

    fn valid_checks(&self) -> bool {
        match (&self.miss_checks, &self.slice_rechecks, self.wait_until_us) {
            (None, None, None) => true,
            (Some(misses), Some(checks), Some(end)) => {
                (self.phase_us..PERIOD).contains(&end)
                    && ordered(checks, self.turn_us.len())
                    && checks.iter().all(|&i| self.turn_us[i].0 < end)
                    && misses.iter().map(|r| r.0).eq(self
                        .turn_us
                        .iter()
                        .enumerate()
                        .filter(|(_, r)| r.2.is_none())
                        .map(|(i, _)| i)
                        .take(32))
                    && misses
                        .iter()
                        .all(|&(i, status)| status.is_none() == (self.turn_us[i].0 >= PERIOD))
            }
            _ => false,
        }
    }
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
        received == m.received
            && late == m.late
            && m.clean == (late == 0 && received == n)
            && m.valid_checks()
            && m.valid_costs()
    }

    pub(super) fn monitor_detail(&self, i: usize) -> gpui::Div {
        let monitor = self.monitor.as_ref().unwrap();
        let (start, read, end, bytes) = monitor.turn_us[i];
        let ms = |us: u64| us as f64 / 1000.;
        let mut prefix = format!("Return · Check +{:.3} ms", ms(start));
        if monitor
            .slice_rechecks
            .as_ref()
            .is_some_and(|v| v.binary_search(&i).is_ok())
        {
            prefix.push_str(" · Rechecked slices");
        }
        let Some(end) = end else {
            if let Some((_, Some(status))) = monitor
                .miss_checks
                .iter()
                .flatten()
                .find(|(at, _)| *at == i)
            {
                prefix.push_str(&format!("–{:.3} ms · {}", ms(read), status.label()));
            }
            let why = match self.offset_us[i] {
                None => "Output skipped",
                Some(_) if start >= PERIOD => "Check missed its tick",
                Some(t) if read < t => "Check ended before publisher returned",
                Some(_) => "Grain unavailable at check",
            };
            let line = text(format!("{prefix} · No JPEG · {why}"), AMBER);
            let cost = monitor.miss_costs.iter().flatten().find(|c| c.source == i);
            if start < PERIOD
                && let Some(detail) = cost.and_then(|c| c.detail(None))
            {
                return div().child(line).child(text(detail, MUTED));
            }
            return line;
        };
        let black = monitor.black.binary_search(&i).is_ok();
        let label = if black { "Black JPEG" } else { "JPEG" };
        let cost = monitor
            .slowest
            .iter()
            .flatten()
            .find(|c| c.read.source == i);
        let tail = cost.map_or_else(|| format!("{bytes} B"), Cost::label);
        let line = text(
            format!(
                "{prefix} · Read {:.3} ms · {label} {:.3} ms · {tail}",
                ms(read - start),
                ms(end - read)
            ),
            if black || end >= PERIOD { AMBER } else { BLUE },
        );
        if let Some(detail) = cost.and_then(|c| c.read.detail(c.encode_faults)) {
            return div().child(line).child(text(detail, MUTED));
        }
        line
    }
}

#[test]
fn returned_images_require_the_right_position_length_and_presence() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
    let mut bytes = Vec::new();
    JpegEncoder::new(&mut bytes)
        .encode(&vec![0; 320 * 180 * 3], 320, 180, ExtendedColorType::Rgb8)
        .unwrap();
    let images: returns::Images = serde_json::from_value(serde_json::json!({
        "jpeg_base64":[null,STANDARD.encode(&bytes)]
    }))
    .unwrap();
    let mut monitor = Monitor {
        images: None,
        replay: None,
        slowest: None,
        wait_until_us: None,
        slice_rechecks: None,
        miss_checks: None,
        miss_costs: None,
        phase_us: 2000,
        received: 1,
        late: 0,
        black: vec![2],
        clean: false,
        turn_us: vec![
            (2000, 3000, None, 0),
            (2000, 3000, None, 0),
            (2000, 3000, Some(4100), bytes.len()),
        ],
    };
    assert!(images.matches(&monitor, 1, 2));
    assert!(!images.matches(&monitor, 0, 2));
    assert!(!images.matches(&monitor, 1, 1));
    monitor.turn_us[2].3 += 1;
    assert!(!images.matches(&monitor, 1, 2));
    monitor.turn_us[2].3 -= 1;
    monitor.turn_us[2].2 = None;
    assert!(!images.matches(&monitor, 1, 2));
}

#[test]
fn replay_verification_binds_original_picture_to_actual_output_grain() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    let first = r.grade.programme.first + 50;
    let mut rows = vec![(2000, 3000, Some(4000), 1000); 188];
    rows[51] = (2000, 12000, None, 0);
    r.grade.programme.black_staged = vec![52];
    let verified = (50..75)
        .filter(|&i| i != 51 && i != 52)
        .map(|i| (first + (i - 50) as u64, r.grade.camera(i), i - 50))
        .collect();
    r.grade.programme.monitor = Some(Monitor {
        images: None,
        replay: Some((first, verified)),
        slowest: None,
        wait_until_us: None,
        slice_rechecks: None,
        miss_checks: None,
        miss_costs: None,
        phase_us: 2000,
        turn_us: rows,
        received: 187,
        late: 0,
        black: vec![52],
        clean: false,
    });
    assert!(r.valid_replay_returns());
    r.replay_source = Some(8);
    assert!(!r.valid_replay_returns());
    r.replay_source = None;
    r.replay_start = Some(51);
    assert!(!r.valid_replay_returns());
    r.replay_start = Some(50);
    let row = &mut r
        .grade
        .programme
        .monitor
        .as_mut()
        .unwrap()
        .replay
        .as_mut()
        .unwrap()
        .1[1];
    assert_eq!(row.2, 3);
    row.2 = 53;
    assert!(!r.valid_replay_returns());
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
        images: None,
        replay: None,
        slowest: None,
        wait_until_us: Some(6000),
        slice_rechecks: Some(vec![12]),
        miss_checks: Some(vec![(13, Some(ProxyStatus::Pending))]),
        miss_costs: None,
        phase_us: 4000,
        turn_us: rows,
        received: n - 1,
        late: 1,
        black: vec![],
        clean: false,
    });
    assert_eq!(p.continuity(is_cut).timely, n);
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
    let overlap = r.programme_delay() + 12;
    assert_eq!(r.link_peer(0, 1), None);
    assert_eq!(r.link_peer(n - 1, 6), None);
    let cameras = r.desk.finish_us.samples[overlap];
    assert_eq!(r.link_peer(12, 6), Some((overlap, 1, cameras)));
    assert_eq!(r.link_peer(overlap, 1), Some((12, 6, 8000)));
    assert_eq!(r.link_peer(overlap + 1, 1), None);
    r.release = true;
    assert_eq!(r.link_peer(overlap, 1), Some((overlap, 6, 8000)));
    assert_eq!(r.link_peer(overlap, 6), Some((overlap, 1, cameras)));
    assert_eq!(
        r.link_target(r.programme_delay() + 12),
        (r.programme_delay() + 12, 6)
    );
    r.release = false;
    let m = r.grade.programme.monitor.as_mut().unwrap();
    let miss = |source, read_wait_us| ReadCost {
        source,
        read_cpu_us: Some(51),
        read_wait_us: Some(read_wait_us),
        read_faults: Some([0, 3]),
    };
    m.miss_costs = Some(vec![miss(13, 20)]);
    assert!(m.valid_costs());
    assert!(miss(13, 20).detail(None).unwrap().contains("3 major"));
    for bad in [vec![], vec![miss(14, 20)], vec![miss(13, 1000)]] {
        m.miss_costs = Some(bad);
        assert!(!m.valid_costs());
    }
    m.miss_costs = None;
    let costs = m.slowest.insert(
        std::iter::once(14)
            .chain((0..).filter(|&i| i != 13 && i != 14))
            .take(32)
            .map(|source| Cost {
                read: ReadCost {
                    source,
                    read_wait_us: None,
                    read_cpu_us: None,
                    read_faults: None,
                },
                encode_faults: None,
                encode_cpu_us: 2000,
                encode_wait_us: Some(500),
            })
            .collect(),
    );
    costs[0].encode_wait_us = Some(12_000);
    assert!(m.valid_costs());
    m.slowest.as_mut().unwrap()[0].encode_wait_us = Some(14_000);
    assert!(!m.valid_costs());
    m.slowest = None;
    r.grade.programme.monitor.as_mut().unwrap().turn_us[13].3 = 1;
    assert!(r.validate().is_err());
}
