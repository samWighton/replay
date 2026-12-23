//! Portable planning for one 50 Hz output. No I/O, codec or wall clock.
#![forbid(unsafe_code)]

mod insert;
mod sequence;
pub use sequence::AngleSequence;
pub mod rehearsal;
pub mod renders;
pub use insert::{AngleCut, Insert, RecutRefusal, ReplaySpeed};

/// One registered Source and its two time-aligned Flow UUIDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub source: u128,
    pub proxy: u128,
    pub production: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grain {
    pub flow: u128,
    pub timestamp: u64,
}

/// Resolved editorial instruction for a single output tick. `revision`
/// changes on a recut, even when the edit returns to the same angle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub source: u128,
    pub timestamp: u64,
    pub presentation: u64,
    pub transform: u128,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    /// Worst case read time, including dispatch and queueing.
    pub read: u64,
    /// From input handoff to an independent, completed output buffer.
    pub process: u64,
    /// Time reserved after render for downstream handoff.
    pub publish: u64,
    /// Additional lead permitted for this read, not the programme delay.
    pub eager: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub decision: Decision,
    pub proxy: Grain,
    pub production: Grain,
    pub earliest: u64,
    pub latest_dispatch: u64,
    pub delivery: u64,
    /// Exclusive. The processor must release or copy the input by this tick.
    pub expiry: u64,
    pub render_by: u64,
}

impl Plan {
    /// Route the result to the store for `production.flow`. Neither the
    /// proxy nor the editorial instruction crosses the storage boundary.
    pub fn demand(&self) -> replay_residency::Requirement {
        replay_residency::Requirement {
            source: self.production.timestamp,
            window: replay_residency::Window {
                earliest: self.earliest,
                deadline: Some(self.delivery),
                expiry: self.expiry,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Identity,
    Budget,
    Late,
}

impl Budget {
    /// Calculate latest safe instants backwards. Source timestamps are
    /// identities, not estimates of when HQ reaches the local store.
    pub fn plan(self, now: u64, pair: Pair, decision: Decision) -> Result<Plan, Refusal> {
        if pair.source != decision.source
            || [pair.source, pair.proxy, pair.production].contains(&0)
            || pair.proxy == pair.production
            || pair.source == pair.proxy
            || pair.source == pair.production
        {
            return Err(Refusal::Identity);
        }
        if self.read == 0 || self.process == 0 {
            return Err(Refusal::Budget);
        }
        let render_by = decision
            .presentation
            .checked_sub(self.publish)
            .ok_or(Refusal::Late)?;
        let delivery = render_by.checked_sub(self.process).ok_or(Refusal::Late)?;
        let latest_dispatch = delivery.checked_sub(self.read).ok_or(Refusal::Late)?;
        if now > latest_dispatch {
            return Err(Refusal::Late);
        }
        let grain = |flow| Grain {
            flow,
            timestamp: decision.timestamp,
        };
        Ok(Plan {
            decision,
            proxy: grain(pair.proxy),
            production: grain(pair.production),
            earliest: latest_dispatch.saturating_sub(self.eager).max(now),
            latest_dispatch,
            delivery,
            expiry: render_by,
            render_by,
        })
    }
}
