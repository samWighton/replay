//! Bounded local control of the programme and preview buses.
mod cue;
pub(super) use cue::cli_request;

use anyhow::{Result, ensure};
use replay_app::schedule::{
    Bus, Clip, Cut, Decision, MAX_CLIPS, Promotion, Schedule, Speed, Switcher,
};
use replay_engine::residency::{Delivery, Hold, MAX_FRAMES, MAX_HOLDS};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Cursor},
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixDatagram},
    },
    path::Path,
    time::Duration,
};

pub use replay_app::{SOURCE, SOURCE_B};
pub const CAMERA: &str = "2ffe612f-e339-41a8-92cd-734eac0bca45";
pub const PROGRAM: &str = "d9589b79-25b9-4182-8f15-48c090c687b4";
pub const CAMERA_B: &str = "3cb163ce-1bf7-4de4-9f72-43ab915da620";
pub const PREVIEW: &str = "11bfdf58-df14-41b3-b5ae-568e187186b9";
pub const B_MARK: u64 = 1 << 63;
const MAX: usize = 512;
const COMMANDS_PER_TURN: usize = 4;
const SHOTS: usize = 4;
const RESPONSE: usize = 8192;
const GUARD_TICKS: u64 = 25;
const STALE: &str = "session epoch mismatch";
const EXPECT_EPOCH: &str = "REPLAY_EXPECT_EPOCH";

pub use replay_mxl::FlowId;

#[derive(Serialize, Debug, Default)]
pub struct DirectIo {
    source: &'static str,
    memory_alignment_bytes: usize,
    offset_alignment_bytes: usize,
}

impl From<replay_engine::ring::Alignment> for DirectIo {
    fn from(alignment: replay_engine::ring::Alignment) -> Self {
        use replay_engine::ring::AlignmentSource;
        Self {
            source: match alignment.source {
                AlignmentSource::Statx => "statx",
                AlignmentSource::Conservative => "fallback",
                AlignmentSource::Buffered => unreachable!("recording requires direct I/O"),
            },
            memory_alignment_bytes: alignment.memory,
            offset_alignment_bytes: alignment.offset,
        }
    }
}

#[derive(Serialize, Debug, Default)]
pub struct RecordingSpace {
    btrfs_nocow: bool,
    recording_bytes: u64,
    reserve_bytes: u64,
    available_bytes: u64,
    headroom_bytes: u64,
    minimum_headroom_bytes: u64,
}

impl From<replay_engine::store::Space> for RecordingSpace {
    fn from(space: replay_engine::store::Space) -> Self {
        assert!(space.minimum_available_bytes <= space.available_bytes);
        assert!(space.minimum_available_bytes >= space.reserve_bytes);
        Self {
            btrfs_nocow: space.btrfs_nocow,
            recording_bytes: space.recording_bytes,
            reserve_bytes: space.reserve_bytes,
            available_bytes: space.available_bytes,
            headroom_bytes: space.available_bytes - space.reserve_bytes,
            minimum_headroom_bytes: space.minimum_available_bytes - space.reserve_bytes,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Default)]
pub struct Status {
    #[serde(skip_deserializing)]
    pub direct_io: DirectIo,
    #[serde(skip_deserializing)]
    pub recording_space: RecordingSpace,
    #[serde(skip_deserializing)]
    pub input_health: [Option<crate::metrics::InputHealth>; 2],
    #[serde(skip_deserializing)]
    pub input_flows: [Option<FlowId>; 2],
    #[serde(skip_deserializing)]
    pub input_sources: [Option<FlowId>; 2],
    #[serde(skip_deserializing)]
    pub input_grades: [Option<replay_mxl::Grade>; 2],
    #[serde(default)]
    pub input_history: [Option<u64>; 2],
    #[serde(default)]
    pub publication_offset: u64,
    pub maximum_lag: Option<u64>,
    pub capture_lag: u64,
    pub delay: usize,
    pub cameras: usize,
    pub epoch: u64,
    pub next: u64,
    pub stored: usize,
    pub evicted: u64,
    pub misses: u64,
    pub capture_gaps: u64,
    pub late_outputs: u64,
    pub dropped: u64,
}
#[derive(Debug, PartialEq)]
enum Command {
    Status,
    Monitor,
    Metrics,
    Inspect(Option<u64>),
    Clear(Bus, Option<u64>, Option<u64>),
    Play(Bus, usize, Clip),
    Instant(Bus, usize, InstantSource, Speed),
    Cue(cue::Transport),
    DoubleFeed(Bus, [usize; 2], u64, Speed),
    Sequence(Bus, [(usize, Clip); SHOTS], usize),
    Replace(Bus, usize, usize, Clip),
    Roll(Bus, u64, u64),
    Timeline(Bus),
    Cut(Bus, Cut),
    ReturnCut(Bus, Cut, Option<u64>),
    Revise(Bus, Cut, Option<u64>),
    ReviseTake([usize; 2], u64, Option<u64>),
    Take(u64),
    Promote(u64, u64, u64, Promotion),
    Routes(Option<Bus>),
    Available(usize, u64),
    Common(u64),
    Holds(usize),
    Marks,
    Mark(MarkRequest),
    ReviseMark(Hold, Option<u64>),
    Hold(usize, Hold),
    Release(usize, Hold),
    Cancel(Bus, usize, u64),
    Trim(Bus, usize, u64, u64),
    Angle(Bus, usize, u64, SplitAt),
    Timing(Bus, usize, u64, SplitAt, TimingEdit),
    Stop,
}

#[derive(Debug, PartialEq)]
enum SplitAt {
    Exact(u64),
    Next,
}

impl SplitAt {
    fn parse(value: Option<&str>) -> Result<Self, &'static str> {
        match value {
            Some("next") => Ok(Self::Next),
            _ => tick(value).map(Self::Exact),
        }
    }

    fn resolve(
        self,
        schedules: &[Schedule],
        bus: Bus,
        camera: usize,
        at: u64,
    ) -> Result<u64, &'static str> {
        match self {
            Self::Exact(tick) => Ok(tick),
            Self::Next => {
                let s = schedules.get(camera).ok_or("requires --dual")?;
                let clip = s
                    .timeline(bus)
                    .find(|c| c.at == at && at <= s.next())
                    .ok_or("no matching current shot")?;
                clip.next_split(s.next())
                    .ok_or("no remaining split in current shot")
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum TimingEdit {
    Speed(Speed),
    Pause(u64),
    Resume(SplitAt),
    ExtendPause(u64),
}

impl TimingEdit {
    fn apply(
        self,
        schedules: &mut [Schedule],
        bus: Bus,
        camera: usize,
        at: u64,
        cut: u64,
        epoch: u64,
    ) -> Result<(Clip, Clip, Option<Clip>), &'static str> {
        let last = replay_mxl::MAX_CLOCK_INDEX
            .checked_sub(epoch)
            .ok_or("invalid epoch")?;
        match self {
            Self::Speed(speed) => {
                let (left, right) = Schedule::retime(schedules, bus, camera, at, cut, speed, last)?;
                Ok((left, right, None))
            }
            Self::Pause(duration) => {
                Schedule::pause(schedules, bus, camera, at, cut, duration, last)
            }
            Self::Resume(new) => {
                let new = new.resolve(schedules, bus, camera, at)?;
                let (left, right) = Schedule::resume(schedules, bus, camera, at, cut, new)?;
                Ok((left, right, None))
            }
            Self::ExtendPause(new) => {
                let (left, right) =
                    Schedule::extend_pause(schedules, bus, camera, at, cut, new, last)?;
                Ok((left, right, None))
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum MarkRequest {
    Recent(u64, u64),
    Feed(u64, u64),
    Exact(Hold),
    GuardedFeed(Hold),
    Trim(Hold, u64, u64),
}

#[derive(Debug, PartialEq)]
enum InstantSource {
    Recent(u64),
    Feed(u64),
    Marked(Hold),
}

impl InstantSource {
    fn book(
        self,
        schedules: &mut [Schedule],
        bus: Bus,
        camera: usize,
        speed: Speed,
    ) -> Result<Clip, &'static str> {
        match self {
            Self::Recent(n) => Schedule::instant(schedules, bus, camera, n, speed),
            Self::Feed(n) => Schedule::instant_feed(schedules, bus, camera, n, speed),
            Self::Marked(h) => Schedule::recall(schedules, bus, camera, h, speed),
        }
    }
}

fn output_grain(epoch: u64, tick: u64) -> Result<u64, &'static str> {
    epoch
        .checked_add(tick)
        .filter(|&n| n <= replay_mxl::MAX_CLOCK_INDEX)
        .ok_or("invalid output timestamp")
}

impl Command {
    // Validate the last *inclusive* boundary. The exclusive end can be
    // one beyond the SDK's last representable nanosecond timestamp.
    fn check_timestamp(&self, epoch: u64, next: u64) -> Result<(), &'static str> {
        let instant_last = |frames, speed| {
            Clip {
                start: 0,
                end: frames,
                at: next.checked_add(replay_app::schedule::INSTANT_LEAD)?,
                speed,
            }
            .finish()?
            .checked_sub(1)
        };
        let last = match self {
            Self::Play(_, _, clip) | Self::Replace(_, _, _, clip) => {
                clip.finish().and_then(|end| end.checked_sub(1))
            }
            Self::Sequence(_, shots, n) => {
                shots[*n - 1].1.finish().and_then(|end| end.checked_sub(1))
            }
            Self::Promote(start, end, at, _) => end
                .checked_sub(*start)
                .and_then(|span| span.checked_sub(1))
                .and_then(|offset| at.checked_add(offset)),
            Self::Cut(_, cut) | Self::ReturnCut(_, cut, _) => Some(cut.at),
            Self::Revise(_, _, Some(at)) | Self::ReviseTake(_, _, Some(at)) | Self::Take(at) => {
                Some(*at)
            }
            Self::DoubleFeed(_, _, n, speed) => n
                .checked_mul(2)
                .and_then(|frames| instant_last(frames, *speed)),
            Self::Instant(_, _, source, speed) => {
                let frames = match source {
                    InstantSource::Recent(n) | InstantSource::Feed(n) => *n,
                    InstantSource::Marked(h) => h.end.checked_sub(h.start).ok_or("invalid mark")?,
                };
                instant_last(frames, *speed)
            }
            // Timing edits check the computed end of the existing shot before commit.
            Self::Timing(..) | Self::Cue(_) => return Ok(()),
            // Other edits either preserve existing outer bounds or derive
            // their output tick from the live clock, not a supplied time.
            _ => return Ok(()),
        };
        output_grain(epoch, last.ok_or("invalid output interval")?)?;
        Ok(())
    }
}

fn camera(id: Option<&str>) -> Result<usize, &'static str> {
    match id {
        Some(SOURCE) => Ok(0),
        Some(SOURCE_B) => Ok(1),
        _ => Err("unknown source"),
    }
}

fn tick(value: Option<&str>) -> Result<u64, &'static str> {
    value.and_then(|s| s.parse().ok()).ok_or("expected tick")
}

fn speed(flag: Option<&str>) -> Result<Speed, &'static str> {
    match flag {
        None => Ok(Speed::Normal),
        Some("--half") => Ok(Speed::Half),
        Some("--quarter") => Ok(Speed::Quarter),
        _ => Err("unsupported playback speed"),
    }
}

fn clip(parts: &mut std::str::SplitAsciiWhitespace<'_>) -> Result<Clip, &'static str> {
    Ok(Clip {
        start: tick(parts.next())?,
        end: tick(parts.next())?,
        at: tick(parts.next())?,
        speed: speed(parts.next())?,
    })
}

fn cut(parts: &mut std::str::SplitAsciiWhitespace<'_>) -> Result<Cut, &'static str> {
    Ok(Cut {
        camera: camera(parts.next())?,
        at: tick(parts.next())?,
    })
}

fn hold_args(parts: &mut std::str::SplitAsciiWhitespace<'_>) -> Result<Hold, &'static str> {
    Ok(Hold {
        start: tick(parts.next())?,
        end: tick(parts.next())?,
        until: tick(parts.next())?,
    })
}

fn mark_command(
    op: &str,
    parts: &mut std::str::SplitAsciiWhitespace<'_>,
) -> Result<Command, &'static str> {
    Ok(Command::Mark(match op {
        "mark" => MarkRequest::Recent(tick(parts.next())?, tick(parts.next())?),
        "mark-feed" => MarkRequest::Feed(tick(parts.next())?, tick(parts.next())?),
        "mark-range" => MarkRequest::Exact(hold_args(parts)?),
        "trim-mark" => {
            MarkRequest::Trim(hold_args(parts)?, tick(parts.next())?, tick(parts.next())?)
        }
        _ => unreachable!(),
    }))
}

fn source_command(
    op: &str,
    parts: &mut std::str::SplitAsciiWhitespace<'_>,
) -> Result<Command, &'static str> {
    let camera = camera(parts.next())?;
    match op {
        "available" => Ok(Command::Available(
            camera,
            parts
                .next()
                .map(|v| tick(Some(v)))
                .transpose()?
                .unwrap_or(0),
        )),
        "holds" => Ok(Command::Holds(camera)),
        "hold" | "release" => {
            let h = hold_args(parts)?;
            Ok(if op == "hold" {
                Command::Hold(camera, h)
            } else {
                Command::Release(camera, h)
            })
        }
        _ => Err("unknown source command"),
    }
}

fn named_speed(name: Option<&str>) -> Result<Speed, &'static str> {
    match name {
        Some("normal") => Ok(Speed::Normal),
        Some("half") => Ok(Speed::Half),
        Some("quarter") => Ok(Speed::Quarter),
        _ => Err("expected normal, half or quarter"),
    }
}

fn sequence(
    bus: Bus,
    parts: &mut std::str::SplitAsciiWhitespace<'_>,
) -> Result<Command, &'static str> {
    let mut at = tick(parts.next())?;
    let empty = Clip {
        start: 0,
        end: 0,
        at: 0,
        speed: Speed::Normal,
    };
    let mut shots = [(0, empty); SHOTS];
    let mut n = 0;
    for shot in &mut shots {
        let Some(id) = parts.next() else { break };
        let start = tick(parts.next())?;
        let end = tick(parts.next())?;
        let mode = parts.next().ok_or("missing sequence speed")?;
        let clip = if let Some(duration) = mode.strip_prefix("freeze:") {
            let still = Clip::freeze(start, at, tick(Some(duration))?)?;
            if still.end != end {
                return Err("freeze requires exactly one source grain");
            }
            still
        } else {
            Clip {
                start,
                end,
                at,
                speed: named_speed(Some(mode))?,
            }
        };
        at = clip.finish().ok_or("invalid sequence timing")?;
        *shot = (camera(Some(id))?, clip);
        n += 1;
    }
    if n == 0 {
        return Err("empty sequence");
    }
    Ok(Command::Sequence(bus, shots, n))
}

fn bus_name(name: Option<&str>) -> Result<Bus, &'static str> {
    match name {
        Some("programme") => Ok(Bus::Programme),
        Some("preview") => Ok(Bus::Preview),
        _ => Err("unknown output"),
    }
}

fn parse_request(bytes: &[u8], epoch: u64, next: u64) -> Result<Command, &'static str> {
    parse_packet(bytes, epoch, next, false)
}

/// Consume the optional epoch and deadline. Only a short, unexpired deadline
/// attached to the current epoch qualifies as a guarded preview request.
fn command_header<'a>(
    parts: &mut std::str::SplitAsciiWhitespace<'a>,
    epoch: u64,
    next: u64,
) -> Result<(Option<&'a str>, Option<u64>), &'static str> {
    let mut verb = parts.next();
    let mut remaining = None;
    if let Some(expected) = verb.and_then(|v| v.strip_prefix('@')) {
        if expected.is_empty() || !expected.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid session epoch");
        }
        if expected
            .parse::<u64>()
            .map_err(|_| "invalid session epoch")?
            != epoch
        {
            return Err(STALE);
        }
        verb = parts.next();
        // Relative commands must not silently follow a stalled client into
        // a later play. Evaluate the exclusive bound on the engine thread.
        if verb == Some("before") {
            let expiry = tick(parts.next())?;
            if next >= expiry {
                return Err("command expired");
            }
            remaining = Some(expiry - next);
            verb = parts.next();
        }
    }
    Ok((verb, remaining))
}

fn parse_packet(
    bytes: &[u8],
    epoch: u64,
    next: u64,
    require_guard: bool,
) -> Result<Command, &'static str> {
    if bytes.len() > MAX {
        return Err("command too large");
    }
    let mut parts = std::str::from_utf8(bytes)
        .map_err(|_| "invalid UTF-8")?
        .split_ascii_whitespace();
    let (verb, remaining) = command_header(&mut parts, epoch, next)?;
    let guarded = remaining.is_some_and(|ticks| ticks <= GUARD_TICKS);
    let cmd = match verb {
        Some(op @ ("cue-preview" | "play-cue" | "cancel-cue")) => {
            Command::Cue(cue::Transport::parse(op, &mut parts)?)
        }
        Some("status") => Command::Status,
        Some("monitor") => Command::Monitor,
        Some("metrics") => Command::Metrics,
        Some("routes") => Command::Routes(parts.next().map(|b| bus_name(Some(b))).transpose()?),
        Some("inspect") => Command::Inspect(parts.next().map(|n| tick(Some(n))).transpose()?),
        Some("common") => Command::Common(parts.next().map_or(Ok(0), |n| tick(Some(n)))?),
        Some("stop") => Command::Stop,
        Some("take") => Command::Take(parts.next().map_or(Ok(next), |n| tick(Some(n)))?),
        Some(op @ ("untake" | "move-take")) => Command::ReviseTake(
            [camera(parts.next())?, camera(parts.next())?],
            tick(parts.next())?,
            (op == "move-take")
                .then(|| tick(parts.next()))
                .transpose()?,
        ),
        Some(op @ ("promote" | "promote-range")) => Command::Promote(
            tick(parts.next())?,
            tick(parts.next())?,
            tick(parts.next())?,
            if op == "promote" {
                Promotion::WholeShots
            } else {
                Promotion::Range
            },
        ),
        // The bridge forwards the original packet. Keep the short guard
        // on exact marks so the recorder can enforce its own feed boundary.
        Some("mark-range") if guarded => {
            let h = hold_args(&mut parts)?;
            if h.start >= h.end
                || h.end - h.start > 100
                || h.end > next
                || h.until <= next
                || h.until - next > 3000
            {
                return Err("invalid guarded feed mark");
            }
            Command::Mark(MarkRequest::GuardedFeed(h))
        }
        Some(op @ ("mark" | "mark-feed" | "mark-range" | "trim-mark")) => {
            mark_command(op, &mut parts)?
        }
        Some("marks") => Command::Marks,
        Some("renew") => Command::ReviseMark(hold_args(&mut parts)?, Some(tick(parts.next())?)),
        Some("unmark") => Command::ReviseMark(hold_args(&mut parts)?, None),
        Some(op @ ("available" | "hold" | "holds" | "release")) => source_command(op, &mut parts)?,
        Some("play") => Command::Play(Bus::Programme, camera(parts.next())?, clip(&mut parts)?),
        Some("preview") => Command::Play(Bus::Preview, camera(parts.next())?, clip(&mut parts)?),
        Some(op) => bus_command(op, &mut parts, remaining)?,
        None => return Err("unknown command"),
    };
    if !guarded && (require_guard || matches!(cmd, Command::Cue(_))) {
        return Err("expected a current guarded preview command");
    }
    if parts.next().is_some() {
        return Err("trailing data");
    }
    cmd.check_timestamp(epoch, next)?;
    Ok(cmd)
}

fn instant_command(
    op: &str,
    bus: Bus,
    parts: &mut std::str::SplitAsciiWhitespace<'_>,
) -> Result<Command, &'static str> {
    let first = camera(parts.next())?;
    if op == "double-feed" {
        let other = camera(parts.next())?;
        return Ok(Command::DoubleFeed(
            bus,
            [first, other],
            tick(parts.next())?,
            speed(parts.next())?,
        ));
    }
    let (source, speed) = match op {
        "freeze-feed" => (InstantSource::Feed(1), Speed::freeze(tick(parts.next())?)?),
        "recall" => (
            InstantSource::Marked(hold_args(parts)?),
            speed(parts.next())?,
        ),
        "instant-feed" => (
            InstantSource::Feed(tick(parts.next())?),
            speed(parts.next())?,
        ),
        "instant" => (
            InstantSource::Recent(tick(parts.next())?),
            speed(parts.next())?,
        ),
        _ => return Err("unknown instant command"),
    };
    Ok(Command::Instant(bus, first, source, speed))
}

fn block_revision(
    bus: Bus,
    parts: &mut std::str::SplitAsciiWhitespace<'_>,
    remaining: Option<u64>,
) -> Result<Option<u64>, &'static str> {
    // Bare and epoch-only CLI requests retain the tick-only contract.
    let (Bus::Preview, Some(ticks)) = (bus, remaining) else {
        return Ok(None);
    };
    if ticks > GUARD_TICKS {
        return Err("expected a current guarded preview command");
    }
    if parts.next() != Some("if-revision") {
        return Err("expected if-revision");
    }
    parts
        .next()
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse::<u64>().ok())
        .map(Some)
        .ok_or("invalid preview revision")
}

fn bus_command(
    op: &str,
    parts: &mut std::str::SplitAsciiWhitespace<'_>,
    remaining: Option<u64>,
) -> Result<Command, &'static str> {
    let bus = bus_name(parts.next())?;
    Ok(match op {
        "freeze" => Command::Play(
            bus,
            camera(parts.next())?,
            Clip::freeze(
                tick(parts.next())?,
                tick(parts.next())?,
                tick(parts.next())?,
            )?,
        ),
        "sequence" => sequence(bus, parts)?,
        "double-feed" | "freeze-feed" | "instant" | "instant-feed" | "recall" => {
            instant_command(op, bus, parts)?
        }
        "uncut" | "move-cut" => {
            let old = cut(parts)?;
            let new = if op == "move-cut" {
                Some(tick(parts.next())?)
            } else {
                None
            };
            Command::Revise(bus, old, new)
        }
        "cut" => Command::Cut(bus, cut(parts)?),
        "return-cut" => {
            Command::ReturnCut(bus, cut(parts)?, block_revision(bus, parts, remaining)?)
        }
        "replace" => Command::Replace(
            bus,
            camera(parts.next())?,
            camera(parts.next())?,
            clip(parts)?,
        ),
        "timeline" => Command::Timeline(bus),
        "clear" => Command::Clear(bus, None, None),
        "clear-current" => Command::Clear(
            bus,
            Some(tick(parts.next())?),
            block_revision(bus, parts, remaining)?,
        ),
        "trim" | "angle" | "speed" | "pause" | "resume" | "extend-pause" => {
            let from = camera(parts.next())?;
            let at = tick(parts.next())?;
            let value = parts.next();
            if op == "trim" {
                return Ok(Command::Trim(bus, from, at, tick(value)?));
            }
            let end = match op {
                "resume" | "extend-pause" => SplitAt::Exact(tick(value)?),
                _ => SplitAt::parse(value)?,
            };
            let edit = match op {
                "angle" => return Ok(Command::Angle(bus, from, at, end)),
                "pause" => TimingEdit::Pause(tick(parts.next())?),
                "resume" => TimingEdit::Resume(SplitAt::parse(parts.next())?),
                "extend-pause" => TimingEdit::ExtendPause(tick(parts.next())?),
                _ => TimingEdit::Speed(named_speed(parts.next())?),
            };
            Command::Timing(bus, from, at, end, edit)
        }
        "cancel" => Command::Cancel(bus, camera(parts.next())?, tick(parts.next())?),
        "roll" => Command::Roll(bus, tick(parts.next())?, tick(parts.next())?),
        _ => return Err("unknown command"),
    })
}

#[derive(Serialize, Default, Copy, Clone)]
struct Route {
    source: &'static str,
    at: u64,
}
#[derive(Serialize)]
struct Routes<'a> {
    selected: &'static str,
    pending: &'a [Route],
}

fn bus_routes<'a>(
    switcher: &Switcher,
    bus: Bus,
    pending: &'a mut [Route; MAX_CLIPS],
) -> Routes<'a> {
    let sources = [SOURCE, SOURCE_B];
    let mut count = 0;
    for cut in switcher.cuts(bus) {
        pending[count] = Route {
            source: sources[cut.camera],
            at: cut.at,
        };
        count += 1;
    }
    Routes {
        selected: sources[switcher.selected(bus)],
        pending: &pending[..count],
    }
}

fn routes<'a>(
    switcher: &Switcher,
    bus: Option<Bus>,
    status: &Status,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    #[derive(Serialize)]
    #[serde(untagged)]
    enum Selection<'a> {
        Single(Routes<'a>),
        Both {
            programme: Routes<'a>,
            preview: Routes<'a>,
        },
    }
    #[derive(Serialize)]
    struct Snapshot<'a> {
        epoch: u64,
        next: u64,
        delay: usize,
        #[serde(flatten)]
        selection: Selection<'a>,
    }
    if switcher.delay() == 0 {
        return Err("requires delayed mode");
    }
    let mut first = [Route::default(); MAX_CLIPS];
    let mut second = [Route::default(); MAX_CLIPS];
    let selection = match bus {
        Some(bus) => Selection::Single(bus_routes(switcher, bus, &mut first)),
        None => Selection::Both {
            programme: bus_routes(switcher, Bus::Programme, &mut first),
            preview: bus_routes(switcher, Bus::Preview, &mut second),
        },
    };
    json(
        response,
        &Snapshot {
            epoch: status.epoch,
            next: status.next,
            delay: switcher.delay(),
            selection,
        },
    )
}

const PAGE: usize = 128;
const _: () = assert!(PAGE * 44 + 1536 <= RESPONSE);

#[derive(Serialize)]
struct CoveragePage<'a> {
    ranges: &'a [[u64; 2]],
    resume: Option<u64>,
    range_count: usize,
    recorded_frames: u64,
    latest_range: Option<[u64; 2]>,
    longest_range: Option<[u64; 2]>,
    feed_range: Option<[u64; 2]>,
}

fn page(
    iter: impl Iterator<Item = std::ops::Range<u64>>,
    feed_end: Option<u64>,
    ranges: &mut [[u64; 2]; PAGE],
) -> CoveragePage<'_> {
    let mut range_count = 0;
    let mut recorded_frames = 0;
    let mut resume = None;
    let mut latest_range = None;
    let mut longest_range = None;
    let mut feed_range = None;
    let mut longest = 0;
    // Scan the bounded snapshot, never the timestamp span. Even a sparse
    // first page can identify the latest complete interval in this turn.
    for range in iter {
        let row = [range.start, range.end];
        if let Some(end) = feed_end
            && range.start < end
            && end <= range.end
        {
            assert!(feed_range.is_none());
            feed_range = Some([range.start, end]);
        }
        let length = range.end - range.start;
        assert!(length > 0 && length <= MAX_FRAMES as u64);
        recorded_frames += length;
        assert!(recorded_frames <= MAX_FRAMES as u64);
        if let Some(slot) = ranges.get_mut(range_count) {
            *slot = row;
        } else if range_count == PAGE {
            resume = Some(range.start);
        }
        if length >= longest {
            longest_range = Some(row);
            longest = length;
        }
        latest_range = Some(row);
        range_count += 1;
    }
    CoveragePage {
        ranges: &ranges[..range_count.min(PAGE)],
        resume,
        range_count,
        recorded_frames,
        latest_range,
        longest_range,
        feed_range,
    }
}

#[derive(Serialize)]
struct Common<'a> {
    epoch: u64,
    next: u64,
    flows: [Option<FlowId>; 2],
    #[serde(flatten)]
    coverage: CoveragePage<'a>,
}

fn common<'a>(
    schedules: &[Schedule],
    start: u64,
    status: &Status,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    let [a, b] = schedules else {
        return Err("requires --dual");
    };
    let mut entries = [[0; 2]; PAGE];
    let feed = Schedule::feed_end(schedules).ok();
    let bounds = start..u64::MAX;
    let coverage = if a.storage.fragmented(bounds.clone()) || b.storage.fragmented(bounds.clone()) {
        let mut scratch = [[0; MAX_FRAMES]; 2];
        page(
            a.storage.common(&b.storage, bounds, &mut scratch),
            feed,
            &mut entries,
        )
    } else {
        page(
            a.storage.common_coverage(&b.storage, bounds),
            feed,
            &mut entries,
        )
    };
    json(
        response,
        &Common {
            epoch: status.epoch,
            next: status.next,
            flows: status.input_flows,
            coverage,
        },
    )
}

#[derive(Serialize)]
struct Availability<'a> {
    source: &'static str,
    flow: &'a str,
    epoch: u64,
    next: u64,
    #[serde(flatten)]
    coverage: CoveragePage<'a>,
    #[serde(flatten)]
    pressure: Pressure,
}

#[derive(Serialize)]
struct FeedBreak {
    source_tick: u64,
    #[serde(flatten)]
    state: DeliveryView,
    #[serde(skip_serializing_if = "Option::is_none")]
    evicted_by: Option<u64>,
}

#[derive(Serialize)]
struct Unready {
    source_tick: u64,
    deadline: u64,
    expiry: u64,
    #[serde(flatten)]
    state: DeliveryView,
}

#[derive(Serialize)]
struct DeadlineCounts {
    overdue: usize,
    due: usize,
    upcoming: usize,
}

#[derive(Serialize)]
struct NextRead {
    source_tick: u64,
    deadline: Option<u64>,
}

#[derive(Serialize)]
struct QueueCounts {
    hard: usize,
    due_or_overdue: usize,
    best_effort: usize,
}

#[derive(Serialize)]
struct Pressure {
    read_queue: QueueCounts,
    empty: usize,
    free_write_buffers: usize,
    free_read_buffers: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_read_release: Option<(u64, usize)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_read: Option<NextRead>,
    oldest_evictable: Option<u64>,
    evicted: u64,
    writing: usize,
    evictable: usize,
    protected: usize,
    held_only: usize,
    demanded_only: usize,
    held_and_demanded: usize,
    io_only: usize,
    additional_frames: usize,
    reading: usize,
    ready: usize,
    retired: usize,
    failed: usize,
    backlog: DeadlineCounts,
    first_unready: Option<Unready>,
    next_prefetch: Option<NextRead>,
}

impl Pressure {
    fn snapshot(schedule: &Schedule, camera: usize, status: &Status) -> Self {
        let used = schedule.storage.occupancy();
        let backlog = schedule.storage.backlog();
        let free_read_buffers = schedule.storage.read_capacity()
            - (used.reading + used.ready + used.retired + used.failed);
        let queue = schedule.storage.read_queue();
        let read = queue.first.map(|req| NextRead {
            source_tick: req.source,
            deadline: req.window.deadline,
        });
        let (blocked_read, next_prefetch) = if free_read_buffers == 0 {
            (read, None)
        } else {
            (None, read)
        };
        Self {
            read_queue: QueueCounts {
                hard: queue.hard,
                due_or_overdue: queue.due_or_overdue,
                best_effort: queue.best_effort,
            },
            empty: used.empty,
            free_write_buffers: schedule.storage.write_capacity() - used.writing,
            oldest_evictable: used.oldest_evictable,
            evicted: schedule.storage.evicted(),
            writing: used.writing,
            evictable: used.evictable,
            protected: used.protected,
            held_only: used.held_only,
            demanded_only: used.demanded_only,
            held_and_demanded: used.held_and_demanded,
            io_only: used.io_only,
            additional_frames: schedule.additional_frames(),
            reading: used.reading,
            ready: used.ready,
            retired: used.retired,
            failed: used.failed,
            backlog: DeadlineCounts {
                overdue: backlog.overdue,
                due: backlog.due,
                upcoming: backlog.upcoming,
            },
            free_read_buffers,
            next_read_release: used.next_read_release,
            blocked_read,
            next_prefetch,
            first_unready: backlog.first.map(|req| Unready {
                source_tick: req.source,
                deadline: req.window.deadline.expect("hard deadline"),
                expiry: req.window.expiry,
                state: delivery_view(schedule, status, camera, req.source),
            }),
        }
    }
}

fn available<'a>(
    schedules: &[Schedule],
    camera: usize,
    start: u64,
    status: &Status,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    let schedule = schedules.get(camera).ok_or("requires --dual")?;
    let mut entries = [[0; 2]; PAGE];
    let feed = Schedule::feed_end(schedules).ok();
    let bounds = start..u64::MAX;
    let coverage = if schedule.storage.fragmented(bounds.clone()) {
        let mut scratch = [0; MAX_FRAMES];
        page(
            schedule.storage.available(bounds, &mut scratch),
            feed,
            &mut entries,
        )
    } else {
        page(schedule.storage.coverage(bounds), feed, &mut entries)
    };
    json(
        response,
        &Availability {
            source: [SOURCE, SOURCE_B][camera],
            flow: status.input_flows[camera]
                .as_ref()
                .expect("configured input")
                .text(),
            epoch: status.epoch,
            next: status.next,
            coverage,
            pressure: Pressure::snapshot(schedule, camera, status),
        },
    )
}

#[derive(Clone, Copy, Default, Serialize)]
struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<u16>,
    source: &'static str,
    start: u64,
    end: u64,
    at: u64,
    finish: u64,
    speed: &'static str,
}

fn json<'a>(
    response: &'a mut [u8],
    data: &(impl Serialize + ?Sized),
) -> Result<&'a str, &'static str> {
    let mut out = Cursor::new(&mut *response);
    serde_json::to_writer(&mut out, data).map_err(|_| "response too large")?;
    let len = usize::try_from(out.position()).expect("bounded response");
    Ok(std::str::from_utf8(&response[..len]).expect("JSON is UTF-8"))
}

fn entry(camera: usize, clip: Clip) -> Entry {
    Entry {
        duration: match clip.speed {
            Speed::Freeze(n) => Some(n.get()),
            _ => None,
        },
        source: [SOURCE, SOURCE_B][camera],
        start: clip.start,
        end: clip.end,
        at: clip.at,
        finish: clip.finish().expect("admitted clip has a valid output end"),
        speed: match clip.speed {
            Speed::Normal => "normal",
            Speed::Half => "half",
            Speed::Quarter => "quarter",
            Speed::Freeze(_) => "freeze",
        },
    }
}

#[derive(Serialize)]
struct GrainView {
    source: &'static str,
    flow: FlowId,
    source_tick: u64,
    grain: u64,
    #[serde(flatten)]
    state: DeliveryView,
}

#[derive(Serialize)]
struct DeliveryView {
    delivery: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture_pending: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture_gap: Option<crate::metrics::Gap>,
}
#[derive(Serialize)]
struct ReturnPoint {
    at: u64,
    remaining_ticks: u64,
    output_grain: Option<u64>,
    source: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    feed: Option<GrainView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alternate: Option<GrainView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cut_blocked_by: Option<Option<&'static str>>,
}

impl ReturnPoint {
    fn resolve(
        schedules: &[Schedule],
        switcher: &Switcher,
        status: &Status,
        bus: Bus,
        tick: u64,
        clip: Clip,
    ) -> Self {
        let at = Schedule::block_finish(schedules, bus, clip);
        let output_grain = output_grain(status.epoch, at).ok();
        let route = switcher.underlying(bus, at);
        let feed = output_grain.and(route);
        let alternate = feed.map(|d| {
            // Both delayed angles share the same source tick, regardless
            // of which camera the other bus happens to be showing.
            assert_eq!(schedules.len(), 2);
            assert!(d.source <= at && d.insert.is_none());
            Decision {
                camera: 1 - d.camera,
                ..d
            }
        });
        Self {
            at,
            remaining_ticks: at - tick,
            output_grain,
            source: route.map(|d| [SOURCE, SOURCE_B][d.camera]),
            feed: feed.map(|d| grain_view(schedules, status, d)),
            alternate: alternate.map(|d| grain_view(schedules, status, d)),
            // Run the actual admission checks, including queue capacity,
            // on the fixed-size routing table without reserving a cut.
            cut_blocked_by: alternate.map(|d| {
                let cut = Cut {
                    camera: d.camera,
                    at,
                };
                switcher.clone().return_cut(schedules, bus, cut).err()
            }),
        }
    }
}

#[derive(Serialize)]
struct Picture {
    #[serde(flatten)]
    grain: GrainView,
    insert: Option<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_split: Option<Option<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    continuation: Option<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    underlying: Option<Option<GrainView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    return_point: Option<ReturnPoint>,
}
#[derive(Serialize)]
struct Inspection {
    epoch: u64,
    next: u64,
    tick: u64,
    output_grain: u64,
    programme: Option<Picture>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<Option<Picture>>,
}

fn delivery_name(state: Delivery) -> &'static str {
    match state {
        Delivery::Missing => "missing",
        Delivery::Writing => "writing",
        Delivery::Recorded => "recorded",
        Delivery::Reading => "reading",
        Delivery::Retiring => "retiring",
        Delivery::Ready => "ready",
        Delivery::Failed => "failed",
    }
}

fn delivery_view(schedule: &Schedule, status: &Status, camera: usize, source: u64) -> DeliveryView {
    let state = schedule.storage.delivery(source);
    let capture_pending = (state == Delivery::Missing)
        .then(|| source >= status.next.saturating_sub(status.capture_lag));
    let capture_gap = if capture_pending == Some(false) {
        status.input_health[camera]
            .as_ref()
            .and_then(|h| h.gap_at(source))
    } else {
        None
    };
    DeliveryView {
        delivery: delivery_name(state),
        capture_pending,
        capture_gap,
    }
}

fn grain_view(schedules: &[Schedule], status: &Status, d: Decision) -> GrainView {
    GrainView {
        source: [SOURCE, SOURCE_B][d.camera],
        flow: status.input_flows[d.camera].expect("configured input"),
        source_tick: d.source,
        grain: status.epoch + d.source,
        state: delivery_view(&schedules[d.camera], status, d.camera, d.source),
    }
}

fn inspect<'a>(
    schedules: &[Schedule],
    switcher: &Switcher,
    status: &Status,
    at: Option<u64>,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    json(response, &inspection(schedules, switcher, status, at)?)
}

fn inspection(
    schedules: &[Schedule],
    switcher: &Switcher,
    status: &Status,
    at: Option<u64>,
) -> Result<Inspection, &'static str> {
    let tick = at.unwrap_or(status.next);
    if tick < status.next {
        return Err("tick already aired");
    }
    let absolute = output_grain(status.epoch, tick)?;
    let view = |d: Decision| {
        assert!(d.source <= tick);
        grain_view(schedules, status, d)
    };
    let resolve = |bus| {
        let d = switcher.decision(schedules, bus, tick)?;
        Some(Picture {
            grain: view(d),
            insert: d.insert.map(|c| entry(d.camera, c)),
            next_split: d.insert.map(|clip| clip.next_split(tick)),
            continuation: d
                .insert
                .and_then(|clip| schedules[d.camera].continuation(bus, clip))
                .map(|shot| entry(d.camera, shot)),
            underlying: d.insert.map(|_| switcher.underlying(bus, tick).map(view)),
            return_point: d
                .insert
                .map(|clip| ReturnPoint::resolve(schedules, switcher, status, bus, tick, clip)),
        })
    };
    Ok(Inspection {
        epoch: status.epoch,
        next: status.next,
        tick,
        output_grain: absolute,
        programme: resolve(Bus::Programme),
        preview: (schedules.len() == 2).then(|| resolve(Bus::Preview)),
    })
}

#[derive(Serialize)]
struct Queued {
    #[serde(flatten)]
    shot: Entry,
    first_delivery: &'static str,
    ready_grains: u64,
}

/// First future shot across both angles. A shot starting on `next`
/// already belongs to the inspected picture, not the queue.
fn queued(schedules: &[Schedule], bus: Bus, next: u64) -> Option<Queued> {
    let (camera, clip) = schedules
        .iter()
        .enumerate()
        .filter_map(|(camera, s)| {
            s.timeline(bus)
                .find(|clip| clip.at > next)
                .map(|clip| (camera, clip))
        })
        .min_by_key(|(_, clip)| clip.at)?;
    Some(Queued {
        shot: entry(camera, clip),
        first_delivery: delivery_name(schedules[camera].storage.delivery(clip.start)),
        ready_grains: schedules[camera].storage.ready_prefix(clip.start..clip.end),
    })
}

#[derive(Serialize)]
struct MonitorCamera {
    source: &'static str,
    flow: FlowId,
    #[serde(skip_serializing_if = "Option::is_none")]
    grade: Option<replay_mxl::Grade>,
    feed_range: Option<[u64; 2]>,
    protectable_feed_frames: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    holds_full_until: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    feed_break: Option<FeedBreak>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upcoming_gap: Option<[u64; 2]>,
    pressure: Pressure,
    capture: Option<crate::metrics::CaptureSummary>,
}
#[derive(Serialize)]
struct Monitor<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    io_timing: Option<crate::metrics::IoTiming>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ingest: Option<IngestTiming>,
    inspection: Inspection,
    programme_output: crate::metrics::BusReport,
    preview_output: Option<crate::metrics::BusReport>,
    instant_lead: u64,
    preview_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cue_limit: Option<u64>,
    cue_range: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_cue: Option<cue::Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_mark: Option<[u64; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shared_marks: Option<&'a [[u64; 3]]>,
    next_programme: Option<Queued>,
    next_preview: Option<Queued>,
    programme_cut: Option<Route>,
    preview_cut: Option<Route>,
    delay: usize,
    inputs: [Option<MonitorCamera>; 2],
    misses: u64,
    capture_gaps: u64,
    late_outputs: u64,
    dropped: u64,
}

#[derive(Serialize)]
struct IngestTiming {
    publication_offset: u64,
    capture_lag: u64,
}

impl Monitor<'_> {
    fn encode(mut self, response: &mut [u8]) -> Result<&str, &'static str> {
        // Full-width session ticks plus both escaped grades can leave too
        // little space for all holds. Don't allocate a serde error on overflow
        // or expose a partial list as the complete set of shared marks.
        struct Bounded<'a> {
            bytes: &'a mut [u8],
            len: usize,
        }
        impl io::Write for Bounded<'_> {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let end = self.len + buf.len();
                if let Some(dst) = self.bytes.get_mut(self.len..end) {
                    dst.copy_from_slice(buf);
                }
                self.len = end;
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut out = Bounded {
            bytes: response,
            len: 0,
        };
        loop {
            out.len = 0;
            serde_json::to_writer(&mut out, &self).map_err(|_| "invalid monitor")?;
            if out.len <= out.bytes.len() {
                return Ok(std::str::from_utf8(&out.bytes[..out.len]).expect("JSON is UTF-8"));
            }
            // Preserve the complete editorial list ahead of optional timing.
            if self.io_timing.take().is_none() {
                self.shared_marks.take().ok_or("response too large")?;
            }
        }
    }
}

fn monitor<'a>(
    schedules: &[Schedule],
    switcher: &Switcher,
    status: &Status,
    metrics: &crate::metrics::Metrics,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    let feed_end = Schedule::feed_end(schedules).ok();
    let next_cut = |bus| {
        switcher.cuts(bus).next().map(|cut| Route {
            source: [SOURCE, SOURCE_B][cut.camera],
            at: cut.at,
        })
    };
    let inputs = std::array::from_fn(|i| {
        schedules.get(i).map(|s| {
            let run = feed_end
                .map(|end| s.storage.recorded_suffix(end))
                .unwrap_or_default();
            let holds = s.storage.holds();
            MonitorCamera {
                source: [SOURCE, SOURCE_B][i],
                flow: status.input_flows[i].expect("configured input"),
                grade: status.input_grades[i],
                feed_range: (!run.is_empty()).then_some([run.start, run.end]),
                upcoming_gap: status.input_health[i]
                    .as_ref()
                    .and_then(|h| h.upcoming_gap(status.next, switcher.delay())),
                feed_break: run.start.checked_sub(1).map(|source_tick| FeedBreak {
                    source_tick,
                    state: delivery_view(s, status, i, source_tick),
                    evicted_by: s.storage.evicted_by(source_tick),
                }),
                protectable_feed_frames: s.protectable_suffix(run),
                holds_full_until: (holds.len() == MAX_HOLDS)
                    .then(|| holds.iter().map(|h| h.until).min().unwrap()),
                pressure: Pressure::snapshot(s, i, status),
                capture: status.input_health[i].as_ref().map(|h| h.capture_summary()),
            }
        })
    });
    let mut rows = [[0; 3]; MAX_HOLDS];
    let shared: &[_] = shared_mark_rows(schedules, &mut rows);
    let cue_limit = cue::limit(schedules, switcher);
    Monitor {
        io_timing: metrics.io_timing(),
        ingest: (status.capture_lag > 0).then_some(IngestTiming {
            publication_offset: status.publication_offset,
            capture_lag: status.capture_lag,
        }),
        inspection: inspection(schedules, switcher, status, None)?,
        programme_output: metrics.outputs[0].report(),
        preview_output: (schedules.len() == 2).then(|| metrics.outputs[1].report()),
        instant_lead: replay_app::schedule::INSTANT_LEAD,
        preview_revision: switcher.preview_revision(schedules),
        cue_limit,
        cue_range: cue_limit.is_some(),
        preview_cue: Schedule::active_cue(schedules).map(|c| cue::Receipt::new(schedules, c)),
        latest_mark: shared
            .iter()
            .copied()
            .max_by_key(|&[start, end, until]| (end, start, until)),
        shared_marks: cue_limit.map(|_| shared),
        next_programme: queued(schedules, Bus::Programme, status.next),
        next_preview: queued(schedules, Bus::Preview, status.next),
        programme_cut: next_cut(Bus::Programme),
        preview_cut: next_cut(Bus::Preview),
        delay: switcher.delay(),
        inputs,
        misses: status.misses,
        capture_gaps: status.capture_gaps,
        late_outputs: status.late_outputs,
        dropped: status.dropped,
    }
    .encode(response)
}

fn timeline<'a>(
    schedules: &[Schedule],
    bus: Bus,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    if bus as usize >= schedules.len() {
        return Err("requires --dual");
    }
    let mut entries = [Entry::default(); 2 * MAX_CLIPS];
    let mut n = 0;
    for (camera, schedule) in schedules.iter().enumerate() {
        for clip in schedule.timeline(bus) {
            entries[n] = entry(camera, clip);
            n += 1;
        }
    }
    entries[..n].sort_unstable_by_key(|e| e.at);
    json(response, &entries[..n])
}
pub fn listen(session: &Path) -> Result<UnixDatagram> {
    let socket = UnixDatagram::bind(session.join("control"))?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

fn holds<'a>(
    schedules: &[Schedule],
    camera: usize,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    let holds = schedules
        .get(camera)
        .ok_or("requires --dual")?
        .storage
        .holds();
    let mut rows = [[0; 3]; MAX_HOLDS];
    for (row, h) in rows.iter_mut().zip(holds) {
        *row = [h.start, h.end, h.until];
    }
    json(response, &rows[..holds.len()])
}

#[derive(Default, Serialize)]
struct MarkBudget<'a> {
    source: &'static str,
    free_holds: usize,
    additional_frames: usize,
    release_gain: &'a [usize],
}

fn mark_budget<'a>(
    schedule: &Schedule,
    camera: usize,
    rows: &[[u64; 3]],
    gains: &'a mut [usize; MAX_HOLDS],
) -> MarkBudget<'a> {
    let additional_frames = schedule.additional_frames();
    for (gain, &[start, end, until]) in gains.iter_mut().zip(rows) {
        let after = schedule.additional_frames_without(Hold { start, end, until });
        assert!(after >= additional_frames && (after - additional_frames) as u64 <= end - start);
        *gain = after - additional_frames;
    }
    MarkBudget {
        source: [SOURCE, SOURCE_B][camera],
        free_holds: MAX_HOLDS - schedule.storage.holds().len(),
        additional_frames,
        release_gain: &gains[..rows.len()],
    }
}

fn shared_mark_rows<'a>(
    schedules: &[Schedule],
    rows: &'a mut [[u64; 3]; MAX_HOLDS],
) -> &'a mut [[u64; 3]] {
    let mut len = 0;
    for h in Schedule::shared_marks(schedules) {
        rows[len] = [h.start, h.end, h.until];
        len += 1;
    }
    &mut rows[..len]
}

fn marks<'a>(
    schedules: &[Schedule],
    status: &Status,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    #[derive(Serialize)]
    struct Snapshot<'a> {
        epoch: u64,
        next: u64,
        cameras: usize,
        marks: &'a [[u64; 3]],
        budgets: &'a [MarkBudget<'a>],
    }
    let mut rows = [[0; 3]; MAX_HOLDS];
    let rows = shared_mark_rows(schedules, &mut rows);
    rows.sort_unstable_by_key(|&[start, end, until]| (until, start, end));
    let mut gains = [[0; MAX_HOLDS]; 2];
    let mut budgets = [MarkBudget::default(), MarkBudget::default()];
    for (i, (s, gain)) in schedules.iter().zip(&mut gains).enumerate() {
        budgets[i] = mark_budget(s, i, rows, gain);
    }
    json(
        response,
        &Snapshot {
            epoch: status.epoch,
            next: status.next,
            cameras: schedules.len(),
            marks: rows,
            budgets: &budgets[..schedules.len()],
        },
    )
}

#[derive(Serialize)]
struct Mark {
    cameras: usize,
    start: u64,
    end: u64,
    until: u64,
}

fn mark<'a>(
    schedules: &mut [Schedule],
    request: MarkRequest,
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    let Hold { start, end, until } = match request {
        MarkRequest::Recent(frames, ttl) => Schedule::mark(schedules, frames, ttl)?,
        MarkRequest::Feed(frames, ttl) => Schedule::mark_feed(schedules, frames, ttl)?,
        MarkRequest::Exact(h) => Schedule::mark_range(schedules, h)?,
        MarkRequest::GuardedFeed(h) => {
            if h.end > Schedule::feed_end(schedules)? {
                return Err("mark extends beyond elapsed feed");
            }
            Schedule::mark_range(schedules, h)?
        }
        MarkRequest::Trim(old, start, end) => Schedule::trim_mark(schedules, old, start..end)?,
    };
    json(
        response,
        &Mark {
            cameras: schedules.len(),
            start,
            end,
            until,
        },
    )
}

#[derive(Serialize)]
struct Cleared {
    at: u64,
    removed: usize,
}

fn clear<'a>(
    schedules: &mut [Schedule],
    bus: Bus,
    expected_return: Option<u64>,
    edited: &mut impl FnMut(Bus, usize, Clip, &'static str),
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    let at = schedules[0].next();
    let mut removed = 0;
    for (camera, clip) in Schedule::clear_inserts(schedules, bus, expected_return)? {
        edited(bus, camera, clip, "cleared");
        removed += 1;
    }
    json(response, &Cleared { at, removed })
}

fn route(
    cmd: Command,
    switcher: &mut Switcher,
    schedules: &[Schedule],
) -> Result<&'static str, &'static str> {
    let next = schedules[0].next();
    match cmd {
        Command::ReturnCut(bus, cut, _) => switcher.return_cut(schedules, bus, cut)?,
        Command::Revise(bus, old, new) => switcher.revise(bus, old, new, next)?,
        Command::ReviseTake(cameras, old, new) => switcher.revise_take(cameras, old, new, next)?,
        Command::Take(at) => switcher.take_at(at, next)?,
        Command::Cut(bus, cut) => switcher.cut(bus, cut, next)?,
        _ => unreachable!("not a route change"),
    }
    Ok("accepted")
}

fn book_instant<'a>(
    cmd: Command,
    schedules: &mut [Schedule],
    edited: &mut impl FnMut(Bus, usize, Clip, &'static str),
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    match cmd {
        Command::DoubleFeed(bus, cameras, frames, speed) => {
            let clips = Schedule::double_feed(schedules, bus, cameras, frames, speed)?;
            for (camera, clip) in cameras.into_iter().zip(clips) {
                edited(bus, camera, clip, accepted(speed));
            }
            json(
                response,
                &[entry(cameras[0], clips[0]), entry(cameras[1], clips[1])],
            )
        }
        Command::Instant(bus, camera, source, speed) => {
            let clip = source.book(schedules, bus, camera, speed)?;
            edited(bus, camera, clip, accepted(speed));
            json(response, &entry(camera, clip))
        }
        _ => unreachable!("not an instant booking"),
    }
}

fn schedule_command<'a>(
    cmd: Command,
    schedules: &mut [Schedule],
    switcher: &mut Switcher,
    status: &Status,
    edited: &mut impl FnMut(Bus, usize, Clip, &'static str),
    rolled: &mut impl FnMut(Bus, u64, u64),
    response: &'a mut [u8],
) -> Result<&'a str, &'static str> {
    if let Command::Clear(_, _, Some(expected)) | Command::ReturnCut(_, _, Some(expected)) = cmd
        && switcher.preview_revision(schedules) != expected
    {
        return Err("preview revision changed");
    }
    match cmd {
        Command::Clear(bus, end, _) => clear(schedules, bus, end, edited, response),
        Command::DoubleFeed(..) | Command::Instant(..) => {
            book_instant(cmd, schedules, edited, response)
        }
        Command::Mark(request) => mark(schedules, request, response),
        Command::Revise(..)
        | Command::ReviseTake(..)
        | Command::Take(_)
        | Command::ReturnCut(..)
        | Command::Cut(..) => route(cmd, switcher, schedules),
        Command::Timing(bus, camera, at, cut, edit) => {
            let cut = cut.resolve(schedules, bus, camera, at)?;
            let changes = edit.apply(schedules, bus, camera, at, cut, status.epoch)?;
            let reply = report_timing(bus, camera, cut, changes, edited);
            json(response, &reply)
        }
        edit => apply_edit(edit, schedules, edited, rolled),
    }
}

/// Transport edits refer to a selection even when the actual clip is a
/// one-frame freeze. The clip start is also the selected In.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueTrace {
    pub id: u64,
    pub end: u64,
}

pub fn service(
    socket: &UnixDatagram,
    schedules: &mut [Schedule],
    switcher: &mut Switcher,
    status: &Status,
    mut edited: impl FnMut(Bus, usize, Clip, &'static str, Option<CueTrace>),
    mut rolled: impl FnMut(Bus, u64, u64),
    metrics: &mut crate::metrics::Metrics,
) -> Result<bool> {
    let start = std::time::Instant::now();
    let mut packet = [0; MAX + 1];
    let mut stop = false;
    let mut count = 0;
    for _ in 0..COMMANDS_PER_TURN {
        let (n, addr) = match socket.recv_from(&mut packet) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            other => other?,
        };
        count += 1;
        metrics.control.received += 1;
        if !is_control_client(&addr) {
            metrics.control.ignored += 1;
            continue;
        }
        let mut response = [0; RESPONSE];
        let result =
            parse_request(&packet[..n], status.epoch, status.next).and_then(|cmd| match cmd {
                Command::Inspect(at) => inspect(schedules, switcher, status, at, &mut response),
                Command::Holds(camera) => holds(schedules, camera, &mut response),
                Command::Marks => marks(schedules, status, &mut response),
                Command::Routes(bus) => routes(switcher, bus, status, &mut response),
                Command::Common(start) => common(schedules, start, status, &mut response),
                Command::Available(camera, start) => {
                    available(schedules, camera, start, status, &mut response)
                }
                Command::Timeline(bus) => timeline(schedules, bus, &mut response),
                Command::Status => json(&mut response, status),
                Command::Monitor => monitor(schedules, switcher, status, metrics, &mut response),
                Command::Metrics => json(&mut response, &metrics.summary()),
                Command::Cue(transport) => {
                    cue::limit(schedules, switcher).ok_or("requires delayed mode")?;
                    transport.apply(
                        schedules,
                        status.epoch,
                        &metrics.outputs[Bus::Preview as usize],
                        &mut edited,
                        &mut response,
                    )
                }
                Command::Stop => {
                    stop = true;
                    Ok("stopping")
                }
                edit => schedule_command(
                    edit,
                    schedules,
                    switcher,
                    status,
                    &mut |bus, camera, clip, kind| edited(bus, camera, clip, kind, None),
                    &mut rolled,
                    &mut response,
                ),
            });
        // A departed command client must not interrupt playout.
        metrics.control.rejected += u64::from(result.is_err());
        let sent = socket.send_to_addr(result.unwrap_or_else(|msg| msg).as_bytes(), &addr);
        metrics.control.unanswered += u64::from(sent.is_err());
        if stop {
            break;
        }
    }
    if count > 0 {
        metrics.control.full_turns += u64::from(count == COMMANDS_PER_TURN);
        let us = start.elapsed().as_micros().try_into().unwrap_or(u64::MAX);
        metrics.control.max_turn_us = metrics.control.max_turn_us.max(us);
    }
    Ok(stop)
}

fn report_timing(
    bus: Bus,
    camera: usize,
    cut: u64,
    (left, right, resume): (Clip, Clip, Option<Clip>),
    edited: &mut impl FnMut(Bus, usize, Clip, &'static str),
) -> Entry {
    // Moving the resume point replaces a previously booked continuation at `cut`.
    if right.at != cut {
        assert!(matches!(left.speed, Speed::Freeze(_)) && resume.is_none());
        edited(bus, camera, Clip { at: cut, ..right }, "cancelled");
    }
    edited(
        bus,
        camera,
        left,
        if right.at > cut {
            "extended"
        } else {
            "trimmed"
        },
    );
    edited(bus, camera, right, accepted(right.speed));
    if let Some(shot) = resume {
        edited(bus, camera, shot, accepted(shot.speed));
    }
    entry(camera, right)
}

fn is_control_client(addr: &SocketAddr) -> bool {
    addr.as_abstract_name()
        .is_some_and(|s| s.starts_with(b"replay-"))
}

fn accepted(speed: Speed) -> &'static str {
    match speed {
        Speed::Normal => "accepted",
        Speed::Half => "accepted_half",
        Speed::Quarter => "accepted_quarter",
        Speed::Freeze(_) => "accepted_freeze",
    }
}

fn replaced(speed: Speed) -> &'static str {
    match speed {
        Speed::Normal => "replaced",
        Speed::Half => "replaced_half",
        Speed::Quarter => "replaced_quarter",
        Speed::Freeze(_) => "replaced_freeze",
    }
}

fn camera_mut(schedules: &mut [Schedule], camera: usize) -> Result<&mut Schedule, &'static str> {
    schedules.get_mut(camera).ok_or("requires --dual")
}

fn edit_target(
    schedules: &mut [Schedule],
    bus: Bus,
    camera: usize,
) -> Result<&mut Schedule, &'static str> {
    if bus as usize >= schedules.len() {
        return Err("requires --dual");
    }
    camera_mut(schedules, camera)
}

fn apply_edit(
    cmd: Command,
    schedules: &mut [Schedule],
    edited: &mut impl FnMut(Bus, usize, Clip, &'static str),
    rolled: &mut impl FnMut(Bus, u64, u64),
) -> Result<&'static str, &'static str> {
    match cmd {
        Command::Promote(start, end, at, mode) => {
            for (camera, clip) in Schedule::copy_preview(schedules, start, end, at, mode)? {
                edited(Bus::Programme, camera, clip, accepted(clip.speed));
            }
        }
        Command::Sequence(bus, shots, n) => {
            Schedule::sequence(schedules, bus, &shots[..n])?;
            for &(camera, clip) in &shots[..n] {
                edited(bus, camera, clip, accepted(clip.speed));
            }
        }
        Command::ReviseMark(h, until) => Schedule::revise_mark(schedules, h, until)?,
        Command::Hold(camera, h) => camera_mut(schedules, camera)?.hold(h)?,
        Command::Release(camera, h) => Schedule::release_hold(schedules, camera, h)?,
        Command::Angle(bus, from, at, cut) => {
            let cut = cut.resolve(schedules, bus, from, at)?;
            let (left, right) = Schedule::angle(schedules, bus, from, at, cut)?;
            edited(bus, from, left, "trimmed");
            edited(bus, 1 - from, right, accepted(right.speed));
        }
        Command::Replace(bus, from, to, clip) => {
            Schedule::replace(schedules, bus, from, to, clip)?;
            edited(bus, to, clip, replaced(clip.speed));
        }
        Command::Trim(bus, camera, at, until) => {
            let clip = edit_target(schedules, bus, camera)?.trim(bus, at, until)?;
            edited(bus, camera, clip, "trimmed");
        }
        Command::Cancel(bus, camera, at) => {
            let clip = edit_target(schedules, bus, camera)?.cancel(bus, at)?;
            edited(bus, camera, clip, "cancelled");
        }
        Command::Roll(bus, old, new) => {
            Schedule::roll(schedules, bus, old, new)?;
            rolled(bus, old, new);
        }
        Command::Play(bus, camera, clip) => {
            Schedule::sequence(schedules, bus, &[(camera, clip)])?;
            edited(bus, camera, clip, accepted(clip.speed));
        }
        Command::Metrics
        | Command::Timing(..)
        | Command::Clear(..)
        | Command::Inspect(_)
        | Command::Instant(_, _, _, _)
        | Command::Cue(_)
        | Command::DoubleFeed(..)
        | Command::Mark(_)
        | Command::Holds(_)
        | Command::Marks
        | Command::Revise(_, _, _)
        | Command::ReviseTake(..)
        | Command::Take(_)
        | Command::Status
        | Command::Monitor
        | Command::Stop
        | Command::Timeline(_)
        | Command::Available(_, _)
        | Command::Common(_)
        | Command::Routes(_)
        | Command::ReturnCut(..)
        | Command::Cut(_, _) => {
            unreachable!("not an edit")
        }
    }
    Ok("accepted")
}

pub fn expected_epoch() -> Result<Option<u64>> {
    std::env::var_os(EXPECT_EPOCH)
        .map(|value| {
            value
                .to_str()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| anyhow::anyhow!("invalid {EXPECT_EPOCH}"))
        })
        .transpose()
}

#[cfg(feature = "bridge")]
pub fn preview_request(command: &str, epoch: u64, next: u64) -> Result<(), &'static str> {
    match parse_packet(command.as_bytes(), epoch, next, true)? {
        Command::Mark(MarkRequest::GuardedFeed(_))
        | Command::Cue(_)
        | Command::Instant(Bus::Preview, _, InstantSource::Feed(_) | InstantSource::Marked(_), _)
        | Command::DoubleFeed(Bus::Preview, ..)
        | Command::ReturnCut(Bus::Preview, _, Some(_))
        | Command::Clear(Bus::Preview, Some(_), Some(_)) => Ok(()),
        _ => Err("preview edits only"),
    }
}

pub fn send(session: &Path, command: &str) -> Result<String> {
    let guarded;
    let command = if let Some(expected) = expected_epoch()? {
        guarded = format!("@{expected} {command}");
        guarded.as_str()
    } else {
        command
    };
    send_exact(session, command)
}

pub(super) fn send_exact(session: &Path, command: &str) -> Result<String> {
    ensure!(command.len() <= MAX, "command too large");
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("replay-{}-{serial}", std::process::id());
    let socket = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    socket.connect(session.join("control"))?;
    socket.send(command.as_bytes())?;
    let mut response = [0; RESPONSE + 1];
    let n = socket.recv(&mut response)?;
    ensure!(n <= RESPONSE, "oversized control reply");
    let text = std::str::from_utf8(&response[..n])?;
    ensure!(text != STALE, "{STALE}: check {EXPECT_EPOCH}");
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(bytes: &[u8]) -> Result<Command, &'static str> {
        parse_request(bytes, 42, 0)
    }

    #[test]
    fn desk_requests_expire_at_the_boundary_and_cannot_cross_epochs() {
        let cue = format!("instant-feed preview {SOURCE} 10 --half");
        let guarded = format!("@42 before 125 {cue}");
        let expected = parse_request(cue.as_bytes(), 42, 124).unwrap();
        assert_eq!(parse_request(guarded.as_bytes(), 42, 124), Ok(expected));
        assert_eq!(
            parse_request(guarded.as_bytes(), 42, 125),
            Err("command expired")
        );
        assert_eq!(parse_request(guarded.as_bytes(), 43, 1), Err(STALE));
        assert_eq!(
            parse_request(b"@42 before 20 clear-current preview 35", 42, 20),
            Err("command expired")
        );
        for bad in [
            "before 125 stop",
            "@42 before stop",
            "@42 before 1 before 2 stop",
        ] {
            assert!(parse(bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn only_deadline_bound_preview_block_edits_require_a_revision() {
        for body in [
            "clear-current preview 20".to_owned(),
            format!("return-cut preview {SOURCE} 20"),
        ] {
            assert!(parse(body.as_bytes()).is_ok());
            assert!(parse(format!("@42 {body}").as_bytes()).is_ok());
            assert!(parse(format!("{body} if-revision 3").as_bytes()).is_err());
            let guarded = format!("@42 before 20 {body}");
            assert!(parse(format!("{guarded} if-revision {}", u64::MAX).as_bytes()).is_ok());
            for suffix in [
                "",
                "3",
                "if-revision",
                "if-revision +1",
                "if-revision 18446744073709551616",
                "if-revision 1 extra",
            ] {
                assert!(parse(format!("{guarded} {suffix}").as_bytes()).is_err());
            }
            assert!(parse(format!("@42 before 26 {body}").as_bytes()).is_err());
        }
        assert!(parse(b"@42 before 20 clear-current programme 20").is_ok());
    }

    #[test]
    fn edits_reject_unclockable_grains_but_accept_last_nanosecond_boundary() {
        let last = u64::MAX / 20_000_000 - 42;
        let invalid = last + 1;
        assert_eq!(parse_request(b"take", 42, 17), Ok(Command::Take(17)));
        assert_eq!(parse(b"take 52"), Ok(Command::Take(52)));
        let instant = format!("instant programme {SOURCE} 1 --quarter");
        let double = format!("double-feed preview {SOURCE} {SOURCE_B} 1 --quarter");
        assert!(parse_request(double.as_bytes(), 42, last - 10).is_ok());
        assert_eq!(
            parse_request(double.as_bytes(), 42, last - 9),
            Err("invalid output timestamp")
        );
        let feed = format!("instant-feed preview {SOURCE_B} 1 --quarter");
        assert_eq!(
            parse_request(feed.as_bytes(), 42, last - 6),
            Ok(Command::Instant(
                Bus::Preview,
                1,
                InstantSource::Feed(1),
                Speed::Quarter
            ))
        );
        assert_eq!(
            parse_request(feed.as_bytes(), 42, last - 5),
            Err("invalid output timestamp")
        );
        assert!(parse_request(instant.as_bytes(), 42, last - 6).is_ok());
        let recall = format!("recall preview {SOURCE_B} 20 21 {last} --quarter");
        assert!(parse_request(recall.as_bytes(), 42, last - 6).is_ok());
        assert_eq!(
            parse_request(recall.as_bytes(), 42, last - 5),
            Err("invalid output timestamp")
        );
        assert_eq!(
            parse_request(instant.as_bytes(), 42, last - 5),
            Err("invalid output timestamp")
        );
        for request in [
            format!("play {SOURCE} 0 1 {invalid}"),
            format!("play {SOURCE} 0 1 {}", u64::MAX - 1),
            format!("preview {SOURCE} 0 1 {last} --half"),
            format!("replace programme {SOURCE} {SOURCE_B} 1 2 {last} --quarter"),
            format!("sequence programme {last} {SOURCE} 0 1 normal {SOURCE_B} 0 1 half"),
            format!("promote 10 12 {last}"),
            format!("promote-range 10 12 {last}"),
            format!("cut programme {SOURCE} {invalid}"),
            format!("return-cut programme {SOURCE} {invalid}"),
            format!("take {invalid}"),
            format!("move-cut preview {SOURCE_B} 2 {}", u64::MAX),
            format!("move-take {SOURCE} {SOURCE_B} 2 {invalid}"),
        ] {
            assert_eq!(
                parse(request.as_bytes()),
                Err("invalid output timestamp"),
                "{request}"
            );
        }
        for request in [
            format!("play {SOURCE} 0 1 {last}"),
            format!("cut preview {SOURCE_B} {last}"),
            format!("return-cut preview {SOURCE_B} {last}"),
            format!("promote 0 2 {}", last - 1),
        ] {
            assert!(parse(request.as_bytes()).is_ok(), "{request}");
        }
    }

    fn desk_client(
        dir: &Path,
        metrics: &mut crate::metrics::Metrics,
    ) -> Result<impl FnMut(&mut [Schedule], &str) -> Result<String>> {
        let mut send =
            desk_client_with_edits(dir, |bus, _, _, _, _| assert_eq!(bus, Bus::Preview))?;
        Ok(move |pair: &mut [Schedule], message: &str| send(pair, message, metrics))
    }

    fn desk_client_with_edits(
        dir: &Path,
        mut edited: impl FnMut(Bus, usize, Clip, &'static str, Option<CueTrace>),
    ) -> Result<impl FnMut(&mut [Schedule], &str, &mut crate::metrics::Metrics) -> Result<String>>
    {
        let server = listen(dir)?;
        let name = format!(
            "replay-desk-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        );
        let client = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
        client.connect(dir.join("control"))?;
        client.set_nonblocking(true)?;
        let mut switcher = Switcher::new(10);
        Ok(
            move |pair: &mut [Schedule],
                  message: &str,
                  metrics: &mut crate::metrics::Metrics|
                  -> Result<String> {
                client.send(message.as_bytes())?;
                let status = Status {
                    epoch: 42,
                    next: pair[0].next(),
                    input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
                    ..Default::default()
                };
                assert!(!service(
                    &server,
                    pair,
                    &mut switcher,
                    &status,
                    &mut edited,
                    |_, _, _| panic!(),
                    metrics
                )?);
                let mut bytes = [0; RESPONSE];
                let len = client.recv(&mut bytes)?;
                Ok(std::str::from_utf8(&bytes[..len])?.to_owned())
            },
        )
    }

    fn advance_desk(pair: &mut [Schedule; 2], count: usize) {
        for _ in 0..count {
            for s in &mut *pair {
                let w = s.storage.capture(s.next()).unwrap();
                s.storage.complete(w.buffer, true);
                s.advance();
            }
        }
    }

    #[test]
    fn guarded_marks_require_elapsed_dual_feed_but_local_ranges_do_not() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        let mark = "@42 before 55 mark-range 10 20 100";
        assert_eq!(request(&mut pair[..1], mark)?, "requires delayed mode");
        assert_eq!(
            request(&mut pair, "@42 before 55 mark-range 10 21 100")?,
            "mark extends beyond elapsed feed"
        );
        assert!(pair.iter().all(|s| s.storage.holds().is_empty()));
        assert!(request(&mut pair, mark)?.starts_with('{'));
        assert!(request(&mut pair, "@42 before 55 mark-range 0 20 100")?.starts_with('{'));
        assert_eq!(
            request(&mut pair, &format!("hold {SOURCE} 1 20 101"))?,
            "accepted"
        );
        let view: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert_eq!(view["latest_mark"], serde_json::json!([10, 20, 100]));
        assert_eq!(
            view["shared_marks"],
            serde_json::json!([[10, 20, 100], [0, 20, 100]])
        );

        let mut direct = [0, 1].map(|_| Schedule::dual(64));
        advance_desk(&mut direct, 30);
        assert_eq!(request(&mut direct, mark)?, "requires delayed mode");
        assert!(direct.iter().all(|s| s.storage.holds().is_empty()));
        assert!(request(&mut direct[..1], "@42 mark-range 10 30 5000")?.starts_with('{'));
        assert!(request(&mut pair, "mark-range 20 30 5000")?.starts_with('{'));
        Ok(())
    }

    #[test]
    fn preview_revision_rejects_same_end_edits_but_survives_the_shot_boundary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        let bus = Bus::Preview;
        let first = Clip::freeze(10, 30, 4).unwrap();
        let second = Clip::freeze(12, 34, 4).unwrap();
        Schedule::sequence(&mut pair, bus, &[(0, first), (1, second)]).unwrap();
        let monitor = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
        let original = monitor(request(&mut pair, "monitor")?)["preview_revision"]
            .as_u64()
            .unwrap();
        let clear = |rev| format!("@42 before 38 clear-current preview 38 if-revision {rev}");
        let reroute =
            |rev| format!("@42 before 38 return-cut preview {SOURCE} 38 if-revision {rev}");
        // An edit and undo on the second camera restore every visible field.
        Schedule::replace(&mut pair, bus, 1, 1, Clip::freeze(13, 34, 4).unwrap()).unwrap();
        Schedule::replace(&mut pair, bus, 1, 1, second).unwrap();
        for command in [clear(original), reroute(original)] {
            assert_eq!(request(&mut pair, &command)?, "preview revision changed");
        }
        let restored = monitor(request(&mut pair, "monitor")?);
        assert!(restored["preview_cut"].is_null());
        let rev = restored["preview_revision"].as_u64().unwrap();
        // Even a byte-identical replacement is a new booking.
        Schedule::replace(&mut pair, bus, 0, 0, first).unwrap();
        assert_eq!(request(&mut pair, &clear(rev))?, "preview revision changed");
        let current = monitor(request(&mut pair, "monitor")?)["preview_revision"]
            .as_u64()
            .unwrap();
        advance_desk(&mut pair, 4);
        assert_eq!(request(&mut pair, &reroute(current))?, "accepted");
        assert_eq!(
            request(&mut pair, &clear(current))?,
            "preview revision changed"
        );
        let routed = monitor(request(&mut pair, "monitor")?)["preview_revision"]
            .as_u64()
            .unwrap();
        assert!(request(&mut pair, &clear(routed))?.starts_with('{'));
        assert!(pair[1].timeline(bus).next().is_none());
        Ok(())
    }

    #[test]
    fn preview_revision_tracks_hidden_routes_and_only_committed_changes() {
        let mut pair = [0, 1].map(|_| Schedule::delayed(15, 10).unwrap());
        advance_desk(&mut pair, 12);
        let mut switcher = Switcher::new(10);
        let bus = Bus::Preview;
        let still = Clip::freeze(4, 12, 6).unwrap();
        let tail = Clip {
            start: 5,
            end: 7,
            at: 18,
            speed: Speed::Normal,
        };
        // Camera A prepares successfully but B cannot admit two frames.
        assert_eq!(
            Schedule::sequence(&mut pair, bus, &[(0, still), (1, tail)]),
            Err("insufficient delayed-playout capacity")
        );
        assert_eq!(switcher.preview_revision(&pair), 1);
        pair[0].book_on(bus, still).unwrap();
        let cut = Cut { camera: 0, at: 14 };
        switcher.cut(Bus::Programme, cut, 12).unwrap();
        assert_eq!(switcher.preview_revision(&pair), 3);
        switcher.cut(bus, cut, 12).unwrap();
        let before = switcher.preview_revision(&pair);
        assert_eq!(before, 5);
        switcher.cut(bus, cut, 12).unwrap();
        assert!(switcher.revise(bus, cut, Some(11), 12).is_err());
        assert!(switcher.revise_take([0, 1], 14, None, 12).is_err());
        assert_eq!(switcher.preview_revision(&pair), before);
        advance_desk(&mut pair, 2);
        assert_eq!(switcher.preview_revision(&pair), before ^ 1);
        switcher.select(&pair, bus);
        assert_eq!(switcher.preview_revision(&pair), before ^ 1);
        let next = Cut { camera: 1, at: 16 };
        switcher.cut(bus, next, 14).unwrap();
        switcher.revise(bus, next, None, 14).unwrap();
        assert_eq!(switcher.preview_revision(&pair), 8);
        switcher.take_at(16, 14).unwrap();
        assert_eq!(switcher.preview_revision(&pair), 10);
        switcher.revise_take([0, 0], 16, Some(17), 14).unwrap();
        assert_eq!(switcher.preview_revision(&pair), 12);
    }

    #[test]
    fn private_holds_can_block_shared_mark_until_a_camera_slot_expires() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        for offset in 0..MAX_HOLDS {
            pair[1]
                .hold(Hold {
                    start: 10,
                    end: 11,
                    until: 31 + offset as u64,
                })
                .unwrap();
        }
        let full: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert!(full["inputs"][0].get("holds_full_until").is_none());
        assert_eq!(full["inputs"][1]["holds_full_until"], 31);
        assert!(
            full["inputs"][1]["protectable_feed_frames"]
                .as_u64()
                .unwrap()
                >= 10
        );
        assert!(full["latest_mark"].is_null());
        let mark = "@42 before 55 mark-range 10 20 100";
        assert_eq!(request(&mut pair, mark)?, "hold list full");
        assert!(pair[0].storage.holds().is_empty());
        advance_desk(&mut pair, 1);
        let free: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert!(free["inputs"][1].get("holds_full_until").is_none());
        assert!(request(&mut pair, mark)?.starts_with('{'));
        let restored: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert_eq!(restored["latest_mark"], serde_json::json!([10, 20, 100]));
        assert_eq!(restored["inputs"][1]["holds_full_until"], 32);
        Ok(())
    }

    #[test]
    fn stale_block_edits_cannot_target_a_replacement_cue_with_the_same_return() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        pair[0]
            .book_on(Bus::Preview, Clip::freeze(10, 30, 8).unwrap())
            .unwrap();
        let clear = "@42 before 38 clear-current preview 38 if-revision 3";
        assert!(request(&mut pair, clear)?.starts_with('{'));
        request(&mut pair, "@42 before 38 mark-range 10 20 38")?;
        request(
            &mut pair,
            &format!("@42 before 38 cue-preview {SOURCE_B} 10 20 38 1500"),
        )?;
        advance_desk(&mut pair, 4);
        let cue = Schedule::active_cue(&pair).unwrap();
        assert_eq!(cue.still.finish(), Some(38));
        let reroute = format!("@42 before 38 return-cut preview {SOURCE} 38 if-revision 3");
        for command in [clear, &reroute] {
            assert_eq!(request(&mut pair, command)?, "preview revision changed");
            let fresh = command.replace("if-revision 3", "if-revision 7");
            assert_eq!(request(&mut pair, &fresh)?, "preview cued; use cancel-cue");
        }
        let monitor: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert!(monitor["preview_cut"].is_null());
        assert_eq!(Schedule::active_cue(&pair), Some(cue));
        assert_eq!(pair[1].timeline(Bus::Preview).next(), Some(cue.still));
        assert!(request(&mut pair, "@42 before 38 cancel-cue 1")?.starts_with('{'));
        assert!(pair[1].timeline(Bus::Preview).next().is_none());
        Ok(())
    }

    #[test]
    fn parked_preview_receipts_and_telemetry_follow_only_committed_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut edits = Vec::new();
        let mut send = desk_client_with_edits(dir.path(), |bus, camera, clip, kind, trace| {
            assert_eq!((bus, camera), (Bus::Preview, 1));
            edits.push((kind, clip, trace.unwrap()));
        })?;
        let mut request = |pair: &mut [Schedule; 2], msg: &str| send(pair, msg, &mut metrics);
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        let park = format!("@42 before 55 cue-preview {SOURCE_B} 10 20 100 1500");
        let parse = |reply: String| serde_json::from_str::<serde_json::Value>(&reply);
        let mark = parse(request(&mut pair, "@42 before 55 mark-range 10 20 100")?)?;
        assert_eq!(mark["cameras"], 2);
        let receipt = parse(request(&mut pair, &park)?)?;
        assert_eq!(
            receipt,
            serde_json::json!({
                "id":1,"source":SOURCE_B,"start":10,"end":20,"until":100,
                "at":33,"finish":100,"ready":false
            })
        );
        let pending = parse(request(&mut pair, "monitor")?)?;
        assert_eq!(pending["cue_limit"], 1500);
        assert_eq!(pending["preview_cue"], receipt);
        buffer_parked_picture(&mut pair);
        let active = parse(request(&mut pair, "monitor")?)?;
        assert_eq!(active["preview_cue"]["ready"], true);
        assert_eq!(
            request(&mut pair, "@42 before 55 play-cue 1 --half")?,
            "cue picture not published"
        );
        let cancelled = parse(request(&mut pair, "@42 before 55 cancel-cue 1")?)?;
        assert_eq!(cancelled, active["preview_cue"]);
        let cleared = parse(request(&mut pair, "monitor")?)?;
        assert!(cleared.get("preview_cue").is_none());
        let trimmed = parse(request(&mut pair, &format!("{park} 12 18"))?)?;
        assert_eq!(trimmed["id"], 2);
        buffer_parked_picture(&mut pair);
        assert_eq!(
            request(&mut pair, "@42 before 55 cancel-cue 1")?,
            "stale preview cue"
        );
        publish_parked_picture(&mut metrics, &mut pair);
        let moving = parse(send(
            &mut pair,
            "@42 before 55 play-cue 2 --quarter",
            &mut metrics,
        )?)?;
        assert_eq!(
            moving,
            serde_json::json!({
                "source":SOURCE_B,"start":12,"end":18,"at":40,"finish":64,"speed":"quarter"
            })
        );
        let monitor = parse(send(&mut pair, "monitor", &mut metrics)?)?;
        assert!(monitor.get("preview_cue").is_none());
        assert_eq!(monitor["next_preview"]["at"], 40);
        assert!(
            pair.iter()
                .all(|s| s.timeline(Bus::Programme).next().is_none())
        );
        drop(send);
        assert_cue_edits(&edits);
        assert_eq!(metrics.control.rejected, 2);
        Ok(())
    }

    fn buffer_parked_picture(pair: &mut [Schedule; 2]) {
        advance_desk(pair, 3);
        while let Some(read) = pair[1].storage.prefetch() {
            pair[1].storage.complete(read.buffer, true);
        }
    }

    #[test]
    fn roll_requires_the_latest_publication_to_match_the_parked_angle_and_trim() -> Result<()> {
        use replay_app::schedule::Output;
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut send = desk_client_with_edits(dir.path(), |_, _, _, kind, _| {
            assert_eq!(kind, "accepted_freeze");
        })?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        let mark = Hold {
            start: 10,
            end: 20,
            until: 100,
        };
        Schedule::mark_range(&mut pair, mark).unwrap();
        let park = format!("@42 before 55 cue-preview {SOURCE_B} 10 20 100 60 12 18");
        assert!(send(&mut pair, &park, &mut metrics)?.starts_with('{'));
        buffer_parked_picture(&mut pair);
        let cue = Schedule::active_cue(&pair).unwrap();
        assert!(pair[1].storage.ready(12).is_some());
        let play = "@42 before 55 play-cue 1 --half";
        for tick in 0..33 {
            metrics.outputs[1].publish(tick, 1, Output::Black, false, |_| unreachable!());
        }
        for (camera, picture) in [
            (
                0,
                Output::Frame {
                    source: 12,
                    buffer: 0,
                },
            ),
            (
                1,
                Output::Frame {
                    source: 10,
                    buffer: 0,
                },
            ),
            (1, Output::Miss { source: 12 }),
            (1, Output::Black),
        ] {
            metrics.outputs[1].publish(pair[1].next(), camera, picture, false, |_| {
                (crate::metrics::MissReason::ReadPending, None)
            });
            advance_desk(&mut pair, 1);
            assert_eq!(
                send(&mut pair, play, &mut metrics)?,
                "cue picture not published"
            );
            assert_eq!(Schedule::active_cue(&pair), Some(cue));
            assert_eq!(pair[1].timeline(Bus::Preview).next(), Some(cue.still));
        }
        Ok(())
    }

    fn publish_parked_picture(metrics: &mut crate::metrics::Metrics, pair: &mut [Schedule; 2]) {
        let preview = &mut metrics.outputs[Bus::Preview as usize];
        let at = pair[1].next();
        for tick in 0..at {
            preview.publish(
                tick,
                1,
                replay_app::schedule::Output::Black,
                false,
                |_| unreachable!(),
            );
        }
        preview.publish(at, 1, pair[1].on(Bus::Preview), false, |_| unreachable!());
        advance_desk(pair, 1);
    }

    fn assert_cue_edits(edits: &[(&str, Clip, CueTrace)]) {
        let first = Clip::freeze(10, 33, 67).unwrap();
        let full = CueTrace { id: 1, end: 20 };
        let selected = CueTrace { id: 2, end: 18 };
        assert_eq!(
            edits,
            [
                ("accepted_freeze", first, full),
                ("cancelled", first, full),
                (
                    "accepted_freeze",
                    Clip::freeze(12, 36, 64).unwrap(),
                    selected
                ),
                ("trimmed", Clip::freeze(12, 36, 4).unwrap(), selected),
                (
                    "accepted_quarter",
                    Clip {
                        start: 12,
                        end: 18,
                        at: 40,
                        speed: Speed::Quarter
                    },
                    selected
                ),
            ]
        );
    }

    #[test]
    fn release_on_other_camera_then_restore_does_not_revive_cue() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        request(&mut pair, "mark-range 10 20 100")?;
        request(
            &mut pair,
            &format!("@42 before 55 cue-preview {SOURCE} 10 20 100 50"),
        )?;
        assert!(Schedule::active_cue(&pair).is_some());
        for op in ["release", "hold"] {
            assert_eq!(
                request(&mut pair, &format!("{op} {SOURCE_B} 10 20 100"))?,
                "accepted"
            );
        }
        assert!(Schedule::active_cue(&pair).is_none());
        assert_eq!(pair[0].timeline(Bus::Preview).count(), 1);
        Ok(())
    }

    #[test]
    fn guarded_desk_edits_only_preview_and_rejects_an_expired_clear() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut schedules = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut schedules, 30);
        let cue = format!("@42 before 55 instant-feed preview {SOURCE_B} 10 --half");
        let receipt: serde_json::Value = serde_json::from_str(&request(&mut schedules, &cue)?)?;
        assert_eq!(
            receipt,
            serde_json::json!({
                "source":SOURCE_B,"start":10,"end":20,"at":33,"finish":53,"speed":"half"
            })
        );
        let mut queued: serde_json::Value =
            serde_json::from_str(&request(&mut schedules, "monitor")?)?;
        assert_eq!(
            queued["next_preview"]
                .as_object_mut()
                .unwrap()
                .remove("first_delivery"),
            Some(serde_json::json!("recorded"))
        );
        assert_eq!(
            queued["next_preview"]
                .as_object_mut()
                .unwrap()
                .remove("ready_grains"),
            Some(serde_json::json!(0))
        );
        assert_eq!(queued["next_preview"], receipt);
        assert!(queued["next_programme"].is_null());
        advance_desk(&mut schedules, 3);
        let active: serde_json::Value = serde_json::from_str(&request(&mut schedules, "monitor")?)?;
        assert!(active["next_preview"].is_null());
        assert_eq!(active["inspection"]["preview"]["insert"], receipt);
        assert_eq!(
            request(&mut schedules, "@42 before 33 clear-current preview 53")?,
            "command expired"
        );
        assert_eq!(schedules[1].timeline(Bus::Preview).count(), 1);
        let reroute = format!(
            "@42 before 53 return-cut preview {SOURCE} 53 if-revision {}",
            active["preview_revision"]
        );
        assert_eq!(
            request(&mut schedules, &reroute)?,
            "alternate return grain not available"
        );
        advance_desk(&mut schedules, 14);
        assert_eq!(request(&mut schedules, &reroute)?, "accepted");
        assert_eq!(
            request(&mut schedules, &reroute)?,
            "preview revision changed"
        );
        let cleared: serde_json::Value = serde_json::from_str(&request(
            &mut schedules,
            "@42 before 58 clear-current preview 53 if-revision 5",
        )?)?;
        assert_eq!(cleared, serde_json::json!({"at":47,"removed":1}));
        assert_eq!(schedules[1].timeline(Bus::Preview).count(), 0);
        let after: serde_json::Value = serde_json::from_str(&request(&mut schedules, "monitor")?)?;
        assert_eq!(
            after["preview_cut"],
            serde_json::json!({"at":53,"source":SOURCE})
        );
        assert!(after["programme_cut"].is_null());
        drop(request);
        assert_eq!(metrics.control.rejected, 3);
        Ok(())
    }

    #[test]
    fn feed_break_identifies_the_replacement_write_after_storage_wraps() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(16, 10).unwrap());
        advance_desk(&mut pair, 18);
        let view: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        let a = &view["inputs"][0];
        assert_eq!(a["feed_range"], serde_json::json!([2, 8]));
        assert_eq!(
            a["feed_break"],
            serde_json::json!({
                "source_tick":1,"delivery":"missing","capture_pending":false,"evicted_by":17
            })
        );
        Ok(())
    }

    #[test]
    fn queued_readiness_tracks_the_next_angle_even_for_the_same_source_tick() {
        let mut pair = [Schedule::dual(8), Schedule::dual(8)];
        for (camera, s) in pair.iter_mut().enumerate() {
            let write = s.storage.capture(0).unwrap();
            s.storage.complete(write.buffer, true);
            s.advance();
            let at = if camera == 0 { 5 } else { 3 };
            s.book_on(Bus::Preview, Clip::freeze(0, at, 2).unwrap())
                .unwrap();
        }
        let first = |pair: &[Schedule; 2]| {
            let q = queued(pair, Bus::Preview, pair[0].next()).unwrap();
            (q.shot.source, q.first_delivery)
        };
        assert_eq!(first(&pair), (SOURCE_B, "recorded"));
        let read = pair[1].storage.prefetch().unwrap();
        assert_eq!(first(&pair), (SOURCE_B, "reading"));
        pair[1].storage.complete(read.buffer, true);
        assert_eq!(first(&pair), (SOURCE_B, "ready"));
        assert_eq!(queued(&pair, Bus::Preview, 1).unwrap().ready_grains, 1);
        for s in &mut pair {
            s.advance();
            s.advance();
        }
        assert_eq!(first(&pair), (SOURCE, "recorded"));
        let read = pair[0].storage.prefetch().unwrap();
        pair[0].storage.complete(read.buffer, false);
        assert_eq!(first(&pair), (SOURCE, "failed"));
    }

    #[test]
    fn double_feed_commits_matching_ranges_or_neither_shot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        let cue = format!("@42 before 31 double-feed preview {SOURCE_B} {SOURCE} 10 --half");
        let at = 53;
        pair[0]
            .book_on(Bus::Preview, Clip::freeze(0, at, 2).unwrap())
            .unwrap();
        assert_eq!(request(&mut pair, &cue)?, "output overlap");
        let shots: serde_json::Value =
            serde_json::from_str(&request(&mut pair, "timeline preview")?)?;
        assert_eq!(shots.as_array().unwrap().len(), 1);
        assert_eq!(shots[0]["at"], at);
        assert_eq!(
            request(&mut pair, &format!("cancel preview {SOURCE} 53"))?,
            "accepted"
        );
        let booked: serde_json::Value = serde_json::from_str(&request(&mut pair, &cue)?)?;
        assert_eq!(
            booked,
            serde_json::json!([
                {"source":SOURCE_B,"start":10,"end":20,"at":33,"finish":53,"speed":"half"},
                {"source":SOURCE,"start":10,"end":20,"at":53,"finish":73,"speed":"half"}
            ])
        );
        assert_eq!(request(&mut pair, "timeline programme")?, "[]");
        advance_desk(&mut pair, 3);
        let view: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert_eq!(view["inspection"]["preview"]["return_point"]["at"], 73);
        Ok(())
    }

    #[test]
    fn freeze_feed_pins_only_the_last_elapsed_picture_through_disk_wrap() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(16, 10).unwrap());
        advance_desk(&mut pair, 30);
        for duration in [0, 65536] {
            assert!(
                parse_request(
                    format!("freeze-feed preview B {duration}").as_bytes(),
                    42,
                    30
                )
                .is_err()
            );
        }
        let cue = format!("@42 before 31 freeze-feed preview {SOURCE_B} 50");
        let booked: serde_json::Value = serde_json::from_str(&request(&mut pair, &cue)?)?;
        assert_eq!(
            booked,
            serde_json::json!({"source":SOURCE_B,"start":19,"end":20,"at":33,"finish":83,"speed":"freeze","duration":50})
        );
        advance_desk(&mut pair, 52);
        assert!(pair[1].storage.contains(19));
        assert!(!pair[1].storage.contains(20));
        assert!(!pair[0].storage.contains(19));
        assert_eq!(request(&mut pair, &cue)?, "command expired");
        advance_desk(&mut pair, 2);
        assert!(!pair[1].storage.contains(19));
        Ok(())
    }

    #[test]
    fn desk_recalls_only_shared_marks_and_booking_outlives_the_mark() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(64, 10).unwrap());
        advance_desk(&mut pair, 30);
        let first = Schedule::mark_feed(&mut pair, 10, 30).unwrap();
        let newer = Schedule::mark_range(
            &mut pair,
            Hold {
                start: 20,
                end: 23,
                until: 32,
            },
        )
        .unwrap();
        pair[0]
            .hold(Hold {
                start: 24,
                end: 26,
                until: 60,
            })
            .unwrap();
        let view: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert_eq!(view["latest_mark"], serde_json::json!([20, 23, 32]));
        let cue = format!("@42 before 32 recall preview {SOURCE_B} 20 23 32 --quarter");
        let booked: serde_json::Value = serde_json::from_str(&request(&mut pair, &cue)?)?;
        assert_eq!(
            booked,
            serde_json::json!({"source":SOURCE_B,"start":20,"end":23,"at":33,"finish":45,"speed":"quarter"})
        );
        advance_desk(&mut pair, 2);
        assert_eq!(request(&mut pair, &cue)?, "command expired");
        assert!(!Schedule::shared_marks(&pair).any(|h| h == newer));
        let view: serde_json::Value = serde_json::from_str(&request(&mut pair, "monitor")?)?;
        assert_eq!(
            view["latest_mark"],
            serde_json::json!([first.start, first.end, first.until])
        );
        let mut expected = booked;
        expected["first_delivery"] = "recorded".into();
        expected["ready_grains"] = 0.into();
        assert_eq!(view["next_preview"], expected);
        assert!(view["next_programme"].is_null());
        Ok(())
    }

    #[test]
    fn two_second_desk_cue_books_eight_seconds_on_preview() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut request = desk_client(dir.path(), &mut metrics)?;
        let mut pair = [0, 1].map(|_| Schedule::delayed(160, 10).unwrap());
        advance_desk(&mut pair, 110);
        let long = format!("@42 before 111 instant-feed preview {SOURCE} 100 --quarter");
        let receipt: serde_json::Value = serde_json::from_str(&request(&mut pair, &long)?)?;
        assert_eq!(
            receipt,
            serde_json::json!({
                "source":SOURCE,"start":0,"end":100,"at":113,"finish":513,"speed":"quarter"
            })
        );
        assert_eq!(pair[0].timeline(Bus::Programme).count(), 0);
        Ok(())
    }

    #[test]
    fn stale_clients_cannot_stop_or_clear_a_restarted_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = listen(dir.path())?;
        let name = format!("replay-epoch-{}", std::process::id());
        let client = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
        client.connect(dir.path().join("control"))?;
        client.set_nonblocking(true)?;
        let mut schedules = [Schedule::new(8)];
        let s = &mut schedules[0];
        let w = s.storage.capture(0).unwrap();
        s.storage.complete(w.buffer, true);
        let clip = Clip {
            start: 0,
            end: 1,
            at: 10,
            speed: Speed::Normal,
        };
        s.book(clip).unwrap();
        let mut metrics = crate::metrics::Metrics::default();
        for request in [
            "@41 stop",
            "@41 clear programme",
            "@42 timeline programme",
            "@42 stop",
        ] {
            client.send(request.as_bytes())?;
        }
        let status = Status {
            epoch: 42,
            ..Default::default()
        };
        assert!(service(
            &server,
            &mut schedules,
            &mut Switcher::new(0),
            &status,
            |_, _, _, _, _| panic!(),
            |_, _, _| panic!(),
            &mut metrics
        )?);
        assert_eq!(metrics.control.rejected, 2);
        assert_eq!(schedules[0].timeline(Bus::Programme).next(), Some(clip));
        let mut reply = [0; RESPONSE];
        for prefix in [STALE, STALE, "[{", "stopping"] {
            let n = client.recv(&mut reply)?;
            assert!(reply[..n].starts_with(prefix.as_bytes()));
        }
        for bad in [
            "@ stop",
            "@+42 stop",
            "@18446744073709551616 stop",
            "@42 @42 stop",
            "@42",
        ] {
            assert!(parse(bad.as_bytes()).is_err());
        }
        Ok(())
    }
    #[test]
    fn bad_or_abandoned_clients_spend_budget_without_blocking_the_next_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = listen(dir.path())?;
        let path = dir.path().join("control");
        let client = |suffix: &str| -> Result<UnixDatagram> {
            let name = format!("replay-test-{}-{suffix}", std::process::id());
            let sock = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
            sock.connect(&path)?;
            sock.set_nonblocking(true)?;
            Ok(sock)
        };
        let gone = client("gone")?;
        gone.send(b"status")?;
        drop(gone);
        let socket = client("live")?;
        let mut huge = [b' '; MAX + 64];
        huge[..4].copy_from_slice(b"stop");
        socket.send(&huge)?;
        socket.send(b"stop\xff")?;
        UnixDatagram::unbound()?.send_to(b"stop", &path)?;
        socket.send(b"stop")?;
        let mut metrics = crate::metrics::Metrics::default();
        let mut schedules = [Schedule::new(8)];
        let mut switch = Switcher::new(0);
        let mut turn = |metrics: &mut crate::metrics::Metrics| {
            service(
                &server,
                &mut schedules,
                &mut switch,
                &Status::default(),
                |_, _, _, _, _| panic!(),
                |_, _, _| panic!(),
                metrics,
            )
        };
        assert!(!turn(&mut metrics)?);
        assert_eq!(metrics.control.received, 4);
        assert_eq!(metrics.control.full_turns, 1);
        assert_eq!(metrics.control.rejected, 2);
        assert_eq!(metrics.control.ignored, 1);
        assert_eq!(metrics.control.unanswered, 1);
        assert!(turn(&mut metrics)?);
        assert_eq!(metrics.control.received, 5);
        let mut reply = [0; 64];
        for expected in ["command too large", "invalid UTF-8", "stopping"] {
            let len = socket.recv(&mut reply)?;
            assert_eq!(&reply[..len], expected.as_bytes());
        }
        Ok(())
    }
    #[test]
    fn sequence_freeze_resumes_motion_and_rejects_missing_tail_atomically() {
        let text = format!(
            "sequence preview 20 {SOURCE} 0 2 normal {SOURCE} 2 3 freeze:50 {SOURCE_B} 3 5 half"
        );
        let Command::Sequence(bus, shots, n) = parse(text.as_bytes()).unwrap() else {
            panic!()
        };
        assert_eq!(n, 3);
        assert_eq!(shots[1].1, Clip::freeze(2, 22, 50).unwrap());
        assert_eq!(shots[2].1.at, 72);
        let mut pair = [Schedule::dual(16), Schedule::dual(16)];
        for s in &mut pair {
            for source in 0..4 {
                let w = s.storage.capture(source).unwrap();
                s.storage.complete(w.buffer, true);
            }
        }
        assert!(Schedule::sequence(&mut pair, bus, &shots[..n]).is_err());
        let switcher = Switcher::new(0);
        assert_eq!(switcher.preview_revision(&pair), 1);
        for s in &mut pair {
            assert_eq!(s.timeline(bus).count(), 0);
            assert_eq!(s.storage.occupancy().protected, 0);
        }
        let w = pair[1].storage.capture(4).unwrap();
        pair[1].storage.complete(w.buffer, true);
        Schedule::sequence(&mut pair, bus, &shots[..n]).unwrap();
        assert_eq!(switcher.preview_revision(&pair), 5);
        let promoted: Vec<_> = Schedule::promote(&mut pair, 20, 76, 100).unwrap().collect();
        assert_eq!(switcher.preview_revision(&pair), 5);
        assert_eq!(promoted[1], (0, Clip::freeze(2, 102, 50).unwrap()));
        assert_eq!(promoted[2].1.finish(), Some(156));
        for invalid in [
            "2 4 freeze:50",
            "2 3 freeze:0",
            "2 3 freeze:65536",
            "2 3 freeze:",
            "2 3 freeze:5:0",
        ] {
            assert!(parse(text.replace("2 3 freeze:50", invalid).as_bytes()).is_err());
        }
    }

    #[test]
    fn mixed_sequence_advances_by_output_duration_and_never_truncates() {
        let text = format!("sequence preview 20 {SOURCE} 11 15 half {SOURCE_B} 2 3 normal");
        let Command::Sequence(bus, shots, n) = parse(text.as_bytes()).unwrap() else {
            panic!()
        };
        assert_eq!(
            (bus, n, shots[1].0, shots[1].1.at),
            (Bus::Preview, 2, 1, 28)
        );
        let shot = format!(" {SOURCE} 1 2 normal");
        for invalid in [
            format!("sequence preview 20{}", shot.repeat(SHOTS + 1)),
            format!("sequence programme {}{shot}", u64::MAX),
            format!("{text} {SOURCE} 1 3"),
            format!("{text} {SOURCE} 1 3 fast"),
        ] {
            assert!(parse(invalid.as_bytes()).is_err());
        }
    }
    #[test]
    fn marks_require_matching_expiry_and_follow_renewal_and_release() {
        let mut pair = [Schedule::dual(16), Schedule::dual(16)];
        let early = Hold {
            start: 2,
            end: 4,
            until: 20,
        };
        let late = Hold {
            start: 0,
            end: 2,
            until: 30,
        };
        for (i, s) in pair.iter_mut().enumerate() {
            for n in 0..4 {
                let w = s.storage.capture(n).unwrap();
                s.storage.complete(w.buffer, true);
            }
            s.hold(late).unwrap();
            s.hold(Hold {
                until: 40 + i as u64,
                ..early
            })
            .unwrap();
            s.hold(early).unwrap();
        }
        pair[0].book(Clip::freeze(0, 12, 4).unwrap()).unwrap();
        let snapshot = |schedules: &[Schedule]| {
            let mut response = [0; RESPONSE];
            let status = Status {
                epoch: 100,
                next: 5,
                ..Default::default()
            };
            serde_json::from_str::<serde_json::Value>(
                marks(schedules, &status, &mut response).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            snapshot(&pair),
            serde_json::json!({
                "epoch":100, "next":5, "cameras":2, "marks":[[2,4,20],[0,2,30]],
                "budgets":[
                    {"source":SOURCE,"free_holds":13,"additional_frames":8,"release_gain":[0,1]},
                    {"source":SOURCE_B,"free_holds":13,"additional_frames":8,"release_gain":[0,2]}
                ]
            })
        );
        Schedule::revise_mark(&mut pair, early, Some(50)).unwrap();
        assert_eq!(
            snapshot(&pair)["budgets"][0]["release_gain"],
            serde_json::json!([1, 0])
        );
        assert_eq!(
            snapshot(&pair)["marks"],
            serde_json::json!([[0, 2, 30], [2, 4, 50]])
        );
        Schedule::revise_mark(&mut pair, late, None).unwrap();
        let after = snapshot(&pair);
        assert_eq!(after["budgets"][0]["additional_frames"], 9);
        assert_eq!(after["budgets"][1]["additional_frames"], 10);
        assert_eq!(after["budgets"][1]["free_holds"], 14);
        assert_eq!(snapshot(&pair)["marks"], serde_json::json!([[2, 4, 50]]));
        assert_eq!(
            snapshot(&pair[..1])["marks"],
            serde_json::json!([[2, 4, 40], [2, 4, 50]])
        );
    }

    #[test]
    fn common_ranges_skip_writes_and_gaps_but_keep_pending_reads() {
        let mut pair = [Schedule::dual(16), Schedule::dual(16)];
        for (i, s) in pair.iter_mut().enumerate() {
            for n in 0..10 {
                if (i, n) == (0, 3) || (i, n) == (1, 6) {
                    continue;
                }
                let w = s.storage.capture(n).unwrap();
                s.storage.complete(w.buffer, true);
            }
        }
        pair[0]
            .book(Clip {
                start: 1,
                end: 3,
                at: 0,
                speed: Speed::Normal,
            })
            .unwrap();
        let reading = pair[0].storage.prefetch().unwrap();
        let writing = pair[0].storage.capture(10).unwrap();
        let other = pair[1].storage.capture(10).unwrap();
        pair[1].storage.complete(other.buffer, true);
        let status = Status {
            input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
            ..Default::default()
        };
        let mut response = [0; RESPONSE];
        assert!(common(&pair[..1], 0, &status, &mut response).is_err());
        let view = common(&pair, 1, &status, &mut response).unwrap();
        let data: serde_json::Value = serde_json::from_str(view).unwrap();
        assert_eq!(data["flows"], serde_json::json!([CAMERA, CAMERA_B]));
        assert_eq!(data["ranges"], serde_json::json!([[1, 3], [4, 6], [7, 10]]));
        assert_eq!(data["recorded_frames"], 7);
        assert_eq!(data["longest_range"], serde_json::json!([7, 10]));
        assert!(data["resume"].is_null());
        pair[0].storage.complete(writing.buffer, true);
        pair[0].storage.complete(reading.buffer, true);
        let view = common(&pair, 8, &status, &mut response).unwrap();
        let data: serde_json::Value = serde_json::from_str(view).unwrap();
        assert_eq!(data["ranges"], serde_json::json!([[8, 11]]));
        assert_eq!(data["recorded_frames"], 3);
        let empty = common(&pair, 11, &status, &mut response).unwrap();
        let data: serde_json::Value = serde_json::from_str(empty).unwrap();
        assert_eq!(data["range_count"], 0);
        assert_eq!(data["recorded_frames"], 0);
        assert!(data["latest_range"].is_null() && data["longest_range"].is_null());
    }

    #[test]
    fn feed_coverage_stops_at_elapsed_edge_and_never_skips_a_gap() {
        let mut pair = [0, 1].map(|_| Schedule::delayed(32, 6).unwrap().with_capture_lag(2));
        for tick in 0..16u64 {
            for (camera, s) in pair.iter_mut().enumerate() {
                s.advance();
                let Some(source) = tick.checked_sub(2) else {
                    continue;
                };
                let w = s.storage.capture(source).unwrap();
                s.storage.complete(
                    w.buffer,
                    (camera, source) != (1, 6) && (camera, source) != (0, 10),
                );
            }
        }
        let query = |pair: &[Schedule], camera: Option<usize>, start| {
            let status = Status {
                next: pair[0].next(),
                delay: 6,
                capture_lag: 2,
                input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
                ..Default::default()
            };
            let mut buf = [0; RESPONSE];
            let reply = match camera {
                Some(i) => available(pair, i, start, &status, &mut buf),
                None => common(pair, start, &status, &mut buf),
            }
            .unwrap();
            serde_json::from_str::<serde_json::Value>(reply).unwrap()["feed_range"].clone()
        };
        assert_eq!(query(&pair, Some(0), 0), serde_json::json!([0, 10]));
        assert_eq!(query(&pair, Some(1), 0), serde_json::json!([7, 10]));
        let check_monitor = |pair: &[Schedule]| {
            let mut response = [0; RESPONSE];
            let status = Status {
                next: pair[0].next(),
                input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
                ..Default::default()
            };
            let text = monitor(
                pair,
                &Switcher::new(6),
                &status,
                &Default::default(),
                &mut response,
            )
            .unwrap();
            let view: serde_json::Value = serde_json::from_str(text).unwrap();
            for camera in 0..2 {
                assert_eq!(
                    view["inputs"][camera]["feed_range"],
                    query(pair, Some(camera), 0)
                );
            }
            assert_eq!(view["inputs"][1]["feed_break"]["source_tick"], 6);
            assert_eq!(view["inputs"][1]["feed_break"]["delivery"], "missing");
        };
        check_monitor(&pair);
        assert_eq!(query(&pair, None, 0), serde_json::json!([7, 10]));
        assert_eq!(query(&pair, None, 8), serde_json::json!([8, 10]));
        assert!(query(&pair, None, 10).is_null());
        let h = Schedule::mark_feed(&mut pair, 3, 30).unwrap();
        assert_eq!((h.start, h.end), (7, 10));
        for s in &mut pair {
            s.advance();
        }
        assert!(query(&pair, None, 0).is_null());
        assert_eq!(query(&pair, Some(1), 0), serde_json::json!([7, 11]));
        check_monitor(&pair);
        assert!(Schedule::mark_feed(&mut pair, 1, 30).is_err());
    }

    #[test]
    fn coverage_summary_finds_longest_run_beyond_the_first_page() {
        let mut rows = [[0; 2]; PAGE];
        let sparse = (0..PAGE as u64).map(|n| 2 * n..2 * n + 1);
        let result = page(
            sparse.chain([300..310, 400..410, 500..502]),
            Some(405),
            &mut rows,
        );
        assert_eq!(result.feed_range, Some([400, 405]));
        assert_eq!(result.resume, Some(300));
        assert_eq!(result.longest_range, Some([400, 410]));
        assert_eq!(result.latest_range, Some([500, 502]));
        assert_eq!(result.recorded_frames, PAGE as u64 + 22);
    }

    #[test]
    fn availability_pages_cover_all_sparse_ranges_without_truncation() {
        let mut s = Schedule::new(MAX_FRAMES);
        for i in (0..=PAGE).rev() {
            let write = s.storage.capture(u64::MAX - 1 - 2 * i as u64).unwrap();
            s.storage.complete(write.buffer, true);
        }
        let schedules = [s];
        let mut response = [0; RESPONSE];
        let status = Status {
            input_flows: [Some(FlowId::parse(CAMERA).unwrap()), None],
            epoch: u64::MAX,
            next: u64::MAX,
            ..Status::default()
        };
        let page = available(&schedules, 0, 0, &status, &mut response).unwrap();
        let data: serde_json::Value = serde_json::from_str(page).unwrap();
        assert_eq!(data["ranges"].as_array().unwrap().len(), PAGE);
        assert_eq!(data["resume"], u64::MAX - 1);
        assert_eq!(data["range_count"], PAGE + 1);
        assert_eq!(data["recorded_frames"], PAGE + 1);
        assert_eq!(
            data["latest_range"],
            serde_json::json!([u64::MAX - 1, u64::MAX])
        );
        assert_eq!(data["longest_range"], data["latest_range"]);
        let page = available(&schedules, 0, u64::MAX - 1, &status, &mut response).unwrap();
        let data: serde_json::Value = serde_json::from_str(page).unwrap();
        assert_eq!(data["range_count"], 1);
        assert_eq!(
            data["ranges"],
            serde_json::json!([[u64::MAX - 1, u64::MAX]])
        );
        assert!(data["resume"].is_null());
    }
    #[test]
    fn freeze_reports_duration_and_rejects_unclockable_end() {
        let text = format!("freeze preview {SOURCE_B} 0 12 65535");
        let Command::Play(Bus::Preview, 1, clip) = parse(text.as_bytes()).unwrap() else {
            panic!()
        };
        let row = serde_json::to_value(entry(1, clip)).unwrap();
        assert_eq!(row["speed"], "freeze");
        assert_eq!(row["duration"], 65535);
        assert_eq!(clip.finish(), Some(65547));
        assert!(parse_request(text.as_bytes(), replay_mxl::MAX_CLOCK_INDEX - 65545, 0).is_err());
    }

    #[test]
    fn largest_timeline_fits_one_response() {
        let mut pair = [Schedule::dual(8), Schedule::dual(8)];
        for (camera, s) in pair.iter_mut().enumerate() {
            let write = s.storage.capture(u64::MAX - 1).unwrap();
            s.storage.complete(write.buffer, true);
            for i in 0..MAX_CLIPS {
                // Maximum-width timestamps and the optional duration field.
                let at = u64::MAX - (i * 2 + camera + 1) as u64 * 65535;
                s.book(Clip::freeze(u64::MAX - 1, at, 65535).unwrap())
                    .unwrap();
            }
        }
        let mut response = [0; RESPONSE];
        let first = pair[1].timeline(Bus::Programme).next().unwrap();
        assert_eq!(
            Schedule::block_finish(&pair, Bus::Programme, first),
            u64::MAX
        );
        let text = timeline(&pair, Bus::Programme, &mut response).unwrap();
        let rows: Vec<serde_json::Value> = serde_json::from_str(text).unwrap();
        assert_eq!(rows.len(), MAX_CLIPS * 2);
        assert!(
            rows.windows(2)
                .all(|r| r[0]["at"].as_u64() < r[1]["at"].as_u64())
        );
        assert_eq!(rows[0]["source"], SOURCE_B);
        assert_eq!(rows.last().unwrap()["finish"], u64::MAX);
        assert!(rows.windows(2).all(|r| r[0]["finish"] == r[1]["at"]));
    }
    #[test]
    fn hostile_commands() {
        let valid = format!("play {SOURCE} 12 40 300");
        assert_eq!(
            parse(valid.as_bytes()),
            Ok(Command::Play(
                Bus::Programme,
                0,
                Clip {
                    start: 12,
                    end: 40,
                    at: 300,
                    speed: Speed::Normal,
                }
            ))
        );
        assert!(matches!(
            parse(format!("{valid} --half").as_bytes()),
            Ok(Command::Play(
                Bus::Programme,
                0,
                Clip {
                    speed: Speed::Half,
                    ..
                }
            ))
        ));
        for suffix in [" extra", "\0", "\nstop", "0000000000000000000000000"] {
            assert!(parse(format!("{valid}{suffix}").as_bytes()).is_err());
        }
        assert!(parse(&[b' '; MAX + 1]).is_err());
        assert!(parse(b"stop\xff").is_err());
    }

    #[test]
    fn dual_status_fits_with_full_gap_histories() {
        use crate::metrics::{Gap, InputHealth};
        let mut health = InputHealth::default();
        for tick in 0..20 {
            health.gap(
                tick,
                if tick % 2 == 0 {
                    Gap::Input
                } else {
                    Gap::WriteBuffer
                },
            );
        }
        let status = Status {
            direct_io: replay_engine::ring::Alignment {
                source: replay_engine::ring::AlignmentSource::Statx,
                memory: 4096,
                offset: 512,
            }
            .into(),
            input_health: [Some(health); 2],
            input_grades: [replay_mxl::Grade::from_definition(&serde_json::json!({
                "parents": [CAMERA], "tags": { (replay_mxl::CLF_TAG): ["\"".repeat(256)],
                    (replay_mxl::PROFILE_TAG): [replay_processing::clf::PROFILE65],(replay_mxl::CLIPPING_TAG):["ebur103Clip"] }
            })); 2],
            input_history: [Some(10), Some(6)],
            input_sources: [SOURCE, SOURCE_B].map(|id| Some(FlowId::parse(id).unwrap())),
            maximum_lag: Some(4),
            capture_lag: 3,
            delay: 6,
            input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
            cameras: 2,
            next: 20,
            ..Default::default()
        };
        let mut response = [0; RESPONSE];
        let text = json(&mut response, &status).unwrap();
        let view: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(view["input_history"], serde_json::json!([10, 6]));
        assert_eq!(view["input_grades"][1]["process_list"], "\"".repeat(256));
        assert_eq!(view["maximum_lag"], 4);
        assert_eq!(
            view["direct_io"],
            serde_json::json!({
                "source":"statx", "memory_alignment_bytes":4096, "offset_alignment_bytes":512
            })
        );
        for camera in [0, 1] {
            let input = &view["input_health"][camera];
            assert_eq!(input["recent_gaps"][7]["start"], 12);
            assert_eq!(input["omitted_gap_runs"], 12);
        }
    }

    fn lagged_preview_with_gaps() -> ([Schedule; 2], Status) {
        use crate::metrics::{Gap, InputHealth};
        let mut pair = [0, 1].map(|_| Schedule::delayed(32, 6).unwrap().with_capture_lag(3));
        let mut health = [InputHealth::default(); 2];
        for tick in 0..10u64 {
            for (camera, s) in pair.iter_mut().enumerate() {
                s.advance();
                let Some(n) = tick.checked_sub(3) else {
                    continue;
                };
                let h = &mut health[camera];
                if n == 4 {
                    h.gap(n, [Gap::Disk, Gap::Input][camera]);
                } else {
                    let w = s.storage.capture(n).unwrap();
                    h.queue(n);
                    s.storage.complete(w.buffer, true);
                    h.record(n);
                }
            }
        }
        pair[0]
            .book_on(Bus::Preview, Clip::freeze(2, 10, 4).unwrap())
            .unwrap();
        let status = Status {
            next: 10,
            epoch: 100,
            capture_lag: 3,
            input_health: health.map(Some),
            input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
            ..Default::default()
        };
        (pair, status)
    }

    fn missed_outputs() -> [crate::metrics::OutputHealth; 2] {
        let mut outputs = [crate::metrics::OutputHealth::default(); 2];
        let cause = |_| {
            (
                crate::metrics::MissReason::NotRecorded,
                Some(crate::metrics::Gap::WriteBuffer),
            )
        };
        for (camera, output) in outputs.iter_mut().enumerate() {
            for tick in 0..10 {
                let missing = replay_app::schedule::Output::Miss { source: tick };
                output.publish(tick, camera, missing, true, cause);
                output.origin(tick < 9);
            }
        }
        outputs
    }

    #[test]
    fn dual_monitor_fits_with_two_active_replays_queued_shots_cuts_and_escaped_grades() {
        let (mut pair, mut status) = lagged_preview_with_gaps();
        status.input_grades = [replay_mxl::Grade::from_definition(&serde_json::json!({
            "parents": [CAMERA], "tags": { (replay_mxl::CLF_TAG): ["\"".repeat(256)],
                (replay_mxl::PROFILE_TAG): [replay_processing::clf::PROFILE65],(replay_mxl::CLIPPING_TAG):["ebur103Clip"] }
        })); 2];
        pair[1]
            .book_on(Bus::Programme, Clip::freeze(1, 10, 4).unwrap())
            .unwrap();
        let mut switcher = Switcher::new(6);
        for (camera, bus) in [Bus::Programme, Bus::Preview].into_iter().enumerate() {
            pair[camera]
                .book_on(bus, Clip::freeze(3, 14, 8).unwrap())
                .unwrap();
            switcher.cut(bus, Cut { camera, at: 22 }, 10).unwrap();
        }
        let mut metrics = crate::metrics::Metrics::default();
        metrics.outputs = missed_outputs();
        status.misses = 20;
        status.late_outputs = 20;
        status.publication_offset = 2;
        let mut response = [0; RESPONSE];
        let text = monitor(&pair, &switcher, &status, &metrics, &mut response).unwrap();
        let view: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(
            view["ingest"],
            serde_json::json!({"publication_offset":2,"capture_lag":3})
        );
        for name in ["programme", "preview"] {
            assert_eq!(view[format!("{name}_output")]["last_return"]["tick"], 9);
            assert_eq!(view[format!("{name}_output")]["consecutive_misses"], 10);
            assert_eq!(view["inspection"][name]["return_point"]["at"], 22);
            assert_eq!(view[format!("next_{name}")]["at"], 14);
            assert_eq!(view[format!("{name}_cut")]["at"], 22);
        }
        // Retain the active shots, both queues, cuts and worst-case grades,
        // now with a parked booking and shared mark in the same datagram.
        pair[1].cancel(Bus::Preview, 14).unwrap();
        pair[0].trim(Bus::Preview, 10, 13).unwrap();
        let mark = Hold {
            start: 2,
            end: 4,
            until: u64::MAX,
        };
        for i in 0..MAX_HOLDS {
            let until = u64::MAX - i as u64;
            Schedule::mark_range(&mut pair, Hold { until, ..mark }).unwrap();
        }
        Schedule::cue_preview(&mut pair, 1, mark, 9, u64::MAX).unwrap();
        let text = monitor(&pair, &switcher, &status, &metrics, &mut response).unwrap();
        // Reserve enough room for a full-width revision as well.
        assert!(text.len() + 19 <= RESPONSE);
        let short = text.len() - 1;
        let mut view: serde_json::Value = serde_json::from_str(text).unwrap();
        assert!(view["preview_revision"].is_u64());
        assert_eq!(view["shared_marks"].as_array().unwrap().len(), MAX_HOLDS);
        for input in view["inputs"].as_array().unwrap() {
            assert_eq!(input["holds_full_until"], u64::MAX - (MAX_HOLDS as u64 - 1));
        }
        assert_eq!(view["preview_cue"]["finish"], 22);
        assert_eq!(view["next_preview"]["at"], 13);
        view.as_object_mut().unwrap().remove("shared_marks");
        check_monitor_fallback(&pair, &switcher, &status, metrics, short, view);
    }

    fn check_monitor_fallback(
        pair: &[Schedule],
        switcher: &Switcher,
        status: &Status,
        mut metrics: crate::metrics::Metrics,
        short: usize,
        view: serde_json::Value,
    ) {
        let mut response = [0; RESPONSE];
        metrics.start(0, true);
        let normal = monitor(pair, switcher, status, &metrics, &mut response).unwrap();
        let normal: serde_json::Value = serde_json::from_str(normal).unwrap();
        assert_eq!(normal["io_timing"]["writes"]["pending"], 1);
        let full = monitor(pair, switcher, status, &metrics, &mut response[..=short]).unwrap();
        let full: serde_json::Value = serde_json::from_str(full).unwrap();
        assert!(full.get("io_timing").is_none());
        assert_eq!(full["shared_marks"].as_array().unwrap().len(), MAX_HOLDS);
        let reduced = monitor(pair, switcher, status, &metrics, &mut response[..short]).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(reduced).unwrap(),
            view
        );
    }

    #[test]
    fn blocked_read_reports_only_completed_buffer_expiries() {
        use crate::metrics::MissReason;
        use replay_engine::residency::{READS, Requirement, Window};
        let mut s = Schedule::dual(32);
        let plan: Vec<_> = (0..=READS as u64)
            .map(|source| {
                let w = s.storage.capture(source).unwrap();
                s.storage.complete(w.buffer, true);
                Requirement {
                    source,
                    window: Window {
                        earliest: 0,
                        deadline: Some(source),
                        expiry: source + 10,
                    },
                }
            })
            .collect();
        s.storage.replace(&plan).unwrap();
        let waiting_source = READS as u64;
        assert_eq!(
            MissReason::diagnose(&s.storage, waiting_source, false),
            MissReason::NotDispatched
        );
        let reads = std::array::from_fn::<_, READS, _>(|_| s.storage.prefetch().unwrap());
        let pressure = |s: &Schedule| {
            serde_json::to_value(Pressure::snapshot(s, 0, &Status::default())).unwrap()
        };
        let pending = pressure(&s);
        assert_eq!(pending["read_queue"]["due_or_overdue"], 0);
        assert_eq!(
            MissReason::diagnose(&s.storage, waiting_source, false),
            MissReason::ReadPoolFull
        );
        assert_eq!(
            MissReason::diagnose(&s.storage, 0, false),
            MissReason::ReadPending
        );
        assert_eq!(
            MissReason::diagnose(&s.storage, 99, false),
            MissReason::NotRecorded
        );
        assert_eq!(pending["blocked_read"]["source_tick"], READS);
        assert!(pending.get("next_read_release").is_none());
        s.storage.complete(reads[2].buffer, false);
        assert_eq!(
            MissReason::diagnose(&s.storage, 2, true),
            MissReason::Withheld
        );
        assert_eq!(
            MissReason::diagnose(&s.storage, 2, false),
            MissReason::ReadFailed
        );
        s.storage.complete(reads[3].buffer, true);
        let waiting = pressure(&s);
        assert_eq!(waiting["blocked_read"], pending["blocked_read"]);
        assert_eq!(waiting["next_read_release"], serde_json::json!([12, 1]));
    }

    #[test]
    fn monitor_connects_the_next_picture_to_its_storage_without_dispatching_reads() {
        let (pair, mut status) = lagged_preview_with_gaps();
        status.capture_gaps = 2;
        status.input_grades[1] = replay_mxl::Grade::from_definition(&serde_json::json!({
            "id": CAMERA_B, "parents": [CAMERA],
            "tags": { (replay_mxl::CLF_TAG): ["urn:uuid:0c7f59a3-d106-4c83-9912-d9771b5d92cb"],
                (replay_mxl::PROFILE_TAG): [replay_processing::clf::PROFILE],(replay_mxl::CLIPPING_TAG):["sdiClip"] }
        }));
        let before = pair.each_ref().map(|s| s.storage.occupancy());
        let mut response = [0; RESPONSE];
        use replay_app::schedule::Output;
        let mut outputs = [crate::metrics::OutputHealth::default(); 2];
        for tick in 0..10 {
            for (camera, output) in outputs.iter_mut().enumerate() {
                let picture = match tick {
                    0..6 => Output::Black,
                    9 if camera == 1 => Output::Miss { source: 3 },
                    _ => Output::Frame {
                        source: tick - 6,
                        buffer: 4,
                    },
                };
                output.publish(tick, camera, picture, false, |_| {
                    (crate::metrics::MissReason::ReadPending, None)
                });
            }
        }
        status.misses = 1;
        let mut metrics = crate::metrics::Metrics::default();
        metrics.outputs = outputs;
        let text = monitor(&pair, &Switcher::new(6), &status, &metrics, &mut response).unwrap();
        let view: serde_json::Value = serde_json::from_str(text).unwrap();
        let example: serde_json::Value =
            serde_json::from_str(include_str!("../../desk/monitor-example.json")).unwrap();
        assert_eq!(view, example, "desk snapshot no longer matches monitor");
        assert_eq!(view["inspection"]["tick"], 10);
        assert_eq!(view["inspection"]["preview"]["flow"], CAMERA);
        assert_eq!(view["inputs"][0]["flow"], CAMERA);
        assert_eq!(view["inputs"][1]["flow"], CAMERA_B);
        assert_eq!(
            view["inputs"][0]["capture"],
            serde_json::json!({
                "recorded":6,"newest_recorded":6,"gaps":1,"consecutive_gaps":0,
                "gap_runs":1,"longest_gap":1,"last_gap_range":[4,5],"longest_gap_range":[4,5],
                "last_run":{"start":4,"end":5,"cause":"disk"}
            })
        );
        assert_eq!(view["inputs"][1]["capture"]["last_run"]["cause"], "input");
        assert_eq!(
            view["inputs"][0]["pressure"]["protected"],
            before[0].protected
        );
        assert_eq!(before, pair.each_ref().map(|s| s.storage.occupancy()));
    }

    #[test]
    fn inspection_distinguishes_lagged_capture_from_known_gaps_beneath_replay() {
        let (pair, status) = lagged_preview_with_gaps();
        let query = |tick| {
            let mut response = [0; RESPONSE];
            let text =
                inspect(&pair, &Switcher::new(6), &status, Some(tick), &mut response).unwrap();
            serde_json::from_str::<serde_json::Value>(text).unwrap()
        };
        let gap = query(10);
        assert_eq!(gap["programme"]["capture_pending"], false);
        assert_eq!(gap["programme"]["capture_gap"], "disk");
        assert_eq!(gap["preview"]["underlying"]["capture_gap"], "input");
        let returning = &gap["preview"]["return_point"]["feed"];
        assert_eq!(returning["source_tick"], 8);
        assert_eq!(returning["capture_pending"], true);
        assert!(returning.get("capture_gap").is_none());
        assert!(gap["preview"].get("capture_gap").is_none());
        assert!(query(12)["programme"].get("capture_pending").is_none());
        let future = query(13);
        assert_eq!(future["programme"]["capture_pending"], true);
        assert_eq!(future["preview"]["underlying"]["capture_pending"], true);
        assert!(future["programme"].get("capture_gap").is_none());
    }

    #[test]
    fn preview_return_gap_has_a_recorded_alternate_even_when_buses_match() {
        use crate::metrics::Gap;
        let (mut pair, mut status) = lagged_preview_with_gaps();
        // The delayed feed returns on a known hole on B, not on the
        // camera supplying the still. Compare with inspecting that tick.
        let mut switcher = Switcher::new(6);
        switcher
            .cut(Bus::Programme, Cut { camera: 1, at: 14 }, 10)
            .unwrap();
        for (n, cause) in [(7, Gap::Input), (8, Gap::Disk)] {
            for s in &mut pair {
                s.advance();
            }
            status.input_health[1].as_mut().unwrap().gap(n, cause);
            let w = pair[0].storage.capture(n).unwrap();
            pair[0].storage.complete(w.buffer, true);
        }
        status.next = 12;
        let query = |tick| {
            let mut response = [0; RESPONSE];
            let text = inspect(&pair, &switcher, &status, Some(tick), &mut response).unwrap();
            serde_json::from_str::<serde_json::Value>(text).unwrap()
        };
        let now = query(12);
        assert_eq!(query(14)["programme"]["source"], SOURCE_B);
        let feed = &now["preview"]["return_point"]["feed"];
        assert_eq!(feed["source"], SOURCE_B);
        assert_eq!(feed["capture_pending"], false);
        assert_eq!(feed["capture_gap"], "disk");
        assert_eq!(feed["grain"], query(14)["preview"]["grain"]);
        let alternate = &now["preview"]["return_point"]["alternate"];
        assert_eq!(alternate["source"], SOURCE);
        assert_eq!(alternate["grain"], feed["grain"]);
        assert_eq!(alternate["delivery"], "recorded");
        assert!(alternate.get("capture_gap").is_none());
    }

    #[test]
    fn return_cut_preview_tracks_actual_admission_without_consuming_queue_slots() {
        let (mut pair, mut status) = lagged_preview_with_gaps();
        let bus = Bus::Preview;
        let mut switcher = Switcher::new(6);
        let check =
            |s: &Switcher, schedules: &[Schedule], status: &Status, expected: Option<&str>| {
                let mut response = [0; RESPONSE];
                let text = inspect(schedules, s, status, None, &mut response).unwrap();
                let view: serde_json::Value = serde_json::from_str(text).unwrap();
                let point = &view["preview"]["return_point"];
                assert_eq!(
                    point.get("cut_blocked_by"),
                    Some(&serde_json::json!(expected))
                );
            };
        check(
            &switcher,
            &pair,
            &status,
            Some("alternate return grain not available"),
        );
        for n in 7..=8 {
            for s in &mut pair {
                s.advance();
                let w = s.storage.capture(n).unwrap();
                s.storage.complete(w.buffer, true);
            }
            status.next += 1;
        }
        check(&switcher, &pair, &status, None);
        assert_eq!(switcher.cuts(bus).count(), 0);
        let cut = Cut { camera: 0, at: 14 };
        switcher.return_cut(&pair, bus, cut).unwrap();
        check(
            &switcher,
            &pair,
            &status,
            Some("another cut occupies that tick"),
        );
        switcher.revise(bus, cut, None, status.next).unwrap();
        for i in 0..MAX_CLIPS {
            switcher
                .cut(
                    bus,
                    Cut {
                        camera: 1,
                        at: 20 + i as u64,
                    },
                    status.next,
                )
                .unwrap();
        }
        let before = switcher.cuts(bus).collect::<Vec<_>>();
        check(&switcher, &pair, &status, Some("cut queue full"));
        assert_eq!(switcher.return_cut(&pair, bus, cut), Err("cut queue full"));
        assert!(switcher.cuts(bus).eq(before));
    }

    #[test]
    fn guarded_return_requires_current_block_and_available_alternate() {
        let (mut pair, _) = lagged_preview_with_gaps();
        let mut switcher = Switcher::new(6);
        let bus = Bus::Preview;
        let cut = Cut { camera: 0, at: 14 };
        let request = format!("return-cut preview {SOURCE} 14");
        let apply = |s: &mut Switcher, pair: &[Schedule]| {
            route(
                parse_request(request.as_bytes(), 100, pair[0].next()).unwrap(),
                s,
                pair,
            )
        };
        assert_eq!(
            apply(&mut switcher, &pair),
            Err("alternate return grain not available")
        );
        for n in 7..=8 {
            for s in &mut pair {
                s.advance();
            }
            let w = pair[0].storage.capture(n).unwrap();
            assert!(apply(&mut switcher, &pair).is_err());
            pair[0].storage.complete(w.buffer, true);
        }
        assert!(switcher.return_cut(&pair, Bus::Programme, cut).is_err());
        assert!(
            switcher
                .return_cut(&pair, bus, Cut { at: 13, ..cut })
                .is_err()
        );
        assert!(
            switcher
                .return_cut(&pair, bus, Cut { camera: 1, ..cut })
                .is_err()
        );
        assert!(switcher.cuts(bus).next().is_none());
        switcher.cut(bus, Cut { camera: 1, at: 18 }, 12).unwrap();
        assert_eq!(apply(&mut switcher, &pair), Ok("accepted"));
        assert_eq!(
            apply(&mut switcher, &pair),
            Err("another cut occupies that tick")
        );
        assert!(switcher.decision(&pair, bus, 13).unwrap().insert.is_some());
        assert_eq!(switcher.underlying(bus, 14).unwrap().camera, 0);
        assert_eq!(switcher.underlying(bus, 18).unwrap().camera, 1);
        assert!(switcher.cuts(Bus::Programme).next().is_none());
    }

    #[test]
    fn return_point_follows_adjacent_inserts_and_includes_cut_at_first_gap() {
        let mut pair = [0, 1].map(|_| Schedule::delayed(32, 6).unwrap());
        for s in &mut pair {
            let write = s.storage.capture(0).unwrap();
            s.storage.complete(write.buffer, true);
        }
        for (camera, at) in [(0, 10), (1, 15), (0, 20), (0, 26)] {
            pair[camera].book(Clip::freeze(0, at, 5).unwrap()).unwrap();
        }
        let mut switcher = Switcher::new(6);
        switcher.take_at(25, 0).unwrap();
        let status = Status {
            epoch: 100,
            input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
            ..Default::default()
        };
        for tick in [12, 15, 24, 25] {
            let mut response = [0; RESPONSE];
            let text = inspect(&pair, &switcher, &status, Some(tick), &mut response).unwrap();
            let view: serde_json::Value = serde_json::from_str(text).unwrap();
            let programme = &view["programme"];
            if tick == 25 {
                assert!(programme.get("return_point").is_none());
                assert!(programme.get("next_split").is_none());
                assert_eq!(programme["source"], SOURCE_B);
            } else {
                assert_eq!(programme["next_split"], if tick == 15 { 16 } else { tick });
                assert_eq!(programme["underlying"]["source"], SOURCE);
                assert_eq!(
                    programme["return_point"],
                    serde_json::json!({
                        "at":25, "remaining_ticks":25-tick, "output_grain":125, "source":SOURCE_B,
                        "cut_blocked_by":"no current replay",
                        "feed":{"source":SOURCE_B,"flow":CAMERA_B,"source_tick":19,"grain":119,
                            "delivery":"missing","capture_pending":true},
                        "alternate":{"source":SOURCE,"flow":CAMERA,"source_tick":19,"grain":119,
                            "delivery":"missing","capture_pending":true}
                    })
                );
            }
        }
    }

    #[test]
    fn inspection_distinguishes_hidden_black_from_no_insert() {
        let mut schedules = [Schedule::new(16)];
        let w = schedules[0].storage.capture(0).unwrap();
        schedules[0].storage.complete(w.buffer, true);
        schedules[0].advance();
        schedules[0].book(Clip::freeze(0, 1, 3).unwrap()).unwrap();
        let status = Status {
            epoch: 100,
            next: 1,
            input_flows: [Some(FlowId::parse(CAMERA).unwrap()), None],
            ..Default::default()
        };
        let mut response = [0; RESPONSE];
        let switcher = Switcher::new(0);
        let text = inspect(&schedules, &switcher, &status, None, &mut response).unwrap();
        let view: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(view["programme"]["grain"], 100);
        assert_eq!(
            view["programme"]["return_point"],
            serde_json::json!({
                "at":4, "remaining_ticks":3, "output_grain":104, "source":null
            })
        );
        assert_eq!(
            view["programme"].get("underlying"),
            Some(&serde_json::Value::Null)
        );
        assert!(view.get("preview").is_none());
        let text = inspect(&schedules, &switcher, &status, Some(4), &mut response).unwrap();
        let view: serde_json::Value = serde_json::from_str(text).unwrap();
        assert!(view["programme"].is_null());
    }

    #[test]
    fn inspection_observes_inserts_over_pending_cuts_without_consuming_them() {
        let mut pair = [0, 1].map(|_| Schedule::delayed(32, 6).unwrap());
        for tick in 0..10 {
            for s in &mut pair {
                s.advance();
                let w = s.storage.capture(tick).unwrap();
                s.storage.complete(w.buffer, true);
            }
        }
        let mut switcher = Switcher::new(6);
        let cut = Cut { camera: 1, at: 13 };
        switcher.cut(Bus::Programme, cut, 10).unwrap();
        pair[0]
            .book(Clip {
                at: 12,
                start: 2,
                end: 4,
                speed: Speed::Half,
            })
            .unwrap();
        let status = Status {
            next: 10,
            epoch: 100,
            input_flows: [CAMERA, CAMERA_B].map(|id| Some(FlowId::parse(id).unwrap())),
            ..Default::default()
        };
        let query = |at| {
            let mut response = [0; RESPONSE];
            inspect(&pair, &switcher, &status, at, &mut response)
                .map(|text| serde_json::from_str::<serde_json::Value>(text).unwrap())
        };
        assert!(query(Some(9)).is_err());
        assert!(query(Some(u64::MAX - 100)).is_err());
        assert!(query(Some(u64::MAX)).is_err());
        let after = query(Some(16)).unwrap();
        assert_eq!(after["programme"]["source"], SOURCE_B);
        assert_eq!(after["programme"]["grain"], 110);
        assert!(after["programme"]["insert"].is_null());
        assert!(after["programme"].get("underlying").is_none());
        let before = query(Some(12)).unwrap();
        assert_eq!(before["programme"]["next_split"], 14);
        assert_eq!(query(Some(13)).unwrap()["programme"]["next_split"], 14);
        assert_eq!(query(Some(14)).unwrap()["programme"]["next_split"], 14);
        assert_eq!(before["programme"]["underlying"]["source"], SOURCE);
        assert_eq!(before["programme"]["underlying"]["grain"], 106);
        let during = query(Some(15)).unwrap();
        assert_eq!(
            during["programme"].get("next_split"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(during["epoch"], 100);
        assert_eq!(during["programme"]["insert"]["finish"], 16);
        assert_eq!(during["programme"]["source"], SOURCE);
        assert_eq!(during["programme"]["grain"], 103);
        assert_eq!(during["programme"]["insert"]["speed"], "half");
        let hidden = &during["programme"]["underlying"];
        assert_eq!(hidden["source"], SOURCE_B);
        assert_eq!(hidden["flow"], CAMERA_B);
        assert_eq!(hidden["source_tick"], 9);
        assert_eq!(hidden["grain"], 109);
        assert_eq!(hidden["delivery"], during["preview"]["delivery"]);
        assert!(during["preview"].get("underlying").is_none());
        assert_eq!(during["preview"]["grain"], 109);
        assert_eq!(query(None).unwrap()["programme"]["grain"], 104);
        assert_eq!(switcher.cuts(Bus::Programme).collect::<Vec<_>>(), [cut]);
        assert_eq!(switcher.selected(Bus::Programme), 0);
    }

    #[test]
    fn route_snapshot_covers_both_full_queues_and_preserves_single_bus_fields() {
        let status = Status {
            epoch: 42,
            next: 15,
            ..Default::default()
        };
        let mut response = [0; RESPONSE];
        assert!(routes(&Switcher::new(0), None, &status, &mut response).is_err());
        let mut switcher = Switcher::new(6);
        for i in 0..MAX_CLIPS {
            switcher.take_at(15 + i as u64, status.next).unwrap();
        }
        let query = |bus| {
            let mut bytes = [0; RESPONSE];
            let reply = routes(&switcher, bus, &status, &mut bytes).unwrap();
            serde_json::from_str::<serde_json::Value>(reply).unwrap()
        };
        let both = query(None);
        assert_eq!(both["epoch"], 42);
        assert_eq!(both["next"], 15);
        assert_eq!(both["delay"], 6);
        for (bus, name, selected, incoming) in [
            (Bus::Programme, "programme", SOURCE, SOURCE_B),
            (Bus::Preview, "preview", SOURCE_B, SOURCE),
        ] {
            let single = query(Some(bus));
            assert_eq!(single["epoch"], both["epoch"]);
            assert_eq!(single["selected"], selected);
            assert_eq!(both[name]["selected"], selected);
            assert_eq!(single["pending"], both[name]["pending"]);
            assert_eq!(single["pending"].as_array().unwrap().len(), MAX_CLIPS);
            assert_eq!(single["pending"][0]["source"], incoming);
            assert_eq!(single["pending"][1]["source"], selected);
        }
    }

    #[test]
    fn resume_next_uses_current_freeze_and_validates_the_inspected_continuation() {
        let mut schedules = [Schedule::new(16)];
        let bus = Bus::Programme;
        for n in 0..4 {
            let w = schedules[0].storage.capture(n).unwrap();
            schedules[0].storage.complete(w.buffer, true);
        }
        let still = Clip::freeze(0, 2, 10).unwrap();
        let suffix = Clip {
            start: 1,
            end: 4,
            at: 12,
            speed: Speed::Half,
        };
        Schedule::sequence(&mut schedules, bus, &[(0, still), (0, suffix)]).unwrap();
        let resume = |s: &mut [Schedule], old| {
            let text = format!("resume programme {SOURCE} 2 {old} next");
            let Command::Timing(bus, camera, at, SplitAt::Exact(cut), edit) =
                parse(text.as_bytes()).unwrap()
            else {
                panic!()
            };
            edit.apply(s, bus, camera, at, cut, 100)
        };
        assert!(resume(&mut schedules, 12).is_err());
        for _ in 0..6 {
            schedules[0].advance();
        }
        let status = Status {
            next: 6,
            epoch: 100,
            input_flows: [Some(FlowId::parse(CAMERA).unwrap()), None],
            ..Default::default()
        };
        let mut response = [0; RESPONSE];
        let view = inspect(&schedules, &Switcher::new(0), &status, None, &mut response).unwrap();
        let data: serde_json::Value = serde_json::from_str(view).unwrap();
        let continuation = &data["programme"]["continuation"];
        assert_eq!(continuation["at"], 12);
        assert_eq!(continuation["speed"], "half");
        assert!(resume(&mut schedules, 11).is_err());
        assert!(schedules[0].timeline(bus).eq([still, suffix]));
        let (left, right, _) = resume(&mut schedules, 12).unwrap();
        assert_eq!(left.finish(), Some(6));
        assert_eq!(right, Clip { at: 6, ..suffix });
        assert!(resume(&mut schedules, 12).is_err());
    }

    #[test]
    fn next_split_resolves_at_dispatch_and_never_moves_to_a_different_shot() {
        let mut pair = [Schedule::dual(16), Schedule::dual(16)];
        for s in &mut pair {
            for source in 0..3 {
                let w = s.storage.capture(source).unwrap();
                s.storage.complete(w.buffer, true);
            }
        }
        let bus = Bus::Programme;
        pair[0]
            .book(Clip {
                start: 0,
                end: 3,
                at: 1,
                speed: Speed::Quarter,
            })
            .unwrap();
        let angle = || parse(format!("angle programme {SOURCE} 1 next").as_bytes()).unwrap();
        let apply = |pair: &mut [Schedule; 2], cmd| {
            apply_edit(cmd, pair, &mut |_, _, _, _| {}, &mut |_, _, _| {})
        };
        let pending = angle();
        assert!(apply(&mut pair, angle()).is_err());
        for s in &mut pair {
            for _ in 0..6 {
                s.advance();
            }
        }
        apply(&mut pair, pending).unwrap();
        assert_eq!(pair[0].timeline(bus).next().unwrap().finish(), Some(9));
        assert_eq!(pair[1].timeline(bus).next().unwrap().at, 9);
        assert!(apply(&mut pair, angle()).is_err());
        for op in ["pause", "speed"] {
            let arg = if op == "pause" { "8" } else { "half" };
            let text = format!("{op} programme {SOURCE} 1 next {arg}");
            assert!(matches!(
                parse(text.as_bytes()),
                Ok(Command::Timing(_, _, _, SplitAt::Next, _))
            ));
        }
        for text in [
            format!("trim programme {SOURCE} 1 next"),
            format!("resume programme {SOURCE} 1 next 6"),
        ] {
            assert!(parse(text.as_bytes()).is_err());
        }
    }

    #[test]
    fn mutate_every_control_verb_and_reject_appended_commands() {
        for command in [
            "stop",
            "status",
            "metrics",
            "inspect 20",
            "clear preview",
            "clear-current preview 42",
            "take",
            "take 15",
            "mark 3 20",
            "mark-feed 3 20",
            "mark-range 1 4 40",
            "trim-mark 1 4 40 2 3",
            "marks",
            "renew 1 4 20 40",
            "unmark 1 4 40",
            "promote 1 20 60",
            "timeline preview",
            "routes programme",
            "routes",
            "roll programme 12 16",
            "play A 12 40 300",
            "preview B 4 6 12 --half",
            "instant programme B 8 --quarter",
            "instant-feed preview A 4 --half",
            "recall preview B 1 4 40 --half",
            "sequence preview 1 A 0 2 normal B 2 6 quarter",
            "replace programme A B 1 5 300 --half",
            "hold A 1 2 3",
            "release B 4 7 9",
            "holds A",
            "available B 1",
            "common 12",
            "cut programme B 1",
            "return-cut programme B 1",
            "uncut preview A 4",
            "move-cut programme A 4 6",
            "untake B A 4",
            "move-take B A 4 6",
            "trim programme B 1 4",
            "angle programme B 1 4",
            "speed programme B 1 4 quarter",
            "pause programme B 1 4 50",
            "resume programme B 4 54 30",
            "extend-pause programme B 4 54 64",
            "freeze preview B 4 80 50",
            "cancel preview A 5",
        ] {
            let text = command.replace('A', SOURCE).replace('B', SOURCE_B);
            let parsed = parse(text.as_bytes()).unwrap();
            assert_eq!(
                parse(format!("@42 {text}").as_bytes()).as_ref(),
                Ok(&parsed)
            );
            assert_eq!(parse(format!("@43 {text}").as_bytes()), Err(STALE));
            for suffix in [" stop", "\0", "\nstatus", " extra"] {
                assert!(parse(format!("{text}{suffix}").as_bytes()).is_err());
            }
            check_byte_mutations(text.into_bytes(), &parsed);
        }
    }

    fn check_byte_mutations(mut bytes: Vec<u8>, parsed: &Command) {
        for i in 0..bytes.len() {
            let original = bytes[i];
            for b in 0..=255 {
                bytes[i] = b;
                let result = parse(&bytes);
                if b == original {
                    assert_eq!(result.as_ref().unwrap(), parsed)
                }
                if b == 0 || b >= 128 {
                    assert!(result.is_err())
                }
            }
            bytes[i] = original;
        }
    }
}
