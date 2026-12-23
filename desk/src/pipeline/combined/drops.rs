//! Missing proxy production is distinct from a receiver sampling too early.
use super::*;

#[derive(Deserialize, Default, Clone, Copy)]
pub(super) struct DropMasks {
    #[serde(default)]
    superseded: u8,
    #[serde(default)]
    busy: u8,
    full: u8,
    borrowed: u8,
    expired: u8,
}

#[derive(Deserialize)]
pub(super) struct Slip {
    camera: usize,
    source: usize,
    ticks: u64,
    start_us: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct Delayed {
    camera: usize,
    source: usize,
    check_us: u64,
    finish_us: u64,
    production: Option<Production>,
}

#[derive(Deserialize)]
struct Production {
    render_start_us: u64,
    render_cpu_us: u64,
    render_wait_us: Option<u32>,
    publish_start_us: u64,
    published_us: u64,
}

impl Delayed {
    pub(super) fn matches(&self, m: &ProxyMiss) -> bool {
        (self.source, self.camera) == (m.source, m.camera)
    }
    fn valid(&self, r: &Report, start: u64, dropped: bool) -> bool {
        let i = self.source;
        let miss = r
            .desk
            .miss_checks
            .iter()
            .flatten()
            .find(|m| self.matches(m));
        // With eight workers, this batch describes exactly this camera.
        // Its JPEG cannot start before the writer begins publication.
        let batch = r
            .desk
            .slowest_batches
            .iter()
            .flatten()
            .find(|(source, b)| *source == i && b.first == self.camera)
            .map(|(_, b)| b);
        if self.check_us < r.desk.phase_us
            || self.check_us > self.finish_us
            || self.finish_us > r.desk.finish_us.samples[i]
            || batch.is_some_and(|b| {
                b.check_us != self.check_us || self.finish_us != r.desk.finish_us.samples[i]
            })
            || miss.is_some_and(|m| m.check_us != self.check_us || m.miss_us > self.finish_us)
        {
            return false;
        }
        let Some(p) = &self.production else {
            return dropped;
        };
        !dropped
            && p.render_start_us >= start
            && p.render_start_us <= p.publish_start_us
            && p.render_cpu_us
                .saturating_add(u64::from(p.render_wait_us.unwrap_or_default()))
                <= clock_allowance(p.publish_start_us - p.render_start_us)
            && p.publish_start_us <= p.published_us
            && p.published_us <= r.proxy_finish_us.samples[i]
            && (mask(&r.desk.missing_masks, i) & (1 << self.camera) != 0
                || p.publish_start_us <= batch.map_or(self.finish_us, |b| b.encode_us))
            && miss.is_none_or(|m| {
                m.render_start_us == Some(p.render_start_us)
                    && m.render_cpu_us == Some(p.render_cpu_us)
                    && m.render_wait_us == p.render_wait_us
                    && m.publish_start_us == Some(p.publish_start_us)
                    && m.published_us == Some(p.published_us)
            })
    }
}

impl DropMasks {
    pub(super) fn all(self) -> u8 {
        self.full | self.borrowed | self.expired | self.superseded | self.busy
    }
    pub(super) fn cause(self, camera: usize) -> Option<&'static str> {
        let bit = 1 << camera;
        if self.full & bit != 0 {
            Some("worker queue full")
        } else if self.borrowed & bit != 0 {
            Some("input still borrowed")
        } else if self.expired & bit != 0 {
            Some("expired before render")
        } else if self.superseded & bit != 0 {
            Some("replaced by newer input")
        } else if self.busy & bit != 0 {
            Some("handoff busy")
        } else {
            None
        }
    }
    fn valid(self, width: usize) -> bool {
        let mut seen = 0u8;
        for bits in [
            self.full,
            self.borrowed,
            self.expired,
            self.superseded,
            self.busy,
        ] {
            if bits & seen != 0 {
                return false;
            }
            seen |= bits;
            for first in (0..8).step_by(width) {
                let group = (first..first + width).fold(0u8, |m, c| m | (1 << c));
                if bits & group != 0 && bits & group != group {
                    return false;
                }
            }
        }
        seen != 0
    }
}

impl Report {
    fn valid_slip(&self, workers: usize) -> bool {
        let delayed = self.desk.delayed_proxy.as_ref();
        let Some(s) = &self.proxy_slip else {
            return delayed.is_none();
        };
        if workers != 8
            || !self.shared_source
            || !matches!(self.clip_frames, 8 | 50)
            || s.camera >= 8
            || s.source >= self.frames
        {
            return false;
        }
        let dropped = self.drops(s.source).all() & (1 << s.camera) != 0;
        match (s.start_us, delayed) {
            (None, None) => (1..=25).contains(&s.ticks) && dropped,
            (Some(start), Some(d)) => {
                s.ticks == 0
                    && (1..PERIOD).contains(&start)
                    && (s.camera, s.source) == (d.camera, d.source)
                    && d.valid(self, start, dropped)
            }
            _ => false,
        }
    }
    pub(super) fn delayed_detail(&self, i: usize) -> Option<(String, bool)> {
        let d = self.desk.delayed_proxy.as_ref().filter(|d| d.source == i)?;
        let p = d.production.as_ref()?;
        let name = char::from(b'A' + d.camera as u8);
        let ms = |us: u64| us as f64 / 1000.;
        let missing = mask(&self.desk.missing_masks, i) & (1 << d.camera) != 0;
        let status = if missing {
            "Missed JPEG".to_string()
        } else {
            format!("JPEG +{:.2} ms", ms(d.finish_us))
        };
        Some((
            format!(
                "{name} delayed · Render +{:.2} ms · Published by +{:.2} ms · Wait limit +{:.2} ms · {status}",
                ms(p.render_start_us),
                ms(p.published_us),
                ms(self.desk.wait_until_us)
            ),
            missing || d.finish_us >= PERIOD || p.published_us >= PERIOD,
        ))
    }
    pub(super) fn drops(&self, i: usize) -> DropMasks {
        self.proxy_drops
            .binary_search_by_key(&i, |v| v.0)
            .map(|j| self.proxy_drops[j].1)
            .unwrap_or_default()
    }
    pub(super) fn valid_drops(&self) -> bool {
        let workers = self.proxy_shards.unwrap_or(self.shards);
        if self.latest_proxy && (!self.shared_source || !matches!(self.clip_frames, 8 | 50)) {
            return false;
        }
        if !self.valid_slip(workers) {
            return false;
        }
        let mut prev = None;
        self.proxy_drops.iter().all(|&(i, d)| {
            if !self.shared_source || i >= self.frames || prev.is_some_and(|v| i <= v) {
                return false;
            }
            prev = Some(i);
            d.valid(8 / workers)
                && (if self.latest_proxy {
                    d.full == 0 && (d.superseded == 0 || i + 1 < self.frames)
                } else {
                    d.busy | d.superseded == 0
                })
                && d.all() & !mask(&self.desk.missing_masks, i) == 0
                && (d.all() == 255) == (self.proxy_finish_us.samples[i] == 0)
        })
    }
    pub(super) fn dropped_detail(&self, i: usize) -> Option<String> {
        let drops = self.drops(i);
        if drops.all() == 0 {
            return None;
        }
        let camera = self
            .proxy_slip
            .as_ref()
            .filter(|s| drops.cause(s.camera).is_some())
            .map_or_else(|| drops.all().trailing_zeros() as usize, |s| s.camera);
        let angle = char::from(b'A' + camera as u8);
        let why = drops.cause(camera)?;
        let mut line = format!("{angle} proxy skipped · {why}");
        // The next publication can still miss sampling. Only claim a
        // JPEG when the camera is present in that receiver batch.
        if let Some(next) =
            (i + 1..self.frames).find(|&s| mask(&self.desk.missing_masks, s) & (1 << camera) == 0)
        {
            line.push_str(&format!(" · Next {angle} JPEG at {next}"));
        } else {
            line.push_str(&format!(" · No later {angle} JPEG"));
        }
        if let Some(s) = &self.proxy_slip
            && s.camera == camera
            && i >= s.source
            && i <= s.source + s.ticks as usize
        {
            if let Some(start) = s.start_us {
                line.push_str(&format!(" · Render held until +{start} µs"));
            } else {
                line.push_str(&format!(" · Injected {} ms at {}", s.ticks * 20, s.source));
            }
        }
        Some(line)
    }
}

#[test]
fn delayed_render_can_miss_the_desk_while_still_publishing_on_time() {
    let mut r = super::tests::fixture();
    r.proxy_shards = Some(8);
    r.proxy_finish_us.samples[13] = 15600;
    r.desk.finish_us.samples[13] = 16900;
    r.proxy_slip = Some(Slip {
        camera: 4,
        source: 13,
        ticks: 0,
        start_us: Some(12000),
    });
    assert!(!r.valid_drops());
    r.desk.delayed_proxy = Some(Delayed {
        camera: 4,
        source: 13,
        check_us: 2200,
        finish_us: 16400,
        production: Some(Production {
            render_start_us: 12080,
            render_cpu_us: 2700,
            render_wait_us: Some(50),
            publish_start_us: 14920,
            published_us: 15001,
        }),
    });
    assert!(r.valid_drops());
    assert!(r.delayed_detail(13).unwrap().0.contains("JPEG +16.40"));
    assert!(r.delayed_detail(14).is_none());
    r.desk.slowest_batches = Some(vec![(
        13,
        Batch {
            first: 4,
            check_us: 2200,
            encode_us: 15300,
            encode_cpu_us: 900,
            encode_runqueue_us: None,
            sample_runqueue_us: None,
        },
    )]);
    assert!(!r.valid_drops());
    r.desk.finish_us.samples[13] = 16400;
    assert!(r.valid_drops());
    r.desk.slowest_batches.as_mut().unwrap()[0].1.encode_us = 14800;
    assert!(!r.valid_drops());
    r.desk.slowest_batches = None;
    r.desk.delayed_proxy.as_mut().unwrap().finish_us = 14200;
    assert!(!r.valid_drops());
    r.desk.missing_masks.push((13, 16));
    assert!(r.valid_drops());
    assert!(r.delayed_detail(13).unwrap().1);
    r.proxy_slip.as_mut().unwrap().start_us = Some(13000);
    assert!(!r.valid_drops());
    r.proxy_slip.as_mut().unwrap().start_us = None;
    r.proxy_slip.as_mut().unwrap().ticks = 1;
    assert!(!r.valid_drops());
    r.desk.delayed_proxy = None;
    r.proxy_drops.push((
        13,
        DropMasks {
            expired: 16,
            ..Default::default()
        },
    ));
    assert!(r.valid_drops());
}

#[test]
fn gap_masks_preserve_worker_boundaries_and_distinguish_receiver_misses() {
    let mut r = super::tests::fixture();
    r.proxy_shards = Some(8);
    r.desk.missing_masks = vec![(13, 3)];
    r.proxy_drops = vec![(
        13,
        DropMasks {
            expired: 1,
            ..Default::default()
        },
    )];
    assert!(r.valid_drops());
    assert_eq!(r.point(0, 13).unwrap().missing, 1);
    assert_eq!(r.point(1, 13).unwrap().missing, 3);
    r.desk.missing_masks.push((14, 1));
    assert!(r.dropped_detail(13).unwrap().contains("Next A JPEG at 15"));
    r.desk.missing_masks.pop();
    r.proxy_drops[0].1.full = 1;
    assert!(!r.valid_drops());
    r.proxy_drops[0].1.full = 4;
    assert!(!r.valid_drops());
    r.proxy_drops[0].1.full = 0;
    r.proxy_drops[0].1.superseded = 2;
    assert!(!r.valid_drops());
    r.latest_proxy = true;
    assert!(r.valid_drops());
    assert_eq!(r.drops(13).cause(1), Some("replaced by newer input"));
    r.proxy_drops[0].1.busy = 2;
    assert!(!r.valid_drops());
    r.proxy_drops[0].1.superseded = 0;
    assert!(r.valid_drops());
    assert_eq!(r.drops(13).cause(1), Some("handoff busy"));
    r.proxy_drops[0].1.busy = 0;
    r.proxy_drops[0].1.full = 2;
    assert!(!r.valid_drops());
    r.proxy_drops[0].1 = DropMasks {
        expired: 1,
        ..Default::default()
    };
    r.latest_proxy = false;
    r.proxy_shards = Some(4);
    assert!(!r.valid_drops());
    r.proxy_drops[0].1.expired = 3;
    assert!(r.valid_drops());
    r.proxy_drops[0].1.expired = 255;
    r.desk.missing_masks[0].1 = 255;
    assert!(!r.valid_drops());
    r.proxy_finish_us.samples[13] = 0;
    assert!(r.valid_drops());
    assert_eq!(r.point(0, 13).unwrap().us, None);
}

#[test]
fn final_offer_cannot_have_been_replaced_by_a_later_picture() {
    let mut r = super::tests::fixture();
    r.proxy_shards = Some(8);
    r.latest_proxy = true;
    let last = r.frames - 1;
    r.desk.missing_masks = vec![(last, 32)];
    r.proxy_drops = vec![(
        last,
        DropMasks {
            superseded: 32,
            ..Default::default()
        },
    )];
    assert!(!r.valid_drops());
    r.proxy_drops[0].1 = DropMasks {
        expired: 32,
        ..Default::default()
    };
    assert!(r.valid_drops());
}
