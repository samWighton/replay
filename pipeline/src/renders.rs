//! Private output ownership for one session and programme Flow. Processing
//! owns these buffers, independently of the storage subscription's lifetime.
use crate::{Grain, Plan};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_POOL: AtomicU64 = AtomicU64::new(1);

/// Fixed-depth processor input history for one session. Store independent
/// immutable HQ inputs, never references to storage slots or graded results.
pub struct Recent<T> {
    slots: Box<[Option<(Grain, T)>]>,
    next: usize,
}

impl<T> Recent<T> {
    pub fn new(depth: usize) -> Self {
        Self {
            slots: std::iter::repeat_with(|| None).take(depth).collect(),
            next: 0,
        }
    }

    /// Record one actual worker start. Return the displaced input to the
    /// owner for recycling, or the incoming input if retention is disabled.
    pub fn remember(&mut self, input: Grain, pixels: T) -> Option<T> {
        if self.slots.is_empty() {
            return Some(pixels);
        }
        let old = self.slots[self.next].replace((input, pixels));
        self.next = (self.next + 1) % self.slots.len();
        old.map(|(_, pixels)| pixels)
    }

    /// Borrowing pins the entry. An asynchronous worker can instead clone
    /// an immutable shared owner, with its own bounded in-flight capacity.
    pub fn get(&self, input: Grain) -> Option<&T> {
        self.slots
            .iter()
            .flatten()
            .find_map(|(id, pixels)| (*id == input).then_some(pixels))
    }
}

pub struct Pool<T> {
    id: u64,
    tick: u64,
    last_output: Option<u64>,
    slots: Box<[Slot<T>]>,
}

enum Slot<T> {
    Free(T),
    Rendering(Plan),
    Retired,
    Ready(Plan, T),
}

/// Unique ownership transfers to the worker. Even after cancellation the
/// worker must return the lease with `complete`, including on failure.
#[must_use]
pub struct Lease<T> {
    pool: u64,
    index: usize,
    pixels: T,
}

impl<T> Lease<T> {
    pub fn pixels_mut(&mut self) -> &mut T {
        &mut self.pixels
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Blocked {
    WrongGrain,
    OutsideWindow,
    AlreadyScheduled,
    Full,
}

impl<T> Pool<T> {
    /// Supply independent result buffers, not references to input slots.
    pub fn new(buffers: impl ExactSizeIterator<Item = T>) -> Self {
        let id = NEXT_POOL
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("render pool identifiers exhausted");
        Self {
            id,
            tick: 0,
            last_output: None,
            slots: buffers.map(Slot::Free).collect(),
        }
    }

    pub fn advance_to(&mut self, tick: u64) {
        assert!(tick >= self.tick);
        self.tick = tick;
        self.discard(|p| p.render_by < tick);
    }

    /// Cancel superseded output, including same-angle parameter changes.
    pub fn invalidate_from(&mut self, presentation: u64) -> usize {
        self.invalidate(presentation..)
    }

    /// Keep already prepared returns outside the revised presentation range.
    pub fn invalidate(&mut self, range: impl std::ops::RangeBounds<u64>) -> usize {
        self.discard(|p| range.contains(&p.decision.presentation))
    }

    fn discard(&mut self, matches: impl Fn(&Plan) -> bool) -> usize {
        let mut count = 0;
        for slot in &mut self.slots {
            if let Slot::Rendering(p) | Slot::Ready(p, _) = slot
                && matches(p)
            {
                count += 1;
                if let Slot::Ready(_, pixels) = std::mem::replace(slot, Slot::Retired) {
                    *slot = Slot::Free(pixels);
                }
            }
        }
        count
    }

    pub fn start(&mut self, plan: Plan, input: Grain) -> Result<Lease<T>, Blocked> {
        if input != plan.production {
            return Err(Blocked::WrongGrain);
        }
        let presentation = plan.decision.presentation;
        if !(plan.earliest..=plan.delivery).contains(&self.tick)
            || self.last_output.is_some_and(|last| last >= presentation)
        {
            return Err(Blocked::OutsideWindow);
        }
        if self.slots.iter().any(|slot| {
            matches!(slot, Slot::Rendering(p) | Slot::Ready(p, _)
            if p.decision.presentation == presentation)
        }) {
            return Err(Blocked::AlreadyScheduled);
        }
        let (index, slot) = self
            .slots
            .iter_mut()
            .enumerate()
            .find(|(_, slot)| matches!(slot, Slot::Free(_)))
            .ok_or(Blocked::Full)?;
        let Slot::Free(pixels) = std::mem::replace(slot, Slot::Rendering(plan)) else {
            unreachable!()
        };
        Ok(Lease {
            pool: self.id,
            index,
            pixels,
        })
    }

    /// A foreign lease is returned intact to route to its original owner.
    /// `Ok(false)` means the buffer was recovered but the result discarded.
    pub fn complete(&mut self, lease: Lease<T>, success: bool) -> Result<bool, Lease<T>> {
        if lease.pool != self.id {
            return Err(lease);
        }
        let slot = &mut self.slots[lease.index];
        // The lease is neither constructible nor cloneable by a caller.
        // Its slot cannot be reused while a worker still owns it.
        if success && let Slot::Rendering(plan) = slot {
            *slot = Slot::Ready(*plan, lease.pixels);
            Ok(true)
        } else {
            *slot = Slot::Free(lease.pixels);
            Ok(false)
        }
    }

    pub fn ready(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| matches!(s, Slot::Ready(..)))
            .count()
    }

    /// Borrow only the exact result at the handoff tick. The borrow pins the
    /// buffer until the caller has copied it to the downstream publication.
    /// A miss closes that output too; no late replacement or repeat.
    pub fn handoff(&mut self, expected: Plan) -> Option<&T> {
        self.handoff_mut(expected).map(|p| &*p)
    }

    /// Same one-shot handoff, with exclusive access to the released slot.
    /// A downstream owner can swap in an equivalent spare instead of copying
    /// the picture. No worker can reuse the slot during this borrow.
    pub fn handoff_mut(&mut self, expected: Plan) -> Option<&mut T> {
        let at = expected.decision.presentation;
        if self.tick != expected.render_by || self.last_output.is_some_and(|last| last >= at) {
            return None;
        }
        self.last_output = Some(at);
        let index = self
            .slots
            .iter()
            .position(|s| matches!(s, Slot::Ready(p, _) if *p == expected));
        self.discard(|p| p.decision.presentation <= at);
        match &mut self.slots[index?] {
            Slot::Free(pixels) => Some(pixels),
            _ => unreachable!(),
        }
    }
}
