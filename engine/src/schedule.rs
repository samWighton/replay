//! One live input, one programme. All times are 50 Hz ticks since session start.
//! The driver owns the actual memory and I/O. This module only owns reservations.
#![forbid(unsafe_code)]

use std::ops::Range;

pub const WRITES: usize = 4;
pub const READS: usize = 8;
pub const SLOTS: usize = WRITES + READS;
pub const MAX_FRAMES: usize = 1800;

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
    pub fn source(self, tick: u64) -> Option<u64> {
        self.start
            .checked_add(tick.checked_sub(self.at)? / self.speed.ticks_per_grain())
            .filter(|&s| s < self.end)
    }

    fn protects(self, source: u64, next: u64) -> bool {
        (self.start..self.end).contains(&source)
            && source - self.start >= next.saturating_sub(self.at) / self.speed.ticks_per_grain()
    }

    // Only called for an admitted clip: book checked the exclusive end for overflow.
    fn window(self, source: u64) -> Presentation {
        let span = self.speed.ticks_per_grain();
        let first = self.at + (source - self.start) * span;
        Presentation {
            first,
            end: first + span,
        }
    }
}

/// One I/O reservation serves all programme ticks in [first, end).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Presentation {
    pub first: u64,
    pub end: u64,
}

impl Presentation {
    fn contains(self, tick: u64) -> bool {
        (self.first..self.end).contains(&tick)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Request {
    pub buffer: usize,
    pub disk: usize,
    pub source: u64,
    // None denotes a write.
    pub presentation: Option<Presentation>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Output {
    Black,
    Frame { source: u64, buffer: usize },
    Miss { source: u64 },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Buffer {
    Free,
    Busy(Request),
    Ready(Request),
    Failed(Request),
}

impl Buffer {
    fn request(self) -> Option<Request> {
        match self {
            Self::Free => None,
            Self::Busy(r) | Self::Ready(r) | Self::Failed(r) => Some(r),
        }
    }
}

#[derive(Clone, Copy)]
enum Cell {
    Empty,
    Writing,
    Recorded(u64),
    Reading(u64),
}

pub struct Schedule {
    disk: Box<[Cell]>,
    buffers: [Buffer; SLOTS],
    clip: Option<Clip>,
    next: u64,
    last_capture: Option<u64>,
    stored: usize,
    evicted: u64,
}

impl Schedule {
    pub fn new(frames: usize) -> Self {
        assert!((WRITES + 1..=MAX_FRAMES).contains(&frames));
        Self {
            disk: vec![Cell::Empty; frames].into_boxed_slice(),
            buffers: [Buffer::Free; SLOTS],
            clip: None,
            next: 0,
            last_capture: None,
            stored: 0,
            evicted: 0,
        }
    }
    pub fn next(&self) -> u64 {
        self.next
    }
    pub fn stored(&self) -> usize {
        self.stored
    }
    pub fn evicted(&self) -> u64 {
        self.evicted
    }
    pub fn inflight(&self) -> usize {
        self.buffers
            .iter()
            .filter(|b| matches!(b, Buffer::Busy(_)))
            .count()
    }
    pub fn contains(&self, source: u64) -> bool {
        self.disk
            .iter()
            .any(|c| matches!(c, Cell::Recorded(n)|Cell::Reading(n) if *n==source))
    }
    pub fn book(&mut self, clip: Clip) -> Result<(), &'static str> {
        let length = clip.end.checked_sub(clip.start).ok_or("reversed range")?;
        if self.clip.is_some() {
            return Err("programme busy");
        }
        if length == 0 || length > (self.disk.len() - WRITES) as u64 {
            return Err("invalid length or no room for ingest");
        }
        let duration = length * clip.speed.ticks_per_grain();
        if clip.at < self.next || clip.at.checked_add(duration).is_none() {
            return Err("invalid presentation time");
        }
        // Only publish the new reservation after every check has passed.
        // Capture indices are strictly increasing; a source tick occurs at most
        // once. One scan bounds admission cost even for a full-length clip.
        let covered = self.disk.iter().filter(|cell|
            matches!(cell, Cell::Recorded(n) | Cell::Reading(n) if (clip.start..clip.end).contains(n))
        ).count();
        if covered as u64 != length {
            return Err("range is not fully recorded");
        }
        self.clip = Some(clip);
        Ok(())
    }
    fn free(&self, mut range: Range<usize>) -> Option<usize> {
        range.find(|&i| self.buffers[i] == Buffer::Free)
    }
    pub fn capture(&mut self, source: u64) -> Option<Request> {
        assert!(self.last_capture.is_none_or(|last| source > last));
        self.last_capture = Some(source);
        let buffer = self.free(0..WRITES)?;
        let mut candidate = None;
        let mut oldest = u64::MAX;
        for (i, cell) in self.disk.iter().enumerate() {
            match *cell {
                Cell::Empty => {
                    candidate = Some(i);
                    break;
                }
                Cell::Recorded(n)
                    if n < oldest && !self.clip.is_some_and(|clip| clip.protects(n, self.next)) =>
                {
                    candidate = Some(i);
                    oldest = n;
                }
                _ => {}
            }
        }
        let disk = candidate?;
        if matches!(self.disk[disk], Cell::Recorded(_)) {
            self.stored -= 1;
            self.evicted += 1;
        }
        self.disk[disk] = Cell::Writing;
        let req = Request {
            buffer,
            disk,
            source,
            presentation: None,
        };
        self.buffers[buffer] = Buffer::Busy(req);
        Some(req)
    }
    pub fn prefetch(&mut self) -> Option<Request> {
        let clip = self.clip?;
        let buffer = self.free(WRITES..SLOTS)?;
        let first = self.next.max(clip.at);
        for tick in first..self.next.saturating_add(READS as u64) {
            let source = clip.source(tick)?;
            let window = clip.window(source);
            if self
                .buffers
                .iter()
                .any(|b| b.request().is_some_and(|r| r.presentation == Some(window)))
            {
                continue;
            }
            let Some(disk) = self
                .disk
                .iter()
                .position(|c| matches!(c,Cell::Recorded(s) if *s==source))
            else {
                // A previous play of this frame missed its deadline. The old read
                // still pins the cell until its completion. Try other frames first.
                assert!(
                    self.disk
                        .iter()
                        .any(|c| matches!(c,Cell::Reading(s) if *s==source))
                );
                continue;
            };
            self.disk[disk] = Cell::Reading(source);
            let req = Request {
                buffer,
                disk,
                source,
                presentation: Some(window),
            };
            self.buffers[buffer] = Buffer::Busy(req);
            return Some(req);
        }
        None
    }
    pub fn complete(&mut self, buffer: usize, ok: bool) -> Request {
        let Buffer::Busy(req) = self.buffers[buffer] else {
            panic!("completion for idle slot")
        };
        self.buffers[buffer] = Buffer::Free;
        let cell = &mut self.disk[req.disk];
        if let Some(window) = req.presentation {
            assert!(matches!(*cell,Cell::Reading(n) if n==req.source));
            *cell = Cell::Recorded(req.source);
            if self.next < window.end {
                self.buffers[buffer] = if ok {
                    Buffer::Ready(req)
                } else {
                    Buffer::Failed(req)
                };
            }
        } else {
            assert!(matches!(*cell, Cell::Writing));
            *cell = if ok {
                self.stored += 1;
                Cell::Recorded(req.source)
            } else {
                Cell::Empty
            };
        }
        assert!(self.stored <= self.disk.len());
        req
    }
    pub fn output(&self) -> Output {
        let Some(source) = self.clip.and_then(|c| c.source(self.next)) else {
            return Output::Black;
        };
        for b in self.buffers {
            if let Buffer::Ready(req) = b
                && req.presentation.is_some_and(|w| w.contains(self.next))
            {
                assert_eq!(req.source, source);
                return Output::Frame {
                    source,
                    buffer: req.buffer,
                };
            }
        }
        Output::Miss { source }
    }
    /// Called only after publishing. Do not recycle an overdue read still owned by the kernel.
    pub fn advance(&mut self) {
        for b in &mut self.buffers {
            if let Buffer::Ready(r) | Buffer::Failed(r) = b
                && r.presentation.unwrap().end == self.next + 1
            {
                *b = Buffer::Free
            }
        }
        self.next += 1;
        if self
            .clip
            .is_some_and(|c| self.next >= c.at && c.source(self.next).is_none())
        {
            self.clip = None;
        }
    }
}
