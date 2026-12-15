use crate::cache::{Cache, Picture, Reader};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const HALF: i64 = 4;
const UNIT: i64 = 8;

#[derive(Clone, Copy)]
struct Path {
    origin: u32,
    tick: i64,
    eighths: i32,
    last: u32,
}

impl Path {
    fn frame(self, delta: i64) -> u32 {
        let offset = (self.tick + delta) * i64::from(self.eighths) / UNIT;
        (i64::from(self.origin) + offset).clamp(0, self.last.into()) as u32
    }

    fn priorities(self) -> impl Iterator<Item = u32> {
        // Prime the output window first. Expand on both sides on the NEW
        // trajectory; at rest, cache adjacent frames for jogs in either direction.
        let prefetch = if self.eighths == 0 {
            Self { eighths: 8, ..self }
        } else {
            self
        };
        // Bound the search even for clips shorter than the cache or sparse strides
        // that can never yield a full cache. Both ends are included on overshoot.
        let past_distance = if prefetch.eighths > 0 {
            self.frame(0)
        } else {
            self.last - self.frame(0)
        };
        let farthest = past_distance.max(self.last - past_distance);
        let horizon = i64::from(farthest) * UNIT / i64::from(prefetch.eighths.abs()) + 2;
        (0..=HALF)
            .map(move |n| self.frame(n))
            .chain((1..=horizon).flat_map(move |d| [prefetch.frame(d), prefetch.frame(-d)]))
    }
}

pub struct Transport {
    path: Path,
    // Source-index references into the large cache, in output-tick order.
    // While rolling, the displayed tick is always at index HALF.
    ticks: VecDeque<u32>,
    reader: Reader,
    pub shown: Option<(u32, Picture)>,
    pub preparing: bool,
    pub ready: usize,
    pub cached: usize,
    pub capacity: usize,
    pub error: Option<String>,
    deadline: Instant,
    interval: Duration,
}

impl Transport {
    pub fn new(reader: Reader, last: u32, fps: u32) -> Self {
        let capacity = reader.shared.0.lock().unwrap().capacity();
        let mut t = Self {
            path: Path {
                origin: 0,
                tick: 0,
                eighths: 0,
                last,
            },
            ticks: VecDeque::new(),
            reader,
            shown: None,
            preparing: true,
            deadline: Instant::now(),
            interval: Duration::from_secs_f64(1. / f64::from(fps)),
            ready: 0,
            cached: 0,
            capacity,
            error: None,
        };
        t.request(0, 0);
        t
    }

    pub fn desired(&self) -> u32 {
        self.path.frame(0)
    }
    pub fn last(&self) -> u32 {
        self.path.last
    }
    pub fn extend(&mut self, last: u32) {
        if last > self.path.last {
            self.path.last = last;
            self.ticks = (-HALF..=HALF).map(|d| self.path.frame(d)).collect();
            self.reader
                .shared
                .0
                .lock()
                .unwrap()
                .plan(self.path.priorities());
            self.reader.shared.1.notify_one();
        }
    }
    pub fn speed(&self) -> i32 {
        self.path.eighths
    }

    pub fn request(&mut self, frame: u32, eighths: i32) {
        self.path = Path {
            origin: frame.min(self.path.last),
            tick: 0,
            eighths,
            ..self.path
        };
        self.preparing = true;
        self.ticks = (-HALF..=HALF).map(|d| self.path.frame(d)).collect();
        self.reader
            .shared
            .0
            .lock()
            .unwrap()
            .plan(self.path.priorities());
        self.reader.shared.1.notify_one();
    }

    fn count_ready(&self, cache: &Cache) -> usize {
        self.ticks
            .iter()
            .skip(HALF as usize)
            .take_while(|&&f| cache.get(f).is_some())
            .count()
    }

    pub fn update(&mut self, now: Instant) {
        let shared = self.reader.shared.clone();
        let mut cache = shared.0.lock().unwrap();
        self.cached = cache.len();
        self.error.clone_from(&cache.error);
        if self.error.is_some() {
            return;
        }
        if self.preparing {
            self.ready = self.count_ready(&cache);
            if self.ready <= HALF as usize {
                return;
            }
            self.deadline = now + self.interval;
            self.preparing = false;
        } else if self.speed() != 0 && now >= self.deadline {
            // Refresh and source clocks may differ. Consume elapsed output ticks,
            // but never jump across a cold stretch after a stall.
            let mut advanced = 0;
            while now >= self.deadline && advanced < HALF {
                if cache.get(self.ticks[HALF as usize + 1]).is_none() {
                    self.preparing = true;
                    break;
                }
                self.path.tick += 1;
                self.ticks.pop_front();
                self.ticks.push_back(self.path.frame(HALF));
                self.deadline += self.interval;
                advanced += 1;
                if self.at_end() {
                    break;
                }
            }
            if now >= self.deadline {
                self.deadline = now + self.interval;
            }
            cache.plan(self.path.priorities());
            shared.1.notify_one();
        }
        let frame = self.desired();
        if let Some(pic) = cache.get(frame) {
            self.shown = Some((frame, pic.clone()));
        }
        self.ready = self.count_ready(&cache);
        if self.at_end() {
            drop(cache);
            self.request(frame, 0);
        }
    }

    fn at_end(&self) -> bool {
        (self.speed() < 0 && self.desired() == 0)
            || (self.speed() > 0 && self.desired() == self.path.last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_motion_repeats_symmetrically() {
        let p = Path {
            origin: 12,
            tick: 0,
            eighths: 4,
            last: 20,
        };
        assert_eq!([0, 1, 2, 3].map(|t| p.frame(t)), [12, 12, 13, 13]);
        let p = Path { eighths: -4, ..p };
        assert_eq!([0, 1, 2, 3].map(|t| p.frame(t)), [12, 12, 11, 11]);
    }

    #[test]
    fn sparse_plan_includes_both_endpoints() {
        let p = Path {
            origin: 12,
            tick: 0,
            eighths: 32,
            last: 19,
        };
        let frames: std::collections::HashSet<_> = p.priorities().collect();
        assert_eq!(frames, [0, 4, 8, 12, 16, 19].into());
    }
}
