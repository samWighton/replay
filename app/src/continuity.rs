//! Bounded interruption evidence for capture, playout and processing.
use serde::Serialize;

/// Half-open intervals on one clock. Changes of cause do not break
/// adjacency; absent evidence does. Submit observations in clock order.
#[derive(Default, Debug, Clone, Copy, Serialize)]
pub struct Runs {
    #[serde(rename = "consecutive_misses")]
    pub current: u64,
    #[serde(rename = "longest_miss")]
    pub longest: u64,
    #[serde(rename = "miss_runs")]
    pub count: u64,
    #[serde(rename = "last_miss_range")]
    pub last_range: Option<[u64; 2]>,
    #[serde(rename = "longest_miss_range")]
    pub longest_range: Option<[u64; 2]>,
}

#[derive(Serialize)]
#[serde(remote = "Runs")]
pub struct GapRuns {
    #[serde(rename = "consecutive_gaps")]
    current: u64,
    #[serde(rename = "longest_gap")]
    longest: u64,
    #[serde(rename = "gap_runs")]
    count: u64,
    #[serde(rename = "last_gap_range")]
    last_range: Option<[u64; 2]>,
    #[serde(rename = "longest_gap_range")]
    longest_range: Option<[u64; 2]>,
}

impl Runs {
    pub fn observe(&mut self, tick: u64, failed: bool) {
        if failed {
            self.gap(tick..tick + 1);
        } else {
            self.current = 0;
        }
    }

    /// Record a known outage in one operation, even across a clock jump.
    pub fn gap(&mut self, range: std::ops::Range<u64>) {
        if range.is_empty() {
            return;
        }
        let start = match self.last_range {
            Some([start, end]) if self.current > 0 && end == range.start => start,
            _ => {
                self.count += 1;
                range.start
            }
        };
        self.last_range = Some([start, range.end]);
        self.current = range.end - start;
        if self.current > self.longest {
            self.longest = self.current;
            self.longest_range = self.last_range;
        }
    }
}
