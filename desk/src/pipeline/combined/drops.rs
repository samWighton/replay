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
        if let Some(s) = &self.proxy_slip
            && (workers != 8
                || !matches!(self.clip_frames, 8 | 50)
                || s.camera >= 8
                || s.source >= self.frames
                || !(1..=25).contains(&s.ticks)
                || self.drops(s.source).all() & (1 << s.camera) == 0)
        {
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
            line.push_str(&format!(" · Injected {} ms at {}", s.ticks * 20, s.source));
        }
        Some(line)
    }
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
