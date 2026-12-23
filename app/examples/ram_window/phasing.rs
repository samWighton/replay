//! Shift matched publisher/receiver shards without shifting a Grain,
//! read target, private render deadline or presentation timestamp.
use super::{CAMERAS, Phase, Transfer};
use anyhow::{Result, ensure};

impl Phase<'_> {
    pub(crate) fn validate(self, workers: usize) -> Result<()> {
        ensure!(
            !self.capture_first || workers == 4,
            "--capture-first needs four two-camera shards"
        );
        ensure!(
            self.spread == 0 || workers > 1,
            "HQ spread needs at least two shards"
        );
        ensure!(
            self.publish.max(self.capture).saturating_add(self.spread) <= 10_000,
            "expected HQ phases including spread of 0–10000 us"
        );
        Ok(())
    }

    pub(super) fn for_shard(mut self, first: usize, width: usize) -> Self {
        if width != CAMERAS {
            let shift = self.spread * first as u64 / (CAMERAS - width) as u64;
            self.publish += shift;
            self.capture += shift;
        }
        self
    }
}

// Summarise after join, before the slowest-shard reduction discards
// faster shards. One slow wake should not inflate measured copy time.
#[derive(serde::Serialize)]
pub(super) struct Distribution {
    first_camera: usize,
    publish: Stats,
    capture: Stats,
}

#[derive(serde::Serialize)]
struct Stats {
    start_us: [u64; 3],
    elapsed_us: [u64; 3],
    finish_us: [u64; 3],
    late: usize,
}

fn quantiles(rows: &[Transfer], value: impl Fn(&Transfer) -> u64) -> [u64; 3] {
    let mut times: Vec<_> = rows.iter().map(value).collect();
    times.sort_unstable();
    [50, 95, 100].map(|p| times[(p * times.len()).div_ceil(100) - 1])
}

fn stats(rows: &[Transfer]) -> Stats {
    Stats {
        start_us: quantiles(rows, |r| r.start),
        elapsed_us: quantiles(rows, |r| r.finish() - r.start),
        finish_us: quantiles(rows, Transfer::finish),
        late: rows.iter().filter(|r| r.finish() >= 20_000).count(),
    }
}

impl Distribution {
    pub(super) fn new(published: &[Transfer], captured: &[Transfer]) -> Self {
        Self {
            first_camera: published[0].first,
            publish: stats(published),
            capture: stats(captured),
        }
    }
}

#[test]
fn matched_phases_cover_both_endpoints_and_preserve_relative_sampling() {
    let p = Phase {
        publish: 4000,
        capture: 3500,
        spread: 2000,
        ..Default::default()
    };
    assert!(p.validate(1).is_err());
    assert!(
        Phase {
            spread: u64::MAX,
            ..p
        }
        .validate(4)
        .is_err()
    );
    assert!(Phase { spread: 6001, ..p }.validate(4).is_err());
    for width in [4, 2, 1] {
        p.validate(CAMERAS / width).unwrap();
        let q: Vec<_> = (0..CAMERAS)
            .step_by(width)
            .map(|i| p.for_shard(i, width))
            .collect();
        assert_eq!(q[0].publish, 4000);
        assert_eq!(q.last().unwrap().publish, 6000);
        assert!(q.windows(2).all(|s| s[0].publish < s[1].publish));
        assert!(q.iter().all(|s| s.capture + 500 == s.publish));
    }
    assert_eq!(p.for_shard(2, 2).publish, 4666);
}

#[test]
fn elapsed_percentiles_are_paired_before_sorting() {
    let rows = [(4000, 10000), (9500, 11000), (18000, 20500)].map(|(start, end)| {
        let mut t = Transfer {
            start,
            ..Default::default()
        };
        t.through[0] = end;
        t
    });
    let summary = stats(&rows);
    assert_eq!(summary.elapsed_us, [2500, 6000, 6000]);
    assert_eq!(summary.finish_us, [11000, 20500, 20500]);
    assert_eq!(summary.late, 1);
}
