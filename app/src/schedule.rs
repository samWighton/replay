//! Per-camera playout decisions. All times are session ticks.
#![forbid(unsafe_code)]

use replay_engine::residency::{MAX_FRAMES, READS, Requirement, Residency, Window};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Bus {
    Programme,
    Preview,
}

impl Bus {
    pub const ALL: [Self; 2] = [Self::Programme, Self::Preview];
}

const _: () = assert!(READS.is_multiple_of(Bus::ALL.len()));

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Speed {
    Normal,
    Half,
}

impl Speed {
    fn ticks_per_grain(self) -> u64 {
        match self {
            Self::Normal => 1,
            Self::Half => 2,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Clip {
    pub start: u64,
    pub end: u64,
    pub at: u64,
    pub speed: Speed,
}

impl Clip {
    fn finish(self) -> Option<u64> {
        let duration = self
            .end
            .checked_sub(self.start)?
            .checked_mul(self.speed.ticks_per_grain())?;
        self.at.checked_add(duration)
    }

    // Roll edits keep the mapping on either side fixed, including the
    // phase of repeated frames. A boundary cannot bisect a repeated Grain.
    fn boundary(self, tick: u64) -> Result<u64, &'static str> {
        let span = self.speed.ticks_per_grain();
        let delta = tick.abs_diff(self.at);
        if !delta.is_multiple_of(span) {
            return Err("cut would split a repeated grain");
        }
        if tick < self.at {
            self.start.checked_sub(delta / span)
        } else {
            self.start.checked_add(delta / span)
        }
        .ok_or("source boundary out of range")
    }

    fn source(self, tick: u64) -> Option<u64> {
        self.start
            .checked_add(tick.checked_sub(self.at)? / self.speed.ticks_per_grain())
            .filter(|&s| s < self.end)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Output {
    Black,
    Frame { source: u64, buffer: usize },
    Miss { source: u64 },
}

pub struct Schedule {
    next: u64,
    pub storage: Residency,
    clips: [Option<Clip>; 2],
    lookahead: u64,
    plan: Vec<Requirement>,
}

impl Schedule {
    pub fn new(frames: usize) -> Self {
        Self {
            next: 0,
            storage: Residency::new(frames),
            clips: [None; 2],
            lookahead: READS as u64,
            plan: Vec::with_capacity(MAX_FRAMES),
        }
    }

    pub fn dual(frames: usize) -> Self {
        let mut s = Self::new(frames);
        s.lookahead /= Bus::ALL.len() as u64;
        s
    }

    pub fn next(&self) -> u64 {
        self.next
    }

    pub fn book(&mut self, clip: Clip) -> Result<(), &'static str> {
        self.book_on(Bus::Programme, clip)
    }

    pub fn conflicts(&self, bus: Bus, clip: Clip) -> bool {
        let Some(current) = self.clips[bus as usize] else {
            return false;
        };
        current.at < clip.finish().unwrap_or(u64::MAX) && clip.at < exclusive_end(current)
    }

    pub fn book_on(&mut self, bus: Bus, clip: Clip) -> Result<(), &'static str> {
        if self.clips[bus as usize].is_some() {
            return Err("camera busy on this output");
        }
        let length = clip.end.checked_sub(clip.start).ok_or("reversed range")?;
        if length == 0 || length > self.plan.capacity() as u64 {
            return Err("invalid length");
        }
        if clip.at < self.next() || clip.finish().is_none() {
            return Err("invalid presentation time");
        }
        // This CLI only books recorded footage. Storage also supports gaps.
        if !self.storage.recorded(clip.start..clip.end) {
            return Err("range is not fully recorded");
        }
        let proposed = self.propose(bus, clip)?;
        self.storage.replace(&self.plan)?;
        self.clips = proposed;
        Ok(())
    }

    fn propose(&mut self, bus: Bus, clip: Clip) -> Result<[Option<Clip>; 2], &'static str> {
        let mut proposed = self.clips;
        proposed[bus as usize] = Some(clip);
        self.plan.clear();
        for c in proposed.into_iter().flatten() {
            self.append(c)?;
        }
        Ok(proposed)
    }

    /// Move a contiguous cut, preserving the outer edit points. `old` is
    /// also a precondition: a stale edit must not move a different cut.
    pub fn roll(schedules: &mut [Self], bus: Bus, old: u64, new: u64) -> Result<(), &'static str> {
        let [a, b] = schedules else {
            return Err("requires --dual");
        };
        assert_eq!(a.next, b.next);
        if old.min(new) < a.next {
            return Err("cut already aired");
        }
        let index = bus as usize;
        let (outgoing, incoming) = if a.clips[index].is_some_and(|c| c.at == old) {
            (b, a)
        } else {
            (a, b)
        };
        let (Some(mut left), Some(mut right)) = (outgoing.clips[index], incoming.clips[index])
        else {
            return Err("no adjacent cut");
        };
        if right.at != old || exclusive_end(left) != old {
            return Err("no adjacent cut at that tick");
        }
        let finish = exclusive_end(right);
        if new <= left.at || new >= finish {
            return Err("cut must leave both clips nonempty");
        }
        let left_end = left.boundary(new)?;
        let right_start = right.boundary(new)?;
        // Already aired footage may have been evicted. Only require the new
        // extension, since both original tails are protected by subscriptions.
        let available = if new > old {
            outgoing.storage.recorded(left.end..left_end)
        } else {
            incoming.storage.recorded(right_start..right.start)
        };
        if !available {
            return Err("extension is not fully recorded");
        }
        left.end = left_end;
        right.start = right_start;
        right.at = new;
        assert_eq!(left.finish(), Some(new));
        assert_eq!(right.finish(), Some(finish));
        let first = outgoing.propose(bus, left)?;
        let second = incoming.propose(bus, right)?;
        Residency::replace_pair(
            &mut outgoing.storage,
            &outgoing.plan,
            &mut incoming.storage,
            &incoming.plan,
        )?;
        outgoing.clips = first;
        incoming.clips = second;
        Ok(())
    }

    fn append(&mut self, clip: Clip) -> Result<(), &'static str> {
        let span = clip.speed.ticks_per_grain();
        let start = clip.start + self.next.saturating_sub(clip.at) / span;
        if clip.end - start > (MAX_FRAMES - self.plan.len()) as u64 {
            return Err("too many requirements");
        }
        for source in start..clip.end {
            let first = clip.at + (source - clip.start) * span;
            self.plan.push(Requirement {
                source,
                window: Window {
                    earliest: first.saturating_sub(self.lookahead - 1),
                    deadline: Some(first),
                    expiry: first + span,
                },
            });
        }
        Ok(())
    }

    pub fn output(&self) -> Output {
        self.on(Bus::Programme)
    }
    pub fn on(&self, bus: Bus) -> Output {
        let Some(source) = self.clips[bus as usize].and_then(|c| c.source(self.next())) else {
            return Output::Black;
        };
        match self.storage.ready(source) {
            Some(buffer) => Output::Frame { source, buffer },
            None => Output::Miss { source },
        }
    }

    /// Only advance after the programme writer has finished using the buffer.
    pub fn advance(&mut self) {
        self.next += 1;
        self.storage.advance_to(self.next);
        for clip in &mut self.clips {
            if clip.is_some_and(|c| self.next >= c.at && c.source(self.next).is_none()) {
                *clip = None;
            }
        }
    }
}

fn exclusive_end(admitted: Clip) -> u64 {
    admitted.finish().expect("validated exclusive end")
}
