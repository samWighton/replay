//! Programme decisions for the single camera Flow. All times are session ticks.
#![forbid(unsafe_code)]

use replay_engine::residency::{READS, Requirement, Residency, Window};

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
    clip: Option<Clip>,
    plan: Vec<Requirement>,
}

impl Schedule {
    pub fn new(frames: usize) -> Self {
        Self {
            next: 0,
            storage: Residency::new(frames),
            clip: None,
            plan: Vec::with_capacity(frames),
        }
    }

    pub fn next(&self) -> u64 {
        self.next
    }

    pub fn book(&mut self, clip: Clip) -> Result<(), &'static str> {
        if self.clip.is_some() {
            return Err("programme busy");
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
        self.plan.clear();
        for source in clip.start..clip.end {
            let first = clip.at + (source - clip.start) * span;
            self.plan.push(Requirement {
                source,
                window: Window {
                    earliest: first.saturating_sub(READS as u64 - 1),
                    deadline: Some(first),
                    expiry: first + span,
                },
            });
        }
        self.storage.replace(&self.plan)?;
        self.clip = Some(clip);
        Ok(())
    }

    pub fn output(&self) -> Output {
        let Some(source) = self.clip.and_then(|c| c.source(self.next())) else {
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
        if self
            .clip
            .is_some_and(|c| self.next() >= c.at && c.source(self.next()).is_none())
        {
            self.clip = None;
        }
    }
}
