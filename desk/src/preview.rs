//! Preview-only controls. Each action is bound to the displayed session
//! and has an exclusive expiry on the server's 50 Hz timeline.
use super::{Desk, Endpoint, MINT, MUTED, Snapshot};
use gpui::{Context, div, prelude::*, rgb};
use serde::Deserialize;
mod marks;
mod transport;
mod uncertain;
pub(super) use transport::Parked;
use transport::Transport;
use uncertain::Uncertain;

const VALID_TICKS: u64 = 25;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Playback {
    Half,
    Quarter,
    Freeze(u64),
}

impl Playback {
    fn ticks(self, range: Range) -> Option<u64> {
        match self {
            Self::Half => range.frames()?.checked_mul(2),
            Self::Quarter => range.frames()?.checked_mul(4),
            Self::Freeze(n) if range == Range::Feed(1) && (1..=65535).contains(&n) => Some(n),
            Self::Freeze(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Range {
    Feed(u64),
    Mark([u64; 3]),
}

impl Range {
    fn frames(self) -> Option<u64> {
        match self {
            Self::Feed(n) => Some(n),
            Self::Mark([start, end, ..]) => end.checked_sub(start),
        }
        .filter(|&n| n > 0)
    }
}
pub(super) const LENGTHS: [(u64, &str); 4] =
    [(10, "0.2 s"), (25, "0.5 s"), (50, "1 s"), (100, "2 s")];

#[derive(Clone, Copy)]
struct Guard {
    // Keep receipt labels tied to the displayed mapping, even if the
    // picture channel is interrupted while the request is in flight.
    camera: &'static str,
    revision: Option<u64>,
    tick: u64,
    expiry: u64,
    lead: u64,
    delay: u64,
}

impl Guard {
    fn revalidate(&mut self, latest: Self) -> bool {
        self.expiry = self.expiry.min(latest.expiry);
        latest.tick >= self.tick
            && latest.tick < self.expiry
            && self.lead == latest.lead
            && self.delay == latest.delay
            && self.camera == latest.camera
            && self.revision == latest.revision
    }

    fn for_action(s: &Snapshot, action: &Action) -> Option<Self> {
        let tick = s.inspection.tick;
        let mut expiry = tick.checked_add(VALID_TICKS)?;
        let lead = s.instant_lead?;
        let mut revision = None;
        if let Action::Transport(t) = action {
            expiry = expiry.min(t.deadline(s)?);
        } else if let Action::Clear { end } | Action::ReturnCut { end, .. } = action {
            revision = Some(s.preview_revision?);
            expiry = expiry.min(*end);
            if matches!(action, Action::Clear { .. }) {
                // A scheduled cut taking effect doesn't change the edit
                // revision. End must still target the displayed feed.
                if let Some(cut) = &s.preview_cut {
                    expiry = expiry.min(cut.at);
                }
                if tick < s.delay {
                    expiry = expiry.min(s.delay);
                }
            }
        } else {
            if let Action::Cue {
                range: Range::Mark([_, _, until]),
                ..
            } = action
            {
                expiry = expiry.min(*until);
            }
            let length = action.running_ticks()?;
            let span = lead.checked_add(length)?;
            tick.checked_add(span)?;
            if let Some(next) = &s.next_preview {
                // Finishing exactly on the next shot's start is legal.
                expiry = expiry.min(next.at.checked_sub(span)?.checked_add(1)?);
            }
        }
        if action
            .sources()
            .iter()
            .any(|source| s.camera(source) == "?")
        {
            return None;
        }
        (tick < expiry).then_some(Self {
            camera: action.sources().first().map_or("", |id| s.camera(id)),
            revision,
            tick,
            expiry,
            lead,
            delay: s.delay,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Transport(Transport),
    Double {
        sources: [String; 2],
        frames: u64,
        quarter: bool,
    },
    Cue {
        source: String,
        playback: Playback,
        range: Range,
    },
    Clear {
        end: u64,
    },
    ReturnCut {
        end: u64,
        source: String,
    },
}

impl Action {
    fn running_ticks(&self) -> Option<u64> {
        match self {
            Self::Transport(t) => t.running_ticks(),
            Self::Cue {
                range, playback, ..
            } => playback.ticks(*range),
            Self::Double {
                frames, quarter, ..
            } => frames.checked_mul(if *quarter { 8 } else { 4 }),
            Self::ReturnCut { .. } | Self::Clear { .. } => None,
        }
    }
    fn selected_length(&self) -> Option<u64> {
        match self {
            Self::Double { frames, .. } => Some(*frames),
            Self::Cue {
                playback: Playback::Freeze(n),
                ..
            } => Some(*n),
            Self::Cue {
                range: Range::Feed(n),
                ..
            } => Some(*n),
            _ => None,
        }
    }

    fn alternate(s: &Snapshot) -> Option<Self> {
        let point = s.inspection.preview.as_ref()?.return_point.as_ref()?;
        let alt = point.alternate.as_ref()?;
        let feed = point.feed.as_ref()?;
        if point.cut_blocked_by.is_some()
            || point.output_grain.is_none()
            || point.source.as_deref() != Some(&feed.source)
            || feed.source == alt.source
            || s.camera(&alt.source) == "?"
            || s.camera(&feed.source) == "?"
            || feed.source_tick != alt.source_tick
            || point.at.checked_sub(s.delay) != Some(alt.source_tick)
            || !matches!(alt.delivery.as_str(), "recorded" | "reading" | "ready")
        {
            return None;
        }
        Some(Self::ReturnCut {
            end: point.at,
            source: alt.source.clone(),
        })
    }

    fn available(&self, snapshot: &Snapshot) -> bool {
        if let Self::Transport(t) = self {
            return t.available(snapshot);
        }
        if snapshot.preview_cue.is_some() {
            return false;
        }
        let returning = snapshot
            .inspection
            .preview
            .as_ref()
            .and_then(|p| p.return_point.as_ref())
            .map(|r| r.at);
        match self {
            Self::Transport(_) => false,
            Self::Double {
                sources, frames, ..
            } => {
                returning.is_none()
                    && sources[0] != sources[1]
                    && sources.iter().all(|source| {
                        snapshot
                            .inputs
                            .iter()
                            .flatten()
                            .any(|input| input.source == *source && input.cue_frames() >= *frames)
                    })
            }
            Self::Cue { source, range, .. } => {
                returning.is_none()
                    && snapshot.inputs.iter().flatten().any(|input| {
                        input.source == *source
                            && match range {
                                Range::Feed(frames) => input.cue_frames() >= *frames,
                                Range::Mark(mark) => {
                                    snapshot.latest_mark == Some(*mark)
                                        && snapshot.inspection.tick < mark[2]
                                }
                            }
                    })
            }
            Self::Clear { end } => returning == Some(*end),
            Self::ReturnCut { .. } => Self::alternate(snapshot).as_ref() == Some(self),
        }
    }

    fn sources(&self) -> &[String] {
        match self {
            Self::Double { sources, .. } => sources,
            Self::Cue { source, .. } | Self::ReturnCut { source, .. } => {
                std::slice::from_ref(source)
            }
            Self::Clear { .. } => &[],
            Self::Transport(Transport::Park { source, .. }) => std::slice::from_ref(source),
            Self::Transport(Transport::Play { cue, .. } | Transport::Cancel(cue)) => {
                std::slice::from_ref(&cue.source)
            }
            Self::Transport(Transport::Mark(_)) => &[],
        }
    }

    fn command(&self, epoch: u64, guard: Guard) -> Option<String> {
        let Guard { tick, expiry, .. } = guard;
        if self.sources().iter().any(|source| {
            source.len() != 36 || !source.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        }) {
            return None;
        }
        let body = match self {
            Self::Transport(t) => t.body(),
            Self::Double {
                sources: [a, b],
                frames,
                quarter,
            } => {
                let speed = if *quarter { "--quarter" } else { "--half" };
                format!("double-feed preview {a} {b} {frames} {speed}")
            }
            Self::Cue {
                source,
                playback: Playback::Freeze(n),
                range: Range::Feed(1),
            } => format!("freeze-feed preview {source} {n}"),
            Self::Cue {
                source,
                playback,
                range,
            } => {
                let speed = match playback {
                    Playback::Half => "--half",
                    Playback::Quarter => "--quarter",
                    Playback::Freeze(_) => return None,
                };
                match range {
                    Range::Feed(frames) => {
                        format!("instant-feed preview {source} {frames} {speed}")
                    }
                    Range::Mark([start, end, until]) => {
                        format!("recall preview {source} {start} {end} {until} {speed}")
                    }
                }
            }
            Self::Clear { end } if *end > tick => format!(
                "clear-current preview {end} if-revision {}",
                guard.revision?
            ),
            Self::ReturnCut { end, source } if *end > tick => {
                format!(
                    "return-cut preview {source} {end} if-revision {}",
                    guard.revision?
                )
            }
            _ => return None,
        };
        Some(format!("@{epoch} before {expiry} {body}"))
    }

    fn receipt(&self, reply: &[u8], guard: Guard) -> Option<String> {
        #[derive(Deserialize)]
        struct Booking {
            source: String,
            start: u64,
            end: u64,
            at: u64,
            finish: u64,
            speed: String,
            duration: Option<u64>,
        }
        #[derive(Deserialize)]
        struct Removal {
            at: u64,
            removed: usize,
        }
        let valid = guard.tick..guard.expiry;
        let camera = guard.camera;
        match self {
            Self::Transport(t) => t.receipt(reply, guard),
            Self::Double {
                sources,
                frames,
                quarter,
            } => {
                let [a, b]: [Booking; 2] = serde_json::from_slice(reply).ok()?;
                let accepted = a.at.checked_sub(guard.lead)?;
                let (name, scale) = if *quarter {
                    ("quarter", 4)
                } else {
                    ("half", 2)
                };
                let duration = frames.checked_mul(scale)?;
                (valid.contains(&accepted)
                    && accepted.checked_sub(guard.delay) == Some(a.end)
                    && a.end.checked_sub(a.start) == Some(*frames)
                    && a.finish == b.at
                    && [&a, &b].into_iter().zip(sources).all(|(shot, source)| {
                        shot.source == *source
                            && shot.start == a.start
                            && shot.end == a.end
                            && shot.speed == name
                            && shot.duration.is_none()
                            && shot.finish.checked_sub(shot.at) == Some(duration)
                    }))
                .then(|| {
                    let order = if camera == "A" { "A → B" } else { "B → A" };
                    let rate = if *quarter { "¼×" } else { "½×" };
                    format!(
                        "Booked {order} · {rate} · {} at {} → {} → {}",
                        crate::operator::pictures(a.start, a.end),
                        a.at,
                        b.at,
                        b.finish
                    )
                })
            }
            Self::ReturnCut { end, .. } => (reply == b"accepted")
                .then(|| format!("Preview feed cut to {camera} booked at {end}")),
            Self::Cue {
                source,
                playback,
                range,
            } => {
                let frames = range.frames()?;
                let b: Booking = serde_json::from_slice(reply).ok()?;
                let (speed, duration) = match playback {
                    Playback::Half => ("half", None),
                    Playback::Quarter => ("quarter", None),
                    Playback::Freeze(n) => ("freeze", Some(*n)),
                };
                let accepted = b.at.checked_sub(guard.lead)?;
                (b.source == *source
                    && valid.contains(&accepted)
                    && match range {
                        Range::Feed(_) => accepted.checked_sub(guard.delay) == Some(b.end),
                        Range::Mark([start, end, until]) => {
                            accepted < *until && b.start == *start && b.end == *end
                        }
                    }
                    && b.speed == speed
                    && b.duration == duration
                    && b.end.checked_sub(b.start) == Some(frames)
                    && b.finish.checked_sub(b.at) == Some(playback.ticks(*range)?))
                .then(|| {
                    let rate = match playback {
                        Playback::Half => "½×",
                        Playback::Quarter => "¼×",
                        Playback::Freeze(_) => "Still",
                    };
                    format!(
                        "Booked {camera} · {rate} · {} at {} → {}",
                        crate::operator::pictures(b.start, b.end),
                        b.at,
                        b.finish
                    )
                })
            }
            Self::Clear { end } => {
                let r: Removal = serde_json::from_slice(reply).ok()?;
                (valid.contains(&r.at) && r.at < *end && r.removed > 0)
                    .then(|| format!("Cleared {} preview shots at {}", r.removed, r.at))
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Mode {
    Park,
    #[default]
    Replay,
    Double,
    Freeze,
    Recall,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Mode,
    Duration,
    Speed,
    Marks([u64; 3]),
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Recipe {
    mode: Mode,
    duration: usize,
    quarter: bool,
}

impl Recipe {
    fn review_duration(self, [start, end]: [u64; 2]) -> Option<String> {
        let rate = if self.quarter { "¼×" } else { "½×" };
        let frames = end.checked_sub(start)?;
        let ticks = frames.checked_mul(if self.quarter { 4 } else { 2 })?;
        Some(format!("{} at {rate}", crate::operator::seconds(ticks)))
    }

    fn frames(self) -> u64 {
        LENGTHS[self.duration].0
    }

    fn mark_shortfall(self, s: &Snapshot) -> Option<String> {
        if let Some(reason) = s.hold_shortfall() {
            return Some(format!("M unavailable · {reason}"));
        }
        let (camera, available) = s
            .inputs
            .iter()
            .enumerate()
            .filter_map(|(i, input)| Some((i, input.as_ref()?.cue_frames())))
            .min_by_key(|&(_, frames)| frames)?;
        (available < self.frames()).then(|| {
            format!(
                "M unavailable · {} {available}/{} frames",
                ["A", "B"][camera],
                self.frames()
            )
        })
    }
    fn title(self) -> &'static str {
        match self.mode {
            Mode::Park => "Cue mark",
            Mode::Replay => "Replay",
            Mode::Double => "Two angles",
            Mode::Freeze => "Freeze",
            Mode::Recall => "Latest mark",
        }
    }
    fn blocked(self, s: &Snapshot, first: usize) -> String {
        if matches!(self.mode, Mode::Recall | Mode::Park) {
            return "expired or busy".into();
        }
        let required = if self.mode == Mode::Freeze {
            1
        } else {
            self.frames()
        };
        for (i, input) in s.inputs.iter().enumerate() {
            if i != first && self.mode != Mode::Double {
                continue;
            }
            let Some(input) = input else {
                return "unavailable".into();
            };
            if input.feed_frames() < required {
                return format!("{}/{required} recorded", input.feed_frames());
            }
            if input.cue_frames() < required {
                return format!("{}/{required} fit disk budget", input.cue_frames());
            }
        }
        "busy".into()
    }
    fn action(self, s: &Snapshot, first: usize) -> Option<Action> {
        let source = s.inputs.get(first)?.as_ref()?.source.clone();
        let frames = self.frames();
        let playback = if self.quarter {
            Playback::Quarter
        } else {
            Playback::Half
        };
        Some(match self.mode {
            Mode::Park => Action::Transport(Transport::Park {
                source,
                mark: s.latest_mark?,
                selection: None,
                ticks: s.cue_limit?.min(1500),
            }),
            Mode::Replay => Action::Cue {
                source,
                range: Range::Feed(frames),
                playback,
            },
            Mode::Double => Action::Double {
                sources: [source, s.inputs[1 - first].as_ref()?.source.clone()],
                frames,
                quarter: self.quarter,
            },
            Mode::Freeze => Action::Cue {
                source,
                range: Range::Feed(1),
                playback: Playback::Freeze(frames),
            },
            Mode::Recall => Action::Cue {
                source,
                range: Range::Mark(s.latest_mark?),
                playback,
            },
        })
    }
}

pub struct Controls {
    spot: Option<crate::spot::Spot>,
    other_spots: std::collections::VecDeque<crate::spot::Spot>,
    path: Endpoint,
    pub generation: u64,
    pub pending: bool,
    refresh: bool,
    uncertain: Option<Uncertain>,
    link: Link,
    probe_generation: u64,
    // Local navigation retires old listeners without discarding pictures
    // in flight or restarting the independent Preview probe.
    pub(super) interaction: u64,
    missing_preview: bool,
    rendered: Vec<(&'static str, Action, Guard)>,
    mark_page: Option<marks::Page>,
    message: String,
    epoch: Option<u64>,
    recipe: Recipe,
    // A successful Mark must never silently turn into a different desk's mark.
    pinned: Option<[u64; 3]>,
    // Only a confirmed park can promote a draft trim to a reusable range.
    confirmed_trim: Option<[u64; 2]>,
    menu: Option<Field>,
}

#[derive(Debug, PartialEq)]
enum Link {
    Local,
    Probing,
    Connected(u64),
    Lost(String),
}

impl Snapshot {
    pub(super) fn hold_shortfall(&self) -> Option<String> {
        // Each camera frees its first slot independently. A new shared
        // hold needs a slot on both, so the later expiry is limiting.
        let (camera, until) = self
            .inputs
            .iter()
            .enumerate()
            .filter_map(|(i, input)| Some((i, input.as_ref()?.holds_full_until?)))
            .max_by_key(|&(_, until)| until)?;
        let label = if self
            .inputs
            .iter()
            .all(|i| i.as_ref().and_then(|i| i.holds_full_until) == Some(until))
        {
            "A/B"
        } else {
            ["A", "B"][camera]
        };
        Some(format!(
            "{label} holds full · expiry in {}",
            crate::operator::seconds(until.saturating_sub(self.inspection.tick))
        ))
    }

    // Keep a whole-second request stable across successive monitor samples.
    // Even at the last admissible tick its still must clear the next booking.
    fn park_ticks(&self, until: u64) -> Option<u64> {
        let limit = self.cue_limit?.min(1500);
        let Some(next) = self.next_preview.as_ref().filter(|q| q.at < until) else {
            return Some(limit);
        };
        let latest_start = self
            .inspection
            .tick
            .checked_add(VALID_TICKS - 1)?
            .checked_add(self.instant_lead?)?;
        let room = next.at.saturating_sub(latest_start);
        Some(if room >= limit { limit } else { room / 50 * 50 })
    }

    pub(super) fn mark_lengths(&self) -> Vec<u64> {
        if self.preview_occupied() || self.instant_lead.is_none() {
            return Vec::new();
        }
        LENGTHS
            .iter()
            .filter_map(|&(frames, _)| Transport::mark(self, frames).map(|_| frames))
            .collect()
    }

    fn end_label(&self) -> &'static str {
        let Some(feed) = self
            .inspection
            .preview
            .as_ref()
            .and_then(|p| p.underlying.as_ref())
        else {
            return if self.inspection.tick < self.delay {
                "End → black"
            } else {
                "End · End replay"
            };
        };
        let gap = feed.capture_gap.is_some() || feed.delivery == "failed";
        match (self.camera(&feed.source), gap) {
            ("A", false) => "End → delayed A",
            ("B", false) => "End → delayed B",
            ("A", true) => "End → A · feed gap",
            ("B", true) => "End → B · feed gap",
            _ => "End · End replay",
        }
    }

    fn preview_proxy_missing(&self) -> bool {
        self.preview_output
            .as_ref()
            .is_some_and(|r| r.proxy_missing)
    }

    pub(super) fn preview_occupied(&self) -> bool {
        self.preview_cue.is_some()
            || self
                .inspection
                .preview
                .as_ref()
                .is_some_and(|p| p.return_point.is_some())
    }
}

impl Controls {
    fn retire_actions(&mut self) {
        self.interaction += 1;
        self.rendered.clear();
        self.mark_page = None;
    }

    pub(super) fn close_menu(&mut self) {
        self.menu = None;
        self.retire_actions();
    }
    pub fn new(path: Endpoint) -> Self {
        Self {
            spot: None,
            other_spots: Default::default(),
            link: if path.remote.is_some() {
                Link::Probing
            } else {
                Link::Local
            },
            uncertain: None,
            probe_generation: 0,
            interaction: 0,
            missing_preview: false,
            rendered: Vec::with_capacity(6),
            mark_page: None,
            refresh: false,
            path,
            generation: 0,
            pending: false,
            message: String::new(),
            epoch: None,
            recipe: Recipe::default(),
            pinned: None,
            confirmed_trim: None,
            menu: None,
        }
    }

    pub fn observe(&mut self, snapshot: Option<&Snapshot>) {
        if let Some(s) = snapshot {
            self.refresh = false;
            if self.epoch.is_some_and(|epoch| epoch != s.inspection.epoch) {
                self.invalidate_link();
                self.uncertain = None;
                self.message = "Session changed".into();
                self.spot = None;
                self.other_spots.clear();
                self.recipe = Recipe::default();
                self.pinned = None;
                self.confirmed_trim = None;
                self.menu = None;
            }
            self.epoch = Some(s.inspection.epoch);
            if self
                .spot
                .iter()
                .chain(&self.other_spots)
                .any(|spot| !spot.matches(s))
            {
                self.spot = None;
                self.other_spots.clear();
                self.retire_actions();
                if !self.pending && self.uncertain.is_none() {
                    self.message = "Camera identities changed · moment dismissed".into();
                }
            } else {
                for spot in &mut self.other_spots {
                    spot.observe(s);
                }
                if let Some(spot) = &mut self.spot
                    && spot.observe(s)
                {
                    self.retire_actions();
                }
            }
            // The metadata link can stay healthy across a proxy gap. Do not
            // revive a pre-gap Roll or acknowledgement on the next image.
            if s.preview_proxy_missing() != self.missing_preview {
                self.missing_preview = s.preview_proxy_missing();
                self.retire_actions();
            }
            if s.preview_occupied() && self.menu.is_some() {
                self.close_menu();
            }
        } else {
            if matches!(self.menu, Some(Field::Marks(_)))
                && !self.pending
                && self.uncertain.is_none()
            {
                self.message =
                    "Monitor interrupted · mark browser closed · check selection before cueing"
                        .into();
            }
            self.refresh |= self.uncertain.is_some();
            self.invalidate_link();
        }
    }

    fn invalidate_link(&mut self) {
        self.close_menu();
        self.probe_generation += 1;
        if self.path.remote.is_some() {
            self.link = Link::Probing;
        }
    }

    fn probe(&self) -> Option<(u64, u64)> {
        if self.pending || self.linked() {
            return None;
        }
        Some((self.probe_generation, self.epoch?))
    }

    fn complete_probe(&mut self, probe: (u64, u64), result: anyhow::Result<u64>) {
        if self.probe() != Some(probe) {
            return;
        }
        self.link = match result {
            Ok(epoch) if epoch == probe.1 => Link::Connected(epoch),
            Ok(_) => Link::Lost("Session changed".into()),
            Err(e) => Link::Lost(format!("{e:#}")),
        };
    }

    /// Bind keys to the same sampled action as a click. A newer report can
    /// veto the command, but cannot retarget it before the next render.
    pub(super) fn bind_keys(&mut self, s: Option<&Snapshot>) {
        self.rendered.clear();
        self.mark_page = s.and_then(|s| self.page(s));
        if let Some(s) = s {
            for key in ["m", "p", "a", "b", "end", "space", "escape"] {
                if let Some((action, guard)) = self.shortcut(key, s) {
                    self.rendered.push((key, action, guard));
                }
            }
        }
    }

    fn linked(&self) -> bool {
        matches!(self.link, Link::Local)
            || matches!(self.link,Link::Connected(epoch) if self.epoch==Some(epoch))
    }

    fn enabled(&self) -> bool {
        self.linked() && !self.pending && !self.refresh && self.uncertain.is_none()
    }

    fn mark_changed(&self, s: &Snapshot) -> bool {
        self.recipe.mode == Mode::Park && self.pinned.is_some_and(|mark| !s.has_mark(mark))
    }

    pub(super) fn pinned_mark(&self, s: &Snapshot) -> Option<[u64; 3]> {
        self.pinned
            .filter(|mark| self.recipe.mode == Mode::Park && s.has_mark(*mark))
    }

    pub(super) fn review_mark(&self, s: &Snapshot) -> Option<[u64; 3]> {
        if self.recipe.mode != Mode::Park
            || self.mark_changed(s)
            || self.menu.is_some()
            || s.preview_occupied()
        {
            return None;
        }
        self.pinned.or(s.latest_mark)
    }

    pub(super) fn displayed_mark(&self, s: &Snapshot) -> Option<[u64; 3]> {
        let mark = self.review_mark(s)?;
        // A peer may have replaced Latest since the last render. An M
        // binding alone says nothing about which range was displayed.
        (self.enabled()
            && self.rendered.iter().any(|(_, action, _)| {
                matches!(action, Action::Transport(Transport::Park { mark: shown, selection, .. })
                if *shown == mark && *selection == self.trim(s))
            }))
        .then_some(mark)
    }

    // Only inspect a published still for the exact pinned selection. A
    // newer peer cue must not inherit a comparison opened for another ID.
    pub(super) fn parked_review(&self, s: &Snapshot) -> Option<([u64; 3], u64)> {
        let cue = s.preview_cue.as_ref()?;
        let mark = self.pinned_mark(s)?;
        let [a, b] = self.trim(s).unwrap_or([mark[0], mark[1]]);
        (self.enabled() && cue.mark() == [a, b, mark[2]] && cue.waiting(s).is_none())
            .then_some((mark, cue.id()))
    }

    pub(super) fn displayed_park(&self, s: &Snapshot) -> Option<([u64; 3], u64)> {
        let park = self.parked_review(s)?;
        self.rendered
            .iter()
            .any(|(_, action, _)| {
                matches!(action, Action::Transport(Transport::Cancel(shown))
                if Some(shown) == s.preview_cue.as_ref())
            })
            .then_some(park)
    }

    pub(super) fn begin_review(&mut self, mark: [u64; 3]) {
        // Keep a peer's newly created mark from displacing the draft.
        // This pin belongs to the desk; it does not extend the shared hold.
        self.pinned = Some(mark);
        self.close_menu();
    }

    pub(super) fn trim(&self, s: &Snapshot) -> Option<[u64; 2]> {
        self.pinned_mark(s)?;
        self.confirmed_trim
    }

    fn reset_trim(&mut self, s: &Snapshot) -> bool {
        if self.displayed_mark(s).is_none() || self.trim(s).is_none() {
            return false;
        }
        self.retire_actions();
        self.confirmed_trim = None;
        self.message = "Full mark selected".into();
        true
    }

    pub(super) fn review_label(&self, range: [u64; 2]) -> String {
        let keys = match (self.has_key("a"), self.has_key("b")) {
            (true, true) => "A / B · Cue selection",
            (true, false) => "A · Cue selection",
            (false, true) => "B · Cue selection",
            (false, false) => "Cue unavailable",
        };
        let mut label = match self.recipe.review_duration(range) {
            Some(run) => format!("{keys}   ·   {run}"),
            None => keys.into(),
        };
        if let Some(limit) = self.park_hint() {
            label.push_str(&format!(" · {limit}"));
        }
        label
    }

    fn park_hint(&self) -> Option<String> {
        self.rendered
            .iter()
            .find_map(|(_, action, _)| match action {
                Action::Transport(Transport::Park { ticks, .. }) if *ticks < 1500 => {
                    Some(format!("Hold ≤ {}", crate::operator::seconds(*ticks)))
                }
                _ => None,
            })
    }

    fn has_key(&self, key: &str) -> bool {
        self.rendered.iter().any(|(k, _, _)| *k == key)
    }

    pub(super) fn review_cue(
        &self,
        key: &str,
        epoch: u64,
        review: &crate::samples::Review,
        cx: &Context<Desk>,
    ) -> Option<impl IntoElement> {
        let (_, action, guard) = self.rendered.iter().find(|(k, _, _)| *k == key)?.clone();
        let Action::Transport(Transport::Park { mark, .. }) = &action else {
            return None;
        };
        let shown = *mark;
        let tick = review.tick();
        let range = review.selection();
        let ticket = self.interaction;
        let label = if key == "a" { "Cue A" } else { "Cue B" };
        Some(
            div()
                // Cancel a press if a jog or local trim replaces the
                // displayed target before release.
                .id(gpui::SharedString::from(format!(
                    "cue-{key}-{ticket}-{tick}"
                )))
                .px_3()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .bg(rgb(0x26444b))
                .text_color(rgb(super::MINT))
                .hover(|el| el.bg(rgb(0x34606a)))
                .child(label)
                .on_click(cx.listener(move |desk, event: &gpui::ClickEvent, _, cx| {
                    if event.click_count() == 1
                        && desk
                            .controls
                            .as_ref()
                            .is_some_and(|c| c.interaction == ticket)
                        && desk.reviewing.as_ref().is_some_and(|r| {
                            r.mark == shown
                                && r.tick() == tick
                                && r.selection() == range
                                && r.can_cue()
                        })
                    {
                        desk.preview(action.clone(), epoch, guard, cx);
                    }
                })),
        )
    }

    fn compare_link(
        &self,
        s: &Snapshot,
        mark: [u64; 3],
        parked: Option<u64>,
        label: String,
        cx: &Context<Desk>,
    ) -> impl IntoElement {
        let ticket = self.interaction;
        let trim = self.trim(s);
        let epoch = s.inspection.epoch;
        div()
            .id("compare-mark")
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .text_sm()
            .bg(rgb(0x1b2937))
            .hover(|el| el.bg(rgb(0x26444b)))
            .child(label)
            .on_click(cx.listener(move |desk, _, _, cx| {
                if desk.role != super::Role::Replay || desk.reviewing.is_some() {
                    return;
                }
                let (Some(c), Ok(current)) = (&desk.controls, &desk.state) else {
                    return;
                };
                if ticket != c.interaction
                    || epoch != current.inspection.epoch
                    || trim != c.trim(current)
                {
                    return;
                }
                let same = match parked {
                    Some(id) => c.displayed_park(current) == Some((mark, id)),
                    None => c.displayed_mark(current) == Some(mark),
                };
                if same {
                    desk.sample_key("j", cx);
                }
            }))
    }

    fn change_parked_speed(&mut self, s: &Snapshot) -> bool {
        // Cancel is bound as soon as a cue exists, even before its first
        // publication. Use its rendered identity, never a replacement cue.
        if !self.enabled()
            || self.epoch != Some(s.inspection.epoch)
            || !self.rendered.iter().any(|(_, action, _)| {
                let Action::Transport(Transport::Cancel(cue)) = action else {
                    return false;
                };
                action.available(s)
                    && Guard::for_action(s, &cue.roll(!self.recipe.quarter)).is_some()
            })
        {
            return false;
        }
        self.recipe.quarter = !self.recipe.quarter;
        // Space cannot use the new speed until the operator has seen it.
        self.retire_actions();
        true
    }

    pub(super) fn no_samples(&mut self) {
        self.message = "No matched A/B samples for this mark · preview remains available".into();
    }

    pub(super) fn comparison_interrupted(&mut self) {
        if !self.pending && self.uncertain.is_none() {
            self.message =
                "Monitor interrupted · Comparison closed · Check mark and trim before cueing"
                    .into();
        }
    }

    pub(super) fn review_changed(&mut self) {
        if !self.pending && self.uncertain.is_none() {
            self.message =
                "Review closed · Check the current mark and Preview before cueing".into();
        }
    }

    fn camera_action(&self, s: &Snapshot, index: usize) -> Option<Action> {
        let mut action = self.recipe.action(s, index)?;
        if let Action::Transport(Transport::Park {
            mark,
            selection,
            ticks,
            ..
        }) = &mut action
        {
            if let Some(pinned) = self.pinned {
                if !s.has_mark(pinned) {
                    return None;
                }
                *mark = pinned;
                *selection = self.confirmed_trim;
            }
            *ticks = s.park_ticks(mark[2])?;
        }
        Some(action)
    }

    // Describe the same target as the controls. A local reminder is
    // never an A/B target; a pinned trim need not be the latest mark.
    fn transport_target(action: &Action) -> Option<String> {
        let (kind, [start, end]) = match *action {
            Action::Cue {
                range: Range::Feed(_),
                ..
            }
            | Action::Double { .. } => {
                return Some("From feed at acceptance".into());
            }
            Action::Cue {
                range: Range::Mark([a, b, _]),
                ..
            } => ("Latest mark", [a, b]),
            Action::Transport(Transport::Park {
                mark: [a, b, _],
                selection,
                ..
            }) => {
                if let Some(range) = selection {
                    ("Trim", range)
                } else {
                    ("Shared mark", [a, b])
                }
            }
            _ => return None,
        };
        Some(format!("{kind} {}", crate::operator::pictures(start, end)))
    }

    pub(super) fn moment_ticks(&self) -> impl Iterator<Item = u64> + Clone + '_ {
        self.spot.iter().chain(&self.other_spots).map(|s| s.tick)
    }

    fn load_spot(&mut self, text: &str, s: &Snapshot) {
        let Some(spot) = crate::spot::Spot::parse(text, s) else {
            self.message = if self.spot.is_some() {
                "Paste failed · Previous moment still selected"
            } else {
                "Expected a camera moment from this session"
            }
            .into();
            return;
        };
        if let Some(old) = &mut self.spot
            && old.tick == spot.tick
            && old.matches(s)
        {
            old.observe(s);
        } else {
            let mut spot = if let Some(i) = self
                .other_spots
                .iter()
                .position(|old| old.tick == spot.tick && old.matches(s))
            {
                self.other_spots.remove(i).unwrap()
            } else if self.other_spots.len() + usize::from(self.spot.is_some())
                >= crate::samples::MAX_MOMENTS
            {
                self.message = "Four local moments · Dismiss one before pasting another".into();
                return;
            } else {
                spot
            };
            if let Some(old) = self.spot.take() {
                self.other_spots.push_back(old);
            }
            spot.observe(s);
            self.spot = Some(spot);
        }
        self.retire_actions();
        self.message.clear();
    }

    fn next_spot(&mut self) -> bool {
        let Some(next) = self.other_spots.front() else {
            return false;
        };
        self.select_spot(next.tick, self.interaction)
    }

    fn select_spot(&mut self, tick: u64, ticket: u64) -> bool {
        if ticket != self.interaction || !self.enabled() || self.menu.is_some() {
            return false;
        }
        let Some(index) = self.other_spots.iter().position(|s| s.tick == tick) else {
            return false;
        };
        let next = self.other_spots.remove(index).unwrap();
        if let Some(old) = self.spot.replace(next) {
            self.other_spots.push_back(old);
        }
        self.retire_actions();
        self.message.clear();
        true
    }

    fn spot_shortfall(&self, s: &Snapshot) -> String {
        if s.cue_limit.is_none() {
            return "Session does not support marks".into();
        }
        if let Some(reason) = s.hold_shortfall() {
            return reason;
        }
        let Some(spot) = &self.spot else {
            return String::new();
        };
        let end = spot.tick.saturating_add(1);
        for &(frames, label) in LENGTHS[..self.recipe.duration].iter().rev() {
            if self
                .spot_mark(s, frames)
                .is_some_and(|mark| mark.available(s))
            {
                return format!("Short on history · Try {label}");
            }
        }
        if end < LENGTHS[0].0 {
            return "Too close to session start · Choose another moment".into();
        }
        "No shared range for this moment".into()
    }

    fn spot_mark(&self, s: &Snapshot, frames: u64) -> Option<Transport> {
        Self::moment_mark(self.spot.as_ref()?, s, frames)
    }

    fn moment_mark(spot: &crate::spot::Spot, s: &Snapshot, frames: u64) -> Option<Transport> {
        if !spot.matches(s) {
            return None;
        }
        let end = spot.tick.checked_add(1)?;
        if end > s.inspection.tick.checked_sub(s.delay)? || spot.gap(frames).is_some() {
            return None;
        }
        Some(Transport::Mark([
            end.checked_sub(frames)?,
            end,
            s.inspection.tick.checked_add(3000)?,
        ]))
    }

    fn queued_moment(&self, spot: &crate::spot::Spot, s: &Snapshot) -> (String, u32) {
        let frames = self.recipe.frames();
        if spot.gap(frames).is_some() {
            return ("Gap".into(), super::AMBER);
        }
        if let Some(feed) = spot.feed_countdown(s) {
            return (feed, MUTED);
        }
        if s.preview_occupied() {
            return ("Preview busy".into(), MUTED);
        }
        if s.cue_limit.is_none() {
            return ("Marks unavailable".into(), MUTED);
        }
        if s.hold_shortfall().is_some() {
            return ("Holds full".into(), super::AMBER);
        }
        let fits = |n| Self::moment_mark(spot, s, n).is_some_and(|mark| mark.available(s));
        if fits(frames) {
            return ("Range fits".into(), MINT);
        }
        for &(n, label) in LENGTHS[..self.recipe.duration].iter().rev() {
            if fits(n) {
                return (format!("Try {label}"), super::AMBER);
            }
        }
        ("No shared range".into(), super::AMBER)
    }

    fn spot_queue(&self, s: &Snapshot, cx: &Context<Desk>) -> gpui::Div {
        let ticket = self.interaction;
        let mut list = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_sm()
            .child(div().text_color(rgb(MUTED)).child("N · Next local moment"));
        for spot in &self.other_spots {
            let tick = spot.tick;
            let (status, color) = self.queued_moment(spot, s);
            list = list.child(
                div()
                    .id(gpui::SharedString::from(format!("queued-moment-{tick}")))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .text_color(rgb(color))
                    .hover(|el| el.bg(rgb(0x223243)))
                    .child(format!("{tick} · {status}"))
                    .on_click(cx.listener(move |desk, event: &gpui::ClickEvent, _, cx| {
                        if event.click_count() == 1
                            && desk.role == super::Role::Replay
                            && desk.reviewing.is_none()
                            && !desk
                                .remote
                                .as_ref()
                                .is_some_and(super::remote::Progress::stale)
                            && let Some(c) = desk.controls.as_mut()
                            && c.select_spot(tick, ticket)
                        {
                            cx.notify();
                        }
                    })),
            );
        }
        list
    }

    fn shortcut(&self, key: &str, s: &Snapshot) -> Option<(Action, Guard)> {
        if !self.enabled()
            || self.menu.is_some()
            || s.inputs[1].is_none()
            || s.delay == 0
            || self.epoch != Some(s.inspection.epoch)
        {
            return None;
        }
        let action = if let Some(cue) = &s.preview_cue {
            match key {
                "space" => cue.roll(self.recipe.quarter),
                "escape" => Action::Transport(Transport::Cancel(cue.clone())),
                _ => return None,
            }
        } else if let Some(ret) = s
            .inspection
            .preview
            .as_ref()
            .and_then(|p| p.return_point.as_ref())
        {
            if key != "end" {
                return None;
            }
            Action::Clear { end: ret.at }
        } else {
            match key {
                "a" | "b" if !self.mark_changed(s) => {
                    self.camera_action(s, usize::from(key == "b"))?
                }
                "m" if matches!(self.recipe.mode, Mode::Replay | Mode::Park) => {
                    Action::Transport(Transport::mark(s, self.recipe.frames())?)
                }
                "p" if matches!(self.recipe.mode, Mode::Replay | Mode::Park) => {
                    Action::Transport(self.spot_mark(s, self.recipe.frames())?)
                }
                _ => return None,
            }
        };
        if !action.available(s) {
            return None;
        }
        let guard = Guard::for_action(s, &action)?;
        Some((action, guard))
    }

    pub(super) fn status(&self) -> &'static str {
        if self.pending {
            "Preview edit pending"
        } else if self.uncertain.is_some() {
            "Check preview outcome"
        } else if self.refresh {
            "Refreshing preview"
        } else if !self.linked() {
            "Preview link unavailable"
        } else {
            "Preview controls"
        }
    }

    pub(super) fn last_result(&self) -> Option<gpui::Div> {
        (!self.pending && !self.message.is_empty()).then(|| {
            div()
                .text_sm()
                .text_color(rgb(if self.uncertain.is_some() {
                    super::AMBER
                } else {
                    MUTED
                }))
                .child(format!("Preview   ·   {}", self.message))
        })
    }

    fn begin(&mut self, action: &Action, snapshot: &Snapshot) {
        self.retire_actions();
        self.pending = true;
        self.generation += 1;
        // Capture camera names and the final reviewed selection at dispatch.
        self.message = action.description(snapshot);
    }

    /// The picture loop is the only writer of the monitor snapshot. An
    /// edit completion invalidates in-flight samples, never their textures.
    /// Return true only for a confirmed mark that consumed a local
    /// reminder. Its comparison samples still require a matching hold.
    fn finish(
        &mut self,
        epoch: u64,
        action: &Action,
        guard: Guard,
        result: anyhow::Result<Vec<u8>>,
    ) -> bool {
        self.pending = false;
        self.retire_actions();
        self.generation += 1;
        if self.epoch != Some(epoch) {
            return false;
        }
        if let Err(e) = &result
            && self.path.remote.is_some()
        {
            self.link = Link::Lost(format!("{e:#}"));
        }
        self.refresh = true;
        let mut marked_moment = false;
        let (message, uncertain) = match result {
            Ok(reply) => match action.receipt(&reply, guard) {
                Some(msg) => {
                    if let Action::Transport(Transport::Mark(mark)) = action {
                        marked_moment = self
                            .moment_ticks()
                            .any(|t| t.checked_add(1) == Some(mark[1]));
                        self.other_spots
                            .retain(|spot| spot.tick.checked_add(1) != Some(mark[1]));
                        if self
                            .spot
                            .as_ref()
                            .is_some_and(|spot| spot.tick.checked_add(1) == Some(mark[1]))
                        {
                            self.spot = None;
                        }
                        self.pinned = Some(*mark);
                        self.confirmed_trim = None;
                        self.recipe.mode = Mode::Park;
                    } else if let Action::Transport(Transport::Park {
                        mark, selection, ..
                    }) = action
                    {
                        self.pinned = Some(*mark);
                        self.confirmed_trim = *selection;
                    }
                    (msg, false)
                }
                None => match uncertain::rejection(&reply) {
                    Some(reason) => (format!("{} not applied · {reason}", self.message), false),
                    None => ("Unrecognised reply".into(), true),
                },
            },
            Err(_) if self.path.remote.is_some() => ("Receipt lost".into(), true),
            Err(e) => (format!("No receipt ({e})"), true),
        };
        self.uncertain = uncertain.then_some(Uncertain {
            epoch,
            expiry: guard.expiry,
        });
        self.message = if uncertain {
            format!("Outcome unknown: {} · {message}", self.message)
        } else {
            message
        };
        marked_moment
    }

    pub fn view(
        &self,
        snapshot: Option<&Snapshot>,
        samples: &crate::samples::Samples,
        cx: &mut Context<Desk>,
    ) -> gpui::Div {
        let mut moment = None;
        let mut row = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(div().text_color(rgb(MINT)).child("PREVIEW"));
        if !self.linked() {
            let detail = match &self.link {
                Link::Lost(reason) => format!("Preview link lost · reconnecting · {reason}"),
                Link::Connected(_) => "Checking session on preview link…".into(),
                _ => "Connecting preview link…".into(),
            };
            row = row.child(div().text_sm().text_color(rgb(super::AMBER)).child(detail));
        } else if self.refresh {
            row = row.child("Waiting for a fresh monitor sample…");
        } else if let Some(ticket) = self.ack_ticket(snapshot) {
            row = row.child(
                div()
                    .id("acknowledge-preview")
                    .cursor_pointer()
                    .text_color(rgb(super::AMBER))
                    .child("I’ve checked preview · enable controls")
                    .on_click(cx.listener(move |desk, _, _, cx| {
                        let fresh = desk.state.as_ref().ok().filter(|_| {
                            !desk
                                .remote
                                .as_ref()
                                .is_some_and(super::remote::Progress::stale)
                        });
                        if let Some(c) = &mut desk.controls
                            && c.acknowledge(ticket, desk.role, fresh)
                        {
                            cx.notify();
                        }
                    })),
            );
        } else if let Some(unknown) = &self.uncertain {
            row = if snapshot.is_some_and(Snapshot::preview_proxy_missing) {
                row.child("Waiting for Preview picture before acknowledgement")
            } else {
                row.child(format!(
                    "Waiting for fresh Preview at tick {} or later",
                    unknown.expiry
                ))
            };
        }
        if let Some(s) = snapshot.filter(|_| self.enabled()) {
            if s.inputs[1].is_none() || s.delay == 0 {
                return row.child("Cue controls require a delayed two-camera session");
            }
            let epoch = s.inspection.epoch;
            let ticket = self.interaction;
            if s.instant_lead.is_none() {
                return row.child("Session does not advertise cue timing");
            }
            let button = |label: &'static str, action: Action, guard: Guard| {
                div()
                    .id(label)
                    .rounded_md()
                    .bg(rgb(0x26444b))
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x34606a)))
                    .child(label)
                    .on_click(cx.listener(move |desk, event: &gpui::ClickEvent, _, cx| {
                        if event.click_count() == 1
                            && desk.reviewing.is_none()
                            && desk
                                .controls
                                .as_ref()
                                .is_some_and(|c| ticket == c.interaction)
                        {
                            desk.preview(action.clone(), epoch, guard, cx)
                        }
                    }))
            };
            if let Some(spot) = self.spot.as_ref().filter(|_| self.menu.is_none()) {
                let wait = spot
                    .tick
                    .saturating_add(1)
                    .saturating_add(s.delay)
                    .saturating_sub(s.inspection.tick);
                let mut line = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .text_color(rgb(MINT))
                            .child(format!("Local moment {}", spot.tick)),
                    );
                let gap = spot.gap(self.recipe.frames());
                let warning = gap.is_some();
                let label = if let Some(problem) = gap {
                    problem
                } else if wait > 0 {
                    spot.countdown(s)
                } else if s.preview_occupied() {
                    "Reminder only · Preview busy".into()
                } else if !matches!(self.recipe.mode, Mode::Replay | Mode::Park) {
                    "Choose Replay or Cue mark".to_string()
                } else if let Some((action, guard)) = self.shortcut("p", s) {
                    line = line.child(button("P · Mark moment", action, guard));
                    let count = samples.moment_count(spot.tick);
                    let pairs = match count {
                        0 => "No local pairs",
                        1 => "1 local pair",
                        _ => "2 local pairs",
                    };
                    format!(
                        "Both angles   ·   {}–{}   ·   {pairs}",
                        spot.tick + 1 - self.recipe.frames(),
                        spot.tick
                    )
                } else {
                    self.spot_shortfall(s)
                };
                moment = Some(
                    line.child(
                        div()
                            .when(warning, |el| el.text_color(rgb(super::AMBER)))
                            .child(label),
                    )
                    .child(
                        div()
                            .id("dismiss-spot")
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .text_color(rgb(MUTED))
                            .child("X · Dismiss")
                            .on_click(cx.listener(move |desk, _, _, cx| {
                                if desk.role == super::Role::Replay
                                    && desk
                                        .controls
                                        .as_ref()
                                        .is_some_and(|c| ticket == c.interaction)
                                {
                                    desk.preview_key("x", cx);
                                }
                            })),
                    ),
                );
            }
            if self.menu.is_none() && !self.other_spots.is_empty() {
                moment = Some(
                    div()
                        .flex()
                        .flex_col()
                        .children(moment)
                        .child(self.spot_queue(s, cx)),
                );
            }
            if let Some(cue) = &s.preview_cue {
                if self.path.remote.is_some()
                    && let Some((mark, id)) = self.displayed_park(s)
                    && samples.has_selection(mark, self.trim(s))
                {
                    row = row.child(self.compare_link(
                        s,
                        mark,
                        Some(id),
                        format!("Cue {id} · J Compare A/B"),
                        cx,
                    ));
                } else {
                    row = row.child(cue.status(s));
                }
                let play = cue.roll(self.recipe.quarter);
                let cancel = Action::Transport(Transport::Cancel(cue.clone()));
                let quarter = self.recipe.quarter;
                let guard = Guard::for_action(s, &play);
                let alternate = cue.roll(!quarter);
                if Guard::for_action(s, &alternate).is_some()
                    && let Some(n) = play.running_ticks()
                {
                    let speed = if quarter { "¼×" } else { "½×" };
                    let label = if guard.is_none() {
                        "¼× overlaps next shot · S for ½×".into()
                    } else {
                        format!("S · {speed} · {} run", crate::operator::seconds(n))
                    };
                    let displayed = cancel.clone();
                    row = row.child(
                        div()
                            .id("parked-speed")
                            .rounded_md()
                            .px_2()
                            .py_2()
                            .bg(rgb(0x1b2937))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0x26444b)))
                            .child(label)
                            .on_click(cx.listener(move |desk, _, _, cx| {
                                if desk.role == super::Role::Replay
                                    && desk.reviewing.is_none()
                                    && desk.state.as_ref().is_ok_and(|current| {
                                        current.inspection.epoch == epoch
                                            && displayed.available(current)
                                    })
                                    && desk.controls.as_ref().is_some_and(|c| {
                                        ticket == c.interaction && c.recipe.quarter == quarter
                                    })
                                {
                                    desk.preview_key("s", cx);
                                }
                            })),
                    );
                } else if guard.is_some()
                    && let Some(n) = play.running_ticks()
                {
                    row = row.child(format!(
                        "½× · {} run · ¼× overlaps next shot",
                        crate::operator::seconds(n)
                    ));
                } else if s.next_preview.is_some() && !cue.expiring(s) {
                    row = row.child(
                        div()
                            .text_color(rgb(super::AMBER))
                            .child("No room to roll before next shot"),
                    );
                }
                if let Some(guard) = guard
                    && play.available(s)
                {
                    row = row.child(button("Space · Roll", play, guard));
                }
                if let Some(guard) = Guard::for_action(s, &cancel) {
                    row = row.child(button("Esc · Cancel cue", cancel, guard));
                }
            } else if let Some(r) = s
                .inspection
                .preview
                .as_ref()
                .and_then(|p| p.return_point.as_ref())
            {
                let action = Action::Clear { end: r.at };
                if let Some(guard) = Guard::for_action(s, &action) {
                    row = row.child(button(s.end_label(), action, guard));
                }
                if let Some(action) = Action::alternate(s)
                    && let Action::ReturnCut { source, .. } = &action
                    && let Some(guard) = Guard::for_action(s, &action)
                {
                    let label = match s.camera(source) {
                        "A" => "Return to A",
                        _ => "Return to B",
                    };
                    row = row.child(button(label, action, guard));
                }
            } else {
                let recipe = self.recipe;
                let displayed_menu = self.menu;
                let displayed_page = self.mark_page;
                let option = |id: usize, label: String, menu: Option<Field>, next: Recipe| {
                    div()
                        .id(("recipe", id))
                        .px_2()
                        .py_2()
                        .rounded_md()
                        .bg(rgb(0x1b2937))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x26444b)))
                        .child(label)
                        .on_click(cx.listener(move |desk, _, _, cx| {
                            if desk.role == super::Role::Replay
                                && desk.reviewing.is_none()
                                && !desk
                                    .remote
                                    .as_ref()
                                    .is_some_and(super::remote::Progress::stale)
                                && desk.state.as_ref().is_ok_and(|s| !s.preview_occupied())
                                && let Some(c) = &mut desk.controls
                                && ticket == c.interaction
                                && c.menu == displayed_menu
                                && c.enabled()
                                && c.epoch == Some(epoch)
                                && c.recipe == recipe
                            {
                                if matches!(menu, Some(Field::Marks(_))) {
                                    if c.mark_page == displayed_page {
                                        desk.browse_marks("k", cx);
                                    }
                                    return;
                                }
                                if matches!(c.menu, Some(Field::Mode)) && menu.is_none() && id != 0
                                {
                                    c.pinned = None;
                                    c.confirmed_trim = None;
                                    desk.samples.retain_mark(None);
                                }
                                c.retire_actions();
                                c.menu = menu;
                                c.recipe = next;
                                cx.notify();
                            }
                        }))
                };
                if let Some(field) = self.menu {
                    row = row.child(option(0, "‹ Back".into(), None, recipe));
                    if field == Field::Mode
                        && let Some(page) = self.mark_page
                    {
                        row = row.child(option(
                            40,
                            format!("K · Marks ({})", page.count),
                            Some(Field::Marks(page.mark)),
                            recipe,
                        ));
                    }
                    let choices: Vec<_> = match field {
                        Field::Marks(_) => {
                            row = self.mark_choices(row, s, samples, cx);
                            vec![]
                        }
                        Field::Mode => [
                            Mode::Replay,
                            Mode::Double,
                            Mode::Freeze,
                            Mode::Park,
                            Mode::Recall,
                        ]
                        .into_iter()
                        .filter(|m| *m != Mode::Park || s.cue_limit.is_some())
                        .map(|mode| {
                            let next = Recipe { mode, ..recipe };
                            (next.title(), next)
                        })
                        .collect(),
                        Field::Duration => LENGTHS
                            .iter()
                            .enumerate()
                            .map(|(duration, (_, label))| (*label, Recipe { duration, ..recipe }))
                            .collect(),
                        Field::Speed => vec![
                            (
                                "½×",
                                Recipe {
                                    quarter: false,
                                    ..recipe
                                },
                            ),
                            (
                                "¼×",
                                Recipe {
                                    quarter: true,
                                    ..recipe
                                },
                            ),
                        ],
                    };
                    for (i, (name, next)) in choices.into_iter().enumerate() {
                        row = row.child(option(i + 10, name.into(), None, next));
                    }
                } else {
                    row = row.child(option(
                        1,
                        format!("{}  ▾", recipe.title()),
                        Some(Field::Mode),
                        recipe,
                    ));
                    if recipe.mode != Mode::Recall {
                        let prefix = match recipe.mode {
                            Mode::Freeze => "Hold",
                            Mode::Park => "New mark",
                            _ => "Last",
                        };
                        row = row.child(option(
                            2,
                            format!("{prefix} {}  ▾", LENGTHS[recipe.duration].1),
                            Some(Field::Duration),
                            recipe,
                        ));
                    }
                    if recipe.mode != Mode::Freeze {
                        let speed = if recipe.quarter { "¼×" } else { "½×" };
                        row =
                            row.child(option(3, format!("{speed}  ▾"), Some(Field::Speed), recipe));
                    }
                    if matches!(recipe.mode, Mode::Replay | Mode::Park) && s.cue_limit.is_some() {
                        if let Some((action, guard)) = self.shortcut("m", s) {
                            row = row.child(button("M · Mark feed", action, guard));
                        } else if let Some(reason) = recipe.mark_shortfall(s) {
                            row = row.child(div().text_sm().text_color(rgb(MUTED)).child(reason));
                        }
                    }
                    if self.mark_changed(s) {
                        row =
                            row.child("Mark changed or expired · mark again or reselect Cue mark");
                    } else if matches!(recipe.mode, Mode::Recall | Mode::Park)
                        && s.latest_mark.is_none()
                    {
                        row = row.child("No shared mark");
                    } else {
                        let labels = match recipe.mode {
                            Mode::Park => ["Cue A", "Cue B"],
                            Mode::Double => ["Roll A → B", "Roll B → A"],
                            Mode::Freeze => ["Freeze A", "Freeze B"],
                            Mode::Recall | Mode::Replay => ["Roll A", "Roll B"],
                        };
                        if self.path.remote.is_some()
                            && let Some(mark) = self.displayed_mark(s)
                        {
                            let hint = samples.comparison_hint(mark);
                            if self.trim(s).is_some() {
                                row = row.child(div().text_sm().child("R · Full mark"));
                            }
                            row = if samples.sample_count(mark) > 0 {
                                row.child(self.compare_link(s, mark, None, hint, cx))
                            } else {
                                row.child(div().text_sm().child(hint))
                            };
                        }
                        if let Some(n) = recipe.action(s, 0).and_then(|a| a.running_ticks()) {
                            row = row.child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .child(format!("{} out", crate::operator::seconds(n))),
                            );
                        }
                        // Keep transport below the mode picker. A missed menu
                        // click must not leave Roll under the intended option.
                        let mut angles =
                            div().flex().flex_wrap().items_center().gap_2().max_w_full();
                        if let Some(hint) = self.park_hint() {
                            angles = angles.child(div().text_sm().child(hint));
                        }
                        let mut target = None;
                        for (i, label) in labels.into_iter().enumerate() {
                            let Some(action) = self.camera_action(s, i) else {
                                continue;
                            };
                            if matches!(
                                &action,
                                Action::Transport(Transport::Park { ticks: 0, .. })
                            ) {
                                angles = angles.child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(MUTED))
                                        .child("No room to cue before next shot"),
                                );
                                break;
                            }
                            if action.available(s)
                                && let Some(guard) = Guard::for_action(s, &action)
                            {
                                if target.is_none() {
                                    target = Self::transport_target(&action);
                                }
                                angles = angles.child(button(label, action, guard));
                            } else {
                                let reason = recipe.blocked(s, i);
                                angles = angles.child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(MUTED))
                                        .child(format!("{label} {reason}")),
                                );
                            }
                        }
                        if let Some(target) = target {
                            angles =
                                angles.child(div().text_sm().text_color(rgb(MUTED)).child(target));
                        }
                        row = div().flex().flex_col().gap_1().child(row).child(angles);
                    }
                }
            }
        }
        if let Some(line) = moment {
            row = div().flex().flex_col().gap_1().child(row).child(line);
        }
        if self.message.is_empty() {
            return row;
        }
        div().flex().flex_col().gap_1().child(row).child(
            div()
                .text_sm()
                .text_color(rgb(if self.uncertain.is_some() {
                    super::AMBER
                } else {
                    MUTED
                }))
                .child(if self.pending {
                    format!("Waiting for reply · {}", self.message)
                } else {
                    self.message.clone()
                }),
        )
    }
}

impl Desk {
    pub(super) fn paste_spot(&mut self, cx: &mut Context<Self>) {
        let (Some(c), Ok(s)) = (&mut self.controls, &self.state) else {
            return;
        };
        if self.reviewing.is_some()
            || !c.enabled()
            || c.menu.is_some()
            || self
                .remote
                .as_ref()
                .is_some_and(super::remote::Progress::stale)
        {
            return;
        }
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        c.load_spot(&text, s);
        self.samples.track_moments(c.moment_ticks());
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn preview_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let (Some(c), Ok(s)) = (&mut self.controls, &self.state) else {
            return false;
        };
        if key == "n" && self.reviewing.is_none() && c.next_spot() {
            cx.notify();
            return true;
        }
        if key == "x"
            && self.reviewing.is_none()
            && c.enabled()
            && c.menu.is_none()
            && c.spot.take().is_some()
        {
            self.samples.track_moments(c.moment_ticks());
            c.retire_actions();
            c.message = if c.other_spots.is_empty() {
                "Moment dismissed".into()
            } else {
                String::new()
            };
            cx.notify();
            return true;
        }
        if key == "escape" && c.menu.is_some() {
            c.close_menu();
            cx.notify();
            return true;
        }
        if matches!(key, "k" | "left" | "right" | "enter") && self.reviewing.is_none() {
            return self.browse_marks(key, cx);
        }
        if self.reviewing.is_none()
            && !self
                .remote
                .as_ref()
                .is_some_and(super::remote::Progress::stale)
            && match key {
                "r" => c.reset_trim(s),
                "s" => c.change_parked_speed(s),
                _ => false,
            }
        {
            cx.notify();
            return true;
        }
        let Some((_, action, guard)) = c.rendered.iter().find(|(k, _, _)| *k == key).cloned()
        else {
            return false;
        };
        self.preview(action, s.inspection.epoch, guard, cx);
        true
    }

    fn preview(
        &mut self,
        mut action: Action,
        epoch: u64,
        mut guard: Guard,
        cx: &mut Context<Self>,
    ) {
        if self.role != super::Role::Replay {
            return;
        }
        if self
            .remote
            .as_ref()
            .is_some_and(super::remote::Progress::stale)
        {
            return;
        }
        let (Some(c), Ok(snapshot)) = (&mut self.controls, &self.state) else {
            return;
        };
        if !c.enabled()
            || c.menu.is_some()
            || action
                .selected_length()
                .is_some_and(|n| n != c.recipe.frames())
            || (matches!(
                action,
                Action::Double { .. }
                    | Action::Cue { .. }
                    | Action::Transport(Transport::Park { .. })
            ) && !(0..2).any(|i| c.camera_action(snapshot, i).as_ref() == Some(&action)))
            || matches!(&action,Action::Transport(Transport::Play{quarter,..}) if *quarter!=c.recipe.quarter)
            || matches!(&action,Action::Transport(Transport::Mark([a,b,_])) if !matches!(c.recipe.mode,Mode::Replay|Mode::Park) || b.checked_sub(*a)!=Some(c.recipe.frames()))
            || (matches!(action, Action::Transport(Transport::Park { .. }))
                && c.mark_changed(snapshot))
            || snapshot.inspection.epoch != epoch
            || snapshot.inputs[1].is_none()
            || snapshot.delay == 0
            || !action.available(snapshot)
        {
            return;
        }
        if let Some(review) = &self.reviewing {
            let Action::Transport(Transport::Park {
                mark, selection, ..
            }) = &mut action
            else {
                return;
            };
            if *mark != review.mark || !review.can_cue() {
                return;
            }
            let range = review.selection();
            *selection = (range != [mark[0], mark[1]]).then_some(range);
            if !action.available(snapshot) {
                return;
            }
        }
        let Some(latest) = Guard::for_action(snapshot, &action) else {
            return;
        };
        if !guard.revalidate(latest) {
            return;
        }
        let Some(command) = action.command(epoch, guard) else {
            return;
        };
        let path = c.path.clone();
        c.begin(&action, snapshot);
        self.close_review(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { path.command(command.as_bytes()) })
                .await;
            let _ = this.update(cx, |desk, cx| {
                if let Some(c) = &mut desk.controls {
                    if c.finish(epoch, &action, guard, result)
                        && let Action::Transport(Transport::Mark(mark)) = action
                    {
                        desk.samples.accepted_moment(mark);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn connect_preview(endpoint: Endpoint, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(probe) = this.read_with(cx, |desk, _| {
                    let ticket = desk.controls.as_ref()?.probe()?;
                    Some((ticket, desk.state.as_ref().ok()?.inspection.tick))
                }) else {
                    break;
                };
                if let Some((probe, preceding_tick)) = probe {
                    let path = endpoint.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move { path.monitor() })
                        .await;
                    if this
                        .update(cx, |desk, cx| {
                            if let Some(c) = &mut desk.controls {
                                c.complete_probe(
                                    probe,
                                    result.and_then(|control| {
                                        let picture = desk.state.as_ref().map_err(|_| {
                                            anyhow::anyhow!("waiting for picture channel")
                                        })?;
                                        picture.check_control(&control, preceding_tick)
                                    }),
                                );
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                gpui::Timer::after(std::time::Duration::from_secs(1)).await;
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_lost_receipt_blocks_more_edits_even_after_control_reconnect() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let epoch = s.inspection.epoch;
        let path = Endpoint {
            path: "/fixture".into(),
            remote: Some(std::sync::Arc::new(
                crate::remote::Remote::new("fixture", "/fixture").unwrap(),
            )),
        };
        let mut c = Controls::new(path);
        c.observe(Some(&s));
        assert!(!c.enabled());
        let first = c.probe().unwrap();
        c.observe(None);
        c.observe(Some(&s));
        c.complete_probe(first, Ok(epoch));
        assert!(!c.enabled());
        c.complete_probe(c.probe().unwrap(), Ok(epoch));
        assert!(c.enabled());
        c.observe(None);
        c.observe(Some(&s));
        assert!(!c.enabled());
        c.complete_probe(c.probe().unwrap(), Ok(epoch));
        assert!(c.enabled());
        let action = Action::Clear {
            end: s.inspection.tick + 25,
        };
        let guard = Guard::for_action(&s, &action).unwrap();
        c.begin(&action, &s);
        c.finish(epoch, &action, guard, Err(anyhow::anyhow!("lost receipt")));
        assert!(matches!(c.link, Link::Lost(_)));
        assert!(c.uncertain.is_some() && !c.enabled());
        c.observe(None);
        s.inspection.tick = guard.expiry;
        c.observe(Some(&s));
        assert!(c.ack_ticket(Some(&s)).is_none());
        c.complete_probe(c.probe().unwrap(), Ok(epoch));
        let ticket = c.ack_ticket(Some(&s)).unwrap();
        assert!(!c.enabled());
        c.observe(None);
        assert!(!c.acknowledge(ticket, crate::Role::Replay, Some(&s)));
        let old = c.probe().unwrap();
        s.inspection.epoch += 1;
        c.observe(Some(&s));
        c.complete_probe(old, Ok(epoch + 1));
        assert!(!c.enabled() && c.uncertain.is_none());
        c.complete_probe(c.probe().unwrap(), Ok(epoch + 1));
        assert!(c.enabled());
        c.finish(epoch, &action, guard, Ok(b"command expired".to_vec()));
        c.finish(epoch, &action, guard, Err(anyhow::anyhow!("old link")));
        assert_eq!(c.message, "Session changed");
        assert!(c.enabled());
    }

    #[test]
    fn receipt_requires_a_new_sample_and_an_unexpected_acceptance_is_uncertain() {
        let s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let mut c = Controls::new(Endpoint {
            path: "/fixture".into(),
            remote: None,
        });
        c.observe(Some(&s));
        let action = Action::Clear {
            end: s.inspection.tick + 25,
        };
        let guard = Guard::for_action(&s, &action).unwrap();
        let reply = serde_json::to_vec(&json!({"at":s.inspection.tick,"removed":1})).unwrap();
        let before = c.generation;
        c.finish(s.inspection.epoch, &action, guard, Ok(reply));
        assert_ne!(c.generation, before);
        assert!(c.refresh && !c.enabled());
        c.observe(None);
        assert!(!c.enabled());
        c.observe(Some(&s));
        assert!(c.enabled());
        c.begin(&action, &s);
        c.finish(
            s.inspection.epoch,
            &action,
            guard,
            Ok(b"command expired".to_vec()),
        );
        assert!(c.refresh && !c.enabled() && c.uncertain.is_none());
        c.observe(Some(&s));
        assert!(c.enabled());
        c.begin(&action, &s);
        c.finish(s.inspection.epoch, &action, guard, Ok(b"accepted".to_vec()));
        assert!(c.uncertain.is_some());
        assert!(c.message.contains("Clear replay ending at 35"));
    }

    #[test]
    #[ignore = "requires the isolated Linux remote_fixture session"]
    fn remote_preview_cue() -> anyhow::Result<()> {
        let host = std::env::var("REPLAY_TEST_HOST")?;
        let path = std::env::var("REPLAY_TEST_SESSION")?;
        anyhow::ensure!(
            path.starts_with("/dev/shm/replay-bridge-test-") && !path[9..].contains('/'),
            "test session only"
        );
        let remote = crate::remote::Remote::new(&host, &path)?;
        let before = remote.sample()?;
        assert_eq!(
            (
                before.inspection.epoch,
                before.inspection.tick,
                before.delay
            ),
            (100, 30, 10)
        );
        assert!(before.programme_output.as_ref().unwrap().proxy.is_some());
        assert!(before.preview_output.as_ref().unwrap().proxy.is_some());
        assert!(before.next_preview.is_none());
        let cue = Recipe::default().action(&before, 0).unwrap();
        assert!(cue.available(&before));
        let guard = Guard::for_action(&before, &cue).unwrap();
        let cmd = cue.command(before.inspection.epoch, guard).unwrap();
        let _ = crate::decode(&remote.control(b"monitor")?)?;
        let receipt = remote.control(cmd.as_bytes())?;
        assert!(cue.receipt(&receipt, guard).is_some());
        let after = crate::decode(&remote.control(b"monitor")?)?;
        assert_eq!(after.next_preview.unwrap().at, 33);
        let refreshed = remote.sample()?;
        assert_eq!(refreshed.next_preview.unwrap().finish, 53);
        assert!(refreshed.next_programme.is_none());
        assert_eq!(
            remote.control(b"@100 before 30 clear-current preview 53")?,
            b"command expired"
        );
        assert_eq!(
            remote.control(b"@100 before 55 clear-current programme 53")?,
            b"preview edits only"
        );
        Ok(())
    }

    #[test]
    fn compact_selector_uses_only_fields_visible_for_each_mode() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let [a, b] = s
            .inputs
            .each_ref()
            .map(|input| input.as_ref().unwrap().source.clone());
        let mut recipe = Recipe {
            duration: 2,
            quarter: true,
            mode: Mode::Double,
        };
        assert_eq!(
            recipe.action(&s, 1),
            Some(Action::Double {
                sources: [b.clone(), a.clone()],
                frames: 50,
                quarter: true
            })
        );
        recipe.mode = Mode::Freeze;
        assert_eq!(
            recipe.action(&s, 1),
            Some(Action::Cue {
                source: b,
                playback: Playback::Freeze(50),
                range: Range::Feed(1)
            })
        );
        recipe.mode = Mode::Recall;
        s.latest_mark = None;
        assert_eq!(recipe.action(&s, 0), None);
        let mark = [5, 9, 60];
        s.latest_mark = Some(mark);
        assert_eq!(
            recipe.action(&s, 0),
            Some(Action::Cue {
                source: a,
                playback: Playback::Quarter,
                range: Range::Mark(mark)
            })
        );
    }

    #[test]
    fn both_angles_need_coverage_and_a_contiguous_matching_receipt() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        s.inspection.tick = 30;
        let [a, b] = s
            .inputs
            .each_ref()
            .map(|i| i.as_ref().unwrap().source.clone());
        let cue = Action::Double {
            sources: [b.clone(), a.clone()],
            frames: 10,
            quarter: false,
        };
        for input in s.inputs.iter_mut().flatten() {
            input.feed_range = Some([14, 24]);
            input.protectable_feed_frames = Some(10);
        }
        assert!(cue.available(&s));
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: a.clone(),
            at: 73,
            finish: 74,
            speed: "normal".into(),
        });
        let guard = Guard::for_action(&s, &cue).unwrap();
        assert_eq!(
            cue.command(100, guard).unwrap(),
            format!("@100 before 31 double-feed preview {b} {a} 10 --half")
        );
        let reply = json!([
            {"source":b,"start":14,"end":24,"at":33,"finish":53,"speed":"half"},
            {"source":a,"start":14,"end":24,"at":53,"finish":73,"speed":"half"}
        ]);
        s.inputs.swap(0, 1);
        let mut prior = guard;
        assert!(!prior.revalidate(Guard::for_action(&s, &cue).unwrap()));
        assert_eq!(
            cue.receipt(reply.to_string().as_bytes(), guard).as_deref(),
            Some("Booked B → A · ½× · 14–23 at 33 → 53 → 73")
        );
        s.inputs.swap(0, 1);
        for (field, value) in [
            ("start", json!(15)),
            ("at", json!(54)),
            ("source", json!(b)),
            ("speed", json!("quarter")),
        ] {
            let mut bad = reply.clone();
            bad[1][field] = value;
            assert!(cue.receipt(bad.to_string().as_bytes(), guard).is_none());
        }
        s.next_preview.as_mut().unwrap().at = 72;
        assert!(Guard::for_action(&s, &cue).is_none());
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(9);
        assert!(!cue.available(&s));
    }

    #[test]
    fn recall_uses_exact_mark_even_when_feed_history_is_short() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        s.inspection.tick = 30;
        let mark = [2, 12, 34];
        s.latest_mark = Some(mark);
        let source = s.inputs[1].as_ref().unwrap().source.clone();
        let action = Action::Cue {
            source: source.clone(),
            playback: Playback::Half,
            range: Range::Mark(mark),
        };
        assert!(action.available(&s));
        let guard = Guard::for_action(&s, &action).unwrap();
        assert_eq!(
            action.command(100, guard).unwrap(),
            format!("@100 before 34 recall preview {source} 2 12 34 --half")
        );
        let mut reply =
            json!({"source":source,"start":2,"end":12,"at":33,"finish":53,"speed":"half"});
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_some()
        );
        reply["start"] = 14.into();
        reply["end"] = 24.into();
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_none()
        );
        s.latest_mark = Some([2, 12, 35]);
        assert!(!action.available(&s));
        s.inspection.tick = 34;
        assert!(Guard::for_action(&s, &action).is_none());
    }

    #[test]
    fn a_gap_disables_only_the_affected_angle_and_a_new_insert_blocks_stale_cues() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let [a, b] = s.inputs.each_ref().map(|i| Action::Cue {
            source: i.as_ref().unwrap().source.clone(),
            playback: Playback::Half,
            range: Range::Feed(10),
        });
        assert!(Action::Clear { end: 14 }.available(&s));
        assert!(!Action::Clear { end: 15 }.available(&s));
        s.inspection.tick = 20;
        s.inputs[0].as_mut().unwrap().feed_range = Some([4, 14]);
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(10);
        s.inputs[1].as_mut().unwrap().feed_range = Some([5, 14]);
        assert!(!a.available(&s));
        s.inspection.preview = None;
        assert!(a.available(&s));
        assert!(!b.available(&s));
    }

    #[test]
    fn end_expires_before_a_feed_cut_even_if_the_booking_revision_is_unchanged() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        assert_eq!(s.end_label(), "End → B · feed gap");
        let clear = Action::Clear { end: 14 };
        s.preview_cut = Some(crate::Route {
            source: s.inputs[0].as_ref().unwrap().source.clone(),
            at: 12,
        });
        let mut displayed = Guard::for_action(&s, &clear).unwrap();
        assert_eq!(displayed.expiry, 12);
        s.inspection.tick = 12;
        assert!(Guard::for_action(&s, &clear).is_none());
        s.preview_cut = None;
        assert!(!displayed.revalidate(Guard::for_action(&s, &clear).unwrap()));
    }

    #[test]
    fn end_cannot_target_a_same_return_replacement_or_legacy_recorder() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        let action = Action::Clear { end: 14 };
        s.preview_revision = None;
        assert!(Guard::for_action(&s, &action).is_none());
        s.preview_revision = Some(32);
        let mut displayed = Guard::for_action(&s, &action).unwrap();
        assert_eq!(
            action.command(100, displayed).unwrap(),
            "@100 before 14 clear-current preview 14 if-revision 32"
        );
        s.inspection.tick += 1;
        assert!(displayed.revalidate(Guard::for_action(&s, &action).unwrap()));
        s.preview_revision = Some(34);
        assert!(!displayed.revalidate(Guard::for_action(&s, &action).unwrap()));
    }

    #[test]
    fn return_cut_tracks_the_admitted_alternate_and_expires_on_return() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        assert!(Action::alternate(&s).is_none());
        fn point(s: &mut Snapshot) -> &mut crate::Return {
            s.inspection
                .preview
                .as_mut()
                .unwrap()
                .return_point
                .as_mut()
                .unwrap()
        }
        point(&mut s).cut_blocked_by = None;
        assert!(Action::alternate(&s).is_none());
        let alt = point(&mut s).alternate.as_mut().unwrap();
        alt.delivery = "recorded".into();
        alt.capture_pending = None;
        let source = alt.source.clone();
        let action = Action::alternate(&s).unwrap();
        let guard = Guard::for_action(&s, &action).unwrap();
        assert_eq!(
            action.command(100, guard).unwrap(),
            format!(
                "@100 before 14 return-cut preview {source} 14 if-revision {}",
                s.preview_revision.unwrap()
            )
        );
        assert!(action.receipt(b"accepted", guard).is_some());
        point(&mut s).cut_blocked_by = Some("cut queue full".into());
        assert!(!action.available(&s));
        point(&mut s).cut_blocked_by = None;
        point(&mut s).alternate.as_mut().unwrap().source_tick += 1;
        assert!(!action.available(&s));
    }

    #[test]
    fn long_cue_needs_continuous_history_and_space_for_the_whole_slow_replay() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        s.inspection.tick = 106;
        let source = s.inputs[0].as_ref().unwrap().source.clone();
        let action = Action::Cue {
            source: source.clone(),
            playback: Playback::Quarter,
            range: Range::Feed(100),
        };
        s.inputs[0].as_mut().unwrap().feed_range = Some([1, 100]);
        assert!(!action.available(&s));
        s.inputs[0].as_mut().unwrap().feed_range = Some([0, 100]);
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(99);
        assert!(!action.available(&s));
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(100);
        assert!(action.available(&s));
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: source.clone(),
            at: 508,
            finish: 550,
            speed: "normal".into(),
        });
        assert!(Guard::for_action(&s, &action).is_none());
        s.next_preview.as_mut().unwrap().at = 509;
        let guard = Guard::for_action(&s, &action).unwrap();
        assert_eq!(guard.expiry, 107);
        assert_eq!(
            action.command(42, guard).unwrap(),
            format!("@42 before 107 instant-feed preview {source} 100 --quarter")
        );
        let mut reply =
            json!({"source":source,"start":0,"end":100,"at":109,"finish":509,"speed":"quarter"});
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_some()
        );
        reply["start"] = 90.into();
        reply["finish"] = 149.into();
        assert!(
            action
                .receipt(reply.to_string().as_bytes(), guard)
                .is_none()
        );
    }

    #[test]
    fn freeze_requires_one_grain_and_reserves_the_whole_selected_output_duration() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        let input = s.inputs[0].as_mut().unwrap();
        input.protectable_feed_frames = Some(1);
        let source = input.source.clone();
        let cue = Action::Cue {
            source: source.clone(),
            range: Range::Feed(1),
            playback: Playback::Freeze(50),
        };
        assert!(cue.available(&s));
        assert_eq!(cue.selected_length(), Some(50));
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: source.clone(),
            at: 63,
            finish: 70,
            speed: "normal".into(),
        });
        let guard = Guard::for_action(&s, &cue).unwrap();
        assert_eq!(
            cue.command(100, guard).unwrap(),
            format!("@100 before 11 freeze-feed preview {source} 50")
        );
        let reply = json!({"source":source,"start":3,"end":4,"at":13,"finish":63,"speed":"freeze","duration":50});
        assert!(cue.receipt(reply.to_string().as_bytes(), guard).is_some());
        for (field, value) in [("duration", 49), ("start", 2), ("finish", 62)] {
            let mut bad = reply.clone();
            bad[field] = value.into();
            assert!(cue.receipt(bad.to_string().as_bytes(), guard).is_none());
        }
        s.next_preview.as_mut().unwrap().at = 62;
        assert!(Guard::for_action(&s, &cue).is_none());
        s.inputs[0].as_mut().unwrap().protectable_feed_frames = Some(0);
        assert!(!cue.available(&s));
    }

    #[test]
    fn adjacent_shots_shorten_the_command_window_per_speed() {
        let mut s = crate::decode(include_bytes!("../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        let source = s.inputs[0].as_ref().unwrap().source.clone();
        let cue = |quarter| Action::Cue {
            source: source.clone(),
            playback: if quarter {
                Playback::Quarter
            } else {
                Playback::Half
            },
            range: Range::Feed(10),
        };
        s.next_preview = Some(crate::Queued {
            start: 0,
            end: 1,
            first_delivery: None,
            ready_grains: None,
            source: source.clone(),
            at: 33,
            finish: 60,
            speed: "normal".into(),
        });
        assert_eq!(Guard::for_action(&s, &cue(false)).unwrap().expiry, 11);
        assert!(Guard::for_action(&s, &cue(true)).is_none());
        s.inspection.tick += 1;
        assert!(Guard::for_action(&s, &cue(false)).is_none());
        s.next_preview.as_mut().unwrap().at = 54;
        assert_eq!(Guard::for_action(&s, &cue(true)).unwrap().expiry, 12);
        assert_eq!(Guard::for_action(&s, &cue(false)).unwrap().expiry, 32);
    }

    #[test]
    fn only_accept_a_matching_preview_booking_from_the_guarded_window() {
        let source = "ed180445-195c-4205-a442-f69c93ab277e";
        let cue = Action::Cue {
            source: source.into(),
            playback: Playback::Quarter,
            range: Range::Feed(10),
        };
        let guard = Guard {
            camera: "A",
            revision: None,
            tick: 100,
            expiry: 125,
            lead: 3,
            delay: 25,
        };
        assert_eq!(
            cue.command(42, guard).unwrap(),
            format!("@42 before 125 instant-feed preview {source} 10 --quarter")
        );
        let mut booking =
            json!({"source":source,"speed":"quarter","start":65,"end":75,"at":103,"finish":143});
        assert!(cue.receipt(booking.to_string().as_bytes(), guard).is_some());
        assert!(
            cue.receipt(booking.to_string().as_bytes(), Guard { delay: 24, ..guard })
                .is_none()
        );
        for (key, wrong) in [
            ("source", json!("B")),
            ("speed", json!("half")),
            ("finish", json!(142)),
            ("start", json!(60)),
        ] {
            let previous = booking[key].take();
            booking[key] = wrong;
            assert!(cue.receipt(booking.to_string().as_bytes(), guard).is_none());
            booking[key] = previous;
        }
        assert!(
            cue.receipt(
                booking.to_string().as_bytes(),
                Guard {
                    tick: 75,
                    expiry: 100,
                    ..guard
                }
            )
            .is_none()
        );
        assert!(cue.receipt(b"accepted", guard).is_none());
        let clear = Action::Clear { end: 110 };
        assert!(clear.command(42, Guard { tick: 110, ..guard }).is_none());
        assert!(clear.receipt(br#"{"at":110,"removed":1}"#, guard).is_none());
        assert!(clear.receipt(br#"{"at":109,"removed":1}"#, guard).is_some());
    }
}
