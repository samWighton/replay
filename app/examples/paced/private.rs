//! Processor-owned immutable inputs. Workers, recent history and accepted
//! revisions may briefly share a frame, never a mutable storage slot.
use super::{FRAME_BYTES, INSERT, Pixels, Plan, disk::Disk};
use anyhow::{Context, Result};
use replay_pipeline::renders::Recent;
use std::sync::Arc;

pub struct Inputs {
    depth: usize,
    pool: Vec<Arc<Pixels>>,
    recent: Recent<Arc<Pixels>>,
    pins: [Option<(Plan, Arc<Pixels>)>; 3],
    reused: Vec<u64>,
}

impl Inputs {
    pub fn new(workers: usize, depth: usize) -> Self {
        // At most one returned or running job per worker. Extra pins
        // survive FIFO eviction while the three-picture edit waits.
        let slots = workers + depth + depth.min(INSERT.len());
        Self {
            depth,
            pool: (0..slots)
                .map(|_| Arc::new(vec![0xff; FRAME_BYTES]))
                .collect(),
            recent: Recent::new(depth),
            pins: std::array::from_fn(|_| None),
            reused: Vec::with_capacity(INSERT.len()),
        }
    }

    pub fn reserve(&mut self, plans: &[Plan]) {
        for (pin, &p) in self.pins.iter_mut().zip(&plans[INSERT]) {
            *pin = self
                .recent
                .get(p.production)
                .map(|pixels| (p, pixels.clone()));
        }
    }

    pub fn pinned(&self, p: Plan) -> bool {
        self.pins.iter().flatten().any(|(plan, _)| *plan == p)
    }

    pub fn acquire(&mut self, p: Plan, disk: &mut Disk) -> Result<Arc<Pixels>> {
        let pixels = if let Some(pin) = self
            .pins
            .iter_mut()
            .find(|pin| pin.as_ref().is_some_and(|(plan, _)| *plan == p))
        {
            self.reused.push(p.production.timestamp);
            pin.take().unwrap().1
        } else {
            let slot = self
                .pool
                .iter_mut()
                .find(|slot| Arc::strong_count(slot) == 1)
                .context("private input pool exhausted")?;
            disk.copy(p, Arc::get_mut(slot).context("input still shared")?)?;
            slot.clone()
        };
        self.recent.remember(p.production, pixels.clone());
        Ok(pixels)
    }

    pub fn hits(&self) -> usize {
        self.reused.len()
    }

    pub fn report(&self) -> serde_json::Value {
        let mut reused = self.reused.clone();
        reused.sort_unstable();
        serde_json::json!({"depth":self.depth,"buffers":self.pool.len(),"reused":reused})
    }
}

#[test]
fn a_pin_survives_eviction_but_never_matches_a_different_revision_or_angle() {
    let budget = super::Budget {
        read: 1,
        process: 8,
        publish: 1,
        eager: 24,
    };
    let old = super::plan(budget, 100, None, false).unwrap();
    let mut inputs = Inputs::new(1, 1);
    let input = inputs.pool[0].clone();
    inputs.recent.remember(old.production, input.clone());
    let plans = (0..103)
        .map(|i| super::plan(budget, i, (i >= 100).then_some(575), true).unwrap())
        .collect::<Vec<_>>();
    inputs.reserve(&plans);
    let new = plans[100];
    assert!(!inputs.pinned(old));
    assert!(inputs.pinned(new));
    inputs
        .recent
        .remember(plans[101].production, inputs.pool[1].clone());
    assert!(inputs.recent.get(new.production).is_none());
    assert!(inputs.pinned(new));
    assert!(!inputs.pinned(plans[101]));
    let mut cut = plans.clone();
    for i in INSERT {
        cut[i] = super::plan(budget, i, Some(575), false).unwrap();
    }
    inputs.reserve(&cut);
    assert!(!inputs.pinned(cut[101]));
    assert!(!inputs.pinned(new));
}
