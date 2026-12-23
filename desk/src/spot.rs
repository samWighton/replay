//! A local reminder of an observed source picture. Carries no edit,
//! playback parameters, hold, command deadline or control authority.
use crate::Snapshot;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Spot {
    pub tick: u64,
    epoch: u64,
    identities: [(String, String); 2],
    // Local evidence only. A subsequent gap may displace an earlier
    // warning from the monitor before this moment reaches the feed.
    last_missing: [Option<u64>; 2],
}

impl Spot {
    pub fn observe(&mut self, s: &Snapshot) -> bool {
        let previous = self.last_missing;
        for (i, input) in s.inputs.iter().enumerate() {
            let Some(input) = input else {
                continue;
            };
            for [a, b] in input
                .upcoming_gap
                .into_iter()
                .chain(input.capture.as_ref().and_then(|c| c.last_gap_range))
            {
                if a <= self.tick && b > a {
                    self.last_missing[i] = self.last_missing[i].max(Some((b - 1).min(self.tick)));
                }
            }
        }
        previous != self.last_missing
    }
    /// Only confirmed holes intersecting the requested pictures block the
    /// reminder. Neither the publication schedule nor a later successful
    /// capture proves that this particular range is on disk.
    pub fn gap(&self, frames: u64) -> Option<String> {
        let start = self.tick.checked_add(1)?.saturating_sub(frames);
        let mut cameras = 0;
        let mut at_end = 0;
        let mut latest = 0;
        for (i, missing) in self.last_missing.into_iter().enumerate() {
            if let Some(tick) = missing
                && tick >= start
            {
                cameras |= 1 << i;
                if tick == self.tick {
                    at_end |= 1 << i;
                }
                latest = latest.max(tick);
            }
        }
        let name = match if at_end != 0 { at_end } else { cameras } {
            1 => "A",
            2 => "B",
            3 => "A + B",
            _ => return None,
        };
        Some(if latest >= self.tick {
            format!("{name} missed this picture · Choose another moment")
        } else {
            let available = self.tick - latest;
            if let Some((_, label)) = crate::preview::LENGTHS
                .iter()
                .rev()
                .find(|(n, _)| *n <= available)
            {
                format!("{name} gap · Try {label}")
            } else {
                format!("{name} gap · Fewer than 10 frames · Choose another moment")
            }
        })
    }

    pub fn feed_countdown(&self, s: &Snapshot) -> Option<String> {
        // inspection.tick is the next scheduled picture. Marking waits
        // for the exclusive feed boundary to pass.
        let ahead = self
            .tick
            .saturating_add(s.delay)
            .checked_sub(s.inspection.tick)?;
        Some(if ahead == 0 {
            "Next on feed".into()
        } else {
            format!("Feed in {}", crate::operator::seconds(ahead))
        })
    }

    pub fn countdown(&self, s: &Snapshot) -> String {
        use crate::operator::seconds;
        let ahead = |lag| {
            self.tick
                .saturating_add(lag)
                .saturating_sub(s.inspection.tick)
        };
        let feed = self
            .feed_countdown(s)
            .unwrap_or_else(|| "Feed elapsed".into());
        let Some(t) = &s.ingest else {
            return feed;
        };
        if ahead(t.publication_offset) > 0 {
            format!(
                "HQ due in {}   ·   {feed}",
                seconds(ahead(t.publication_offset))
            )
        } else if ahead(t.capture_lag) > 0 {
            format!("Sample in {}   ·   {feed}", seconds(ahead(t.capture_lag)))
        } else {
            feed
        }
    }

    pub fn new(epoch: u64, grain: u64, sources: &[String], flows: &[String]) -> Option<Self> {
        if sources.len() != 2 || flows.len() != 2 {
            return None;
        }
        Some(Self {
            last_missing: [None; 2],
            tick: grain.checked_sub(epoch)?,
            epoch,
            identities: std::array::from_fn(|i| (sources[i].clone(), flows[i].clone())),
        })
    }

    pub fn code(&self) -> String {
        let [(a, x), (b, y)] = &self.identities;
        format!("DMFSPOT1:{}:{}:{a}:{x}:{b}:{y}", self.epoch, self.tick)
    }

    pub fn matches(&self, s: &Snapshot) -> bool {
        s.inspection.epoch == self.epoch
            && s.inputs
                .iter()
                .zip(&self.identities)
                .all(|(input, (source, flow))| {
                    input
                        .as_ref()
                        .is_some_and(|i| i.source == *source && i.flow == *flow)
                })
    }

    pub fn parse(text: &str, s: &Snapshot) -> Option<Self> {
        if text.len() > 256 {
            return None;
        }
        let mut parts = text.trim().split(':');
        if parts.next()? != "DMFSPOT1" {
            return None;
        }
        let epoch = parts.next()?.parse::<u64>().ok()?;
        let tick = parts.next()?.parse::<u64>().ok()?;
        epoch.checked_add(tick)?;
        let mut spot = Self {
            last_missing: [None; 2],
            epoch,
            tick,
            identities: [
                (parts.next()?.into(), parts.next()?.into()),
                (parts.next()?.into(), parts.next()?.into()),
            ],
        };
        if parts.next().is_some() || !spot.matches(s) || spot.code() != text.trim() {
            return None;
        }
        spot.observe(s);
        Some(spot)
    }
}
