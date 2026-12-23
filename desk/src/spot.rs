//! A local reminder of an observed source picture. Carries no edit,
//! playback parameters, hold, command deadline or control authority.
use crate::Snapshot;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Spot {
    pub tick: u64,
    epoch: u64,
    identities: [(String, String); 2],
}

impl Spot {
    pub fn new(epoch: u64, grain: u64, sources: &[String], flows: &[String]) -> Option<Self> {
        if sources.len() != 2 || flows.len() != 2 {
            return None;
        }
        Some(Self {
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
        let spot = Self {
            epoch,
            tick,
            identities: [
                (parts.next()?.into(), parts.next()?.into()),
                (parts.next()?.into(), parts.next()?.into()),
            ],
        };
        (parts.next().is_none() && spot.matches(s) && spot.code() == text.trim()).then_some(spot)
    }
}
