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
        let last = |c: Clip| {
            c.at.saturating_add(
                c.end
                    .saturating_sub(c.start)
                    .saturating_mul(c.speed.ticks_per_grain()),
            )
        };
        current.at < last(clip) && clip.at < last(current)
    }

    pub fn book_on(&mut self, bus: Bus, clip: Clip) -> Result<(), &'static str> {
        if self.clips[bus as usize].is_some() {
            return Err("camera busy on this output");
        }
        let length = clip.end.checked_sub(clip.start).ok_or("reversed range")?;
        if length == 0 || length > self.plan.capacity() as u64 {
            return Err("invalid length");
        }
        let span = clip.speed.ticks_per_grain();
        if clip.at < self.next() || clip.at.checked_add(length * span).is_none() {
            return Err("invalid presentation time");
        }
        // This CLI only books recorded footage. Storage also supports gaps.
        if !self.storage.recorded(clip.start..clip.end) {
            return Err("range is not fully recorded");
        }
        let mut proposed = self.clips;
        proposed[bus as usize] = Some(clip);
        self.plan.clear();
        for c in proposed.into_iter().flatten() {
            self.append(c)?;
        }
        self.storage.replace(&self.plan)?;
        self.clips = proposed;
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
