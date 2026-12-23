//! A separate GPUI client. Never open the recording file or own media buffers.
mod compare;
#[cfg(target_os = "linux")]
mod decision;
mod engineering;
mod identity;
mod jpeg;
mod operator;
mod output;
mod pipeline;
mod preview;
mod preview_image;
mod remote;
mod review;
mod role;
mod samples;
mod spot;
use role::Role;
mod saved;
mod verify;
use anyhow::{Result, ensure};
use gpui::{
    App, Application, Bounds, Context, Timer, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, rgb, size,
};
use serde::Deserialize;
#[cfg(target_os = "linux")]
use std::{
    os::linux::net::SocketAddrExt,
    os::unix::net::{SocketAddr, UnixDatagram},
    sync::atomic::{AtomicU64, Ordering},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize)]
struct Snapshot {
    io_timing: Option<engineering::IoTiming>,
    ingest: Option<engineering::IngestTiming>,
    #[serde(skip)]
    reply_bytes: usize,
    return_timing: Option<remote::ReturnTiming>,
    inspection: Inspection,
    programme_output: Option<output::Report>,
    preview_output: Option<output::Report>,
    instant_lead: Option<u64>,
    cue_limit: Option<u64>,
    preview_revision: Option<u64>,
    #[serde(default)]
    cue_range: bool,
    preview_cue: Option<preview::Parked>,
    latest_mark: Option<[u64; 3]>,
    shared_marks: Option<Vec<[u64; 3]>>,
    next_programme: Option<Queued>,
    next_preview: Option<Queued>,
    programme_cut: Option<Route>,
    preview_cut: Option<Route>,
    #[serde(default)]
    delay: u64,
    inputs: [Option<Input>; 2],
    misses: u64,
    capture_gaps: u64,
    late_outputs: u64,
    dropped: u64,
}

#[derive(Deserialize)]
struct Route {
    source: String,
    at: u64,
}

#[derive(Deserialize)]
struct Queued {
    source: String,
    start: u64,
    end: u64,
    first_delivery: Option<String>,
    ready_grains: Option<u64>,
    at: u64,
    finish: u64,
    speed: String,
}

impl Queued {
    fn buffered_ticks(&self) -> Result<Option<u64>> {
        let Some(n) = self.ready_grains else {
            return Ok(None);
        };
        let frames = self.end.saturating_sub(self.start);
        let ticks = self.finish.saturating_sub(self.at);
        let scale = match self.speed.as_str() {
            "normal" => 1,
            "half" => 2,
            "quarter" => 4,
            "freeze" if frames == 1 => ticks,
            _ => anyhow::bail!("invalid queued playback"),
        };
        ensure!(
            ticks > 0
                && n <= frames
                && frames.checked_mul(scale) == Some(ticks)
                && self
                    .first_delivery
                    .as_deref()
                    .is_some_and(|state| (state == "ready") == (n > 0)),
            "inconsistent buffered shot"
        );
        Ok(Some(n * scale))
    }
}

#[derive(Deserialize)]
struct Inspection {
    epoch: u64,
    next: Option<u64>,
    output_grain: Option<u64>,
    tick: u64,
    programme: Option<Picture>,
    preview: Option<Picture>,
}

#[derive(Deserialize)]
struct Picture {
    #[serde(flatten)]
    grain: Grain,
    insert: Option<Insert>,
    underlying: Option<Grain>,
    return_point: Option<Return>,
}

#[derive(Deserialize)]
struct Insert {
    speed: String,
    source: Option<String>,
    start: Option<u64>,
    end: Option<u64>,
    at: Option<u64>,
    finish: Option<u64>,
}

#[derive(Deserialize)]
struct Grain {
    source: String,
    flow: Option<String>,
    grain: Option<u64>,
    source_tick: u64,
    delivery: String,
    capture_pending: Option<bool>,
    capture_gap: Option<String>,
}

impl Grain {
    fn state(&self) -> String {
        delivery_label(
            &self.delivery,
            self.capture_pending,
            self.capture_gap.as_deref(),
        )
    }
}

fn delivery_label(delivery: &str, pending: Option<bool>, gap: Option<&str>) -> String {
    if pending == Some(true) {
        "awaiting capture".into()
    } else if let Some(cause) = gap {
        format!("{} gap", cause.replace('_', " "))
    } else {
        delivery.to_owned()
    }
}

#[derive(Deserialize)]
struct Return {
    at: u64,
    remaining_ticks: u64,
    source: Option<String>,
    feed: Option<Grain>,
    alternate: Option<Grain>,
    output_grain: Option<u64>,
    cut_blocked_by: Option<String>,
}

#[derive(Deserialize)]
struct Input {
    source: String,
    flow: String,
    feed_range: Option<[u64; 2]>,
    protectable_feed_frames: Option<u64>,
    holds_full_until: Option<u64>,
    feed_break: Option<FeedBreak>,
    upcoming_gap: Option<[u64; 2]>,
    grade: Option<Grade>,
    pressure: Pressure,
    capture: Option<Capture>,
}

#[derive(Deserialize)]
struct FeedBreak {
    source_tick: u64,
    delivery: String,
    capture_pending: Option<bool>,
    capture_gap: Option<String>,
    evicted_by: Option<u64>,
}

impl FeedBreak {
    fn label(&self) -> String {
        let cause = self.evicted_by.map_or_else(
            || {
                delivery_label(
                    &self.delivery,
                    self.capture_pending,
                    self.capture_gap.as_deref(),
                )
            },
            |n| format!("evicted by tick {n}"),
        );
        format!("History break at tick {}   ·   {cause}", self.source_tick)
    }
}

impl Input {
    fn cue_frames(&self) -> u64 {
        self.protectable_feed_frames
            .unwrap_or_else(|| self.feed_frames())
    }

    fn feed_frames(&self) -> u64 {
        self.feed_range
            .map_or(0, |[start, end]| end.saturating_sub(start))
    }
}

#[derive(Deserialize)]
struct Grade {
    clipping: Option<String>,
    parent: Option<String>,
    process_list: Option<String>,
    profile: Option<String>,
}

impl Grade {
    fn mode(&self) -> Option<replay_processing::clf::Clipping> {
        replay_processing::clf::Clipping::from_token(self.clipping.as_deref()?)
    }
    fn label(&self) -> &'static str {
        match self.profile.as_deref() {
            Some(replay_processing::clf::PROFILE) => "CLF LUT33",
            Some(replay_processing::clf::PROFILE65) => "CLF LUT65",
            _ => "CLF",
        }
    }
}

#[derive(Deserialize)]
struct Capture {
    recorded: u64,
    newest_recorded: Option<u64>,
    gaps: u64,
    consecutive_gaps: u64,
    gap_runs: Option<u64>,
    longest_gap: Option<u64>,
    last_gap_range: Option<[u64; 2]>,
    longest_gap_range: Option<[u64; 2]>,
    last_run: Option<GapRun>,
}

#[derive(Deserialize)]
struct GapRun {
    start: u64,
    end: u64,
    cause: String,
}

impl Capture {
    fn validate(&self, next: u64) -> Result<()> {
        let Some(count) = self.gap_runs else {
            ensure!(
                self.last_gap_range.is_none()
                    && self.longest_gap_range.is_none()
                    && self.longest_gap.is_none(),
                "partial capture interval evidence"
            );
            return Ok(());
        };
        if count == 0 {
            ensure!(
                self.gaps == 0
                    && self.consecutive_gaps == 0
                    && self.last_run.is_none()
                    && self.last_gap_range.is_none()
                    && self.longest_gap_range.is_none()
                    && self.longest_gap == Some(0),
                "unexpected capture gap evidence"
            );
            return Ok(());
        }
        let (Some([a, b]), Some([x, y]), Some(run)) =
            (self.last_gap_range, self.longest_gap_range, &self.last_run)
        else {
            anyhow::bail!("missing capture interval");
        };
        ensure!(
            a <= run.start
                && run.start < b
                && run.end == b
                && b <= next
                && x < y
                && ((x, y) == (a, b) || (count > 1 && y < a)),
            "invalid capture interval"
        );
        ensure!(
            self.longest_gap == Some(y - x)
                && b - a <= y - x
                && (self.consecutive_gaps == 0 || self.consecutive_gaps == b - a)
                && count <= self.gaps
                && y - x <= self.gaps - (count - 1)
                && self.gaps <= count.saturating_mul(y - x),
            "inconsistent capture gap totals"
        );
        Ok(())
    }

    fn intervals(&self) -> Option<String> {
        let [a, b] = self.last_gap_range?;
        let [x, y] = self.longest_gap_range?;
        let mut line = format!("Interruptions: {}   ·   latest [{a}, {b})", self.gap_runs?);
        if (a, b) != (x, y) {
            line.push_str(&format!("   ·   longest [{x}, {y})"));
        }
        Some(line)
    }

    fn gap_line(&self) -> String {
        let Some(run) = &self.last_run else {
            return "No capture gaps".into();
        };
        let status = if self.consecutive_gaps > 0 {
            format!("{} consecutive", self.consecutive_gaps)
        } else {
            "capture resumed".into()
        };
        format!(
            "{} gaps  ·  {} [{}, {})  ·  {status}",
            self.gaps,
            run.cause.replace('_', " "),
            run.start,
            run.end
        )
    }
}

#[derive(Deserialize)]
struct Pressure {
    read_queue: Option<QueueCounts>,
    empty: usize,
    free_write_buffers: Option<usize>,
    oldest_evictable: Option<u64>,
    evicted: Option<u64>,
    held_only: usize,
    demanded_only: usize,
    held_and_demanded: usize,
    io_only: usize,
    additional_frames: usize,
    reading: usize,
    ready: usize,
    retired: usize,
    failed: usize,
    first_unready: Option<Unready>,
    backlog: Option<Backlog>,
    next_prefetch: Option<NextRead>,
    free_read_buffers: Option<usize>,
    next_read_release: Option<(u64, usize)>,
    blocked_read: Option<NextRead>,
}

impl Pressure {
    fn release_label(&self) -> Option<String> {
        let read = self.blocked_read.as_ref()?;
        if self.ready == 0 && self.failed == 0 {
            return Some("All read buffers await I/O completion".into());
        }
        let (at, count) = self.next_read_release?;
        let timing = match read.deadline {
            Some(d) if at > d => "after deadline",
            Some(d) if at == d => "at deadline",
            Some(_) => "before deadline",
            None => "best effort",
        };
        Some(format!(
            "Scheduled release: {count} at tick {at}   ·   {timing}"
        ))
    }

    fn capture_block(&self) -> Option<&'static str> {
        match (self.free_write_buffers, self.empty, self.oldest_evictable) {
            (Some(0), _, _) => Some("waiting for write buffer"),
            (Some(_), 0, None) if self.evicted.is_some() => Some("no reusable disk slot"),
            _ => None,
        }
    }

    fn ingest(&self) -> Option<(String, bool)> {
        let free = self.free_write_buffers?;
        let evicted = self.evicted?;
        let blocked = self.capture_block();
        let slot = match (blocked, self.empty, self.oldest_evictable) {
            (Some(cause), _, _) => cause.into(),
            (_, 0, Some(tick)) => format!("oldest reusable tick {tick}"),
            (_, empty, _) => format!("{empty} empty slots"),
        };
        Some((
            format!("{free} write buffers free  ·  {slot}  ·  {evicted} evicted"),
            blocked.is_some(),
        ))
    }
}

#[derive(Deserialize)]
struct QueueCounts {
    hard: usize,
    due_or_overdue: Option<usize>,
    best_effort: usize,
}

#[derive(Deserialize)]
struct NextRead {
    source_tick: u64,
    deadline: Option<u64>,
}

#[derive(Deserialize)]
struct Backlog {
    overdue: usize,
    due: usize,
    upcoming: usize,
}

#[derive(Deserialize)]
struct Unready {
    source_tick: u64,
    deadline: u64,
    expiry: u64,
    delivery: String,
    capture_pending: Option<bool>,
    capture_gap: Option<String>,
}

impl Unready {
    fn label(&self, now: u64) -> String {
        let due = match self.deadline.cmp(&now) {
            std::cmp::Ordering::Less => format!("{} ticks overdue", now - self.deadline),
            std::cmp::Ordering::Equal => "due now".into(),
            std::cmp::Ordering::Greater => format!("due in {} ticks", self.deadline - now),
        };
        format!(
            "Tick {}  ·  {}  ·  {due}  ·  expires {}",
            self.source_tick,
            delivery_label(
                &self.delivery,
                self.capture_pending,
                self.capture_gap.as_deref()
            ),
            self.expiry
        )
    }
}

#[cfg(not(target_os = "linux"))]
fn exchange(_: &Path, _: &[u8]) -> Result<Vec<u8>> {
    anyhow::bail!("local recorder sockets require Linux; use remote mode")
}

#[cfg(target_os = "linux")]
fn exchange(session: &Path, request: &[u8]) -> Result<Vec<u8>> {
    // Never reuse a reply address after a timeout.
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let name = format!("replay-desk-{}-{serial}", std::process::id());
    let socket = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
    let timeout = Some(Duration::from_millis(400));
    socket.set_read_timeout(timeout)?;
    socket.set_write_timeout(timeout)?;
    socket.connect(session.join("control"))?;
    socket.send(request)?;
    let mut buf = [0; 8193];
    let n = socket.recv(&mut buf)?;
    ensure!(n <= 8192, "oversized control reply");
    Ok(buf[..n].to_vec())
}

#[derive(Clone)]
struct Endpoint {
    path: PathBuf,
    remote: Option<std::sync::Arc<remote::Remote>>,
}

impl Endpoint {
    fn command(&self, request: &[u8]) -> Result<Vec<u8>> {
        match &self.remote {
            Some(remote) => remote.control(request),
            None => exchange(&self.path, request),
        }
    }
    fn monitor(&self) -> Result<Snapshot> {
        decode(&self.command(b"monitor")?)
    }
    fn sample(&self) -> Result<Snapshot> {
        match &self.remote {
            Some(remote) => remote.sample(),
            None => self.monitor(),
        }
    }
}

fn expected_epoch() -> Result<Option<u64>> {
    std::env::var_os("REPLAY_EXPECT_EPOCH")
        .map(|value| {
            value
                .to_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| anyhow::anyhow!("invalid REPLAY_EXPECT_EPOCH"))
        })
        .transpose()
}

impl Snapshot {
    fn check_epoch(&self, expected: Option<u64>) -> Result<()> {
        if let Some(epoch) = expected {
            ensure!(
                epoch == self.inspection.epoch,
                "Expected epoch {epoch}, found {}. Verify the recorder and restart the desk with the intended epoch.",
                self.inspection.epoch
            );
        }
        Ok(())
    }
}

fn decode(bytes: &[u8]) -> Result<Snapshot> {
    let s: Snapshot = serde_json::from_slice(bytes)?;
    s.validate_identity()?;
    if let Some(timing) = &s.io_timing {
        timing.validate()?;
    }
    if let Some(timing) = &s.ingest {
        timing.validate(s.delay)?;
    }
    let i = &s.inspection;
    if let Some(cue) = &s.preview_cue {
        cue.validate(&s)?;
    }
    if let Some(marks) = &s.shared_marks {
        ensure!(
            marks.len() <= 16
                && marks.iter().copied().max_by_key(|[a, b, u]| (*b, *a, *u)) == s.latest_mark,
            "inconsistent shared marks"
        );
    }
    for [start, end, until] in s
        .latest_mark
        .into_iter()
        .chain(s.shared_marks.iter().flatten().copied())
    {
        ensure!(
            start < end && end <= i.tick && until > i.tick,
            "invalid shared mark"
        );
    }
    for report in [&s.programme_output, &s.preview_output]
        .into_iter()
        .flatten()
    {
        report.validate(i.tick, s.inputs.iter().flatten().count(), s.delay)?;
    }
    for route in [&s.programme_cut, &s.preview_cut].into_iter().flatten() {
        ensure!(
            route.at >= i.tick && s.camera(&route.source) != "?",
            "inconsistent pending cut"
        );
    }
    for shot in [&s.next_programme, &s.next_preview].into_iter().flatten() {
        ensure!(
            shot.at > i.tick
                && shot.finish > shot.at
                && shot.start < shot.end
                && s.camera(&shot.source) != "?",
            "inconsistent queued shot"
        );
        shot.buffered_ticks()?;
    }
    for input in s.inputs.iter().flatten() {
        ensure!(
            input.holds_full_until.is_none_or(|until| until > i.tick),
            "stale hold capacity"
        );
        if let Some(h) = &input.capture {
            h.validate(i.tick)?;
        }
        let p = &input.pressure;
        if let Some(q) = &p.read_queue {
            ensure!(
                q.due_or_overdue.is_none_or(|n| n <= q.hard),
                "invalid due read count"
            );
        }
        if let Some((at, count)) = p.next_read_release {
            ensure!(
                at > i.tick && count > 0 && count <= p.ready.saturating_add(p.failed),
                "invalid read buffer release"
            );
        }
        if p.blocked_read.is_some() {
            ensure!(
                p.free_read_buffers == Some(0) && p.next_prefetch.is_none(),
                "inconsistent blocked read"
            );
        }
        if let Some([start, end]) = input.upcoming_gap {
            ensure!(
                start < end
                    && end <= i.tick
                    && start.checked_add(s.delay).is_some_and(|at| at >= i.tick),
                "invalid upcoming camera gap"
            );
        }
        if let Some(gap) = &input.feed_break {
            let boundary = input
                .feed_range
                .map(|r| r[0])
                .or_else(|| i.tick.checked_sub(s.delay));
            ensure!(
                s.delay > 0 && boundary.and_then(|n| n.checked_sub(1)) == Some(gap.source_tick),
                "inconsistent feed history break"
            );
        }
        ensure!(
            input.cue_frames() <= input.feed_frames(),
            "invalid protectable feed length"
        );
        if let Some([start, end]) = input.feed_range {
            ensure!(
                s.delay > 0 && start < end && i.tick.checked_sub(s.delay) == Some(end),
                "inconsistent elapsed feed range"
            );
        }
    }
    Ok(s)
}

struct Desk {
    keys_down: std::collections::HashSet<String>,
    state: Result<Snapshot, String>,
    offline: bool,
    role: Role,
    previous: Role,
    focus: gpui::FocusHandle,
    remote: Option<remote::Progress>,
    controls: Option<preview::Controls>,
    samples: samples::Samples,
    reviewing: Option<samples::Review>,
}

impl Desk {
    fn interrupt_monitor(&mut self, cx: &mut Context<Self>) {
        let comparing = self.reviewing.is_some();
        self.samples.observe(None);
        self.close_review(cx);
        if let Some(c) = &mut self.controls {
            c.observe(None);
            if comparing {
                c.comparison_interrupted();
            }
        }
        cx.notify();
    }

    fn check_clock(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.remote {
            if p.mark_expired() {
                self.interrupt_monitor(cx);
            } else if p.mark_age_warning() {
                cx.notify();
            }
        }
    }

    fn replace(
        &mut self,
        state: Result<Snapshot, String>,
        started: std::time::Instant,
        ready: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        // A delayed reply can arrive before the UI's next expiry timer.
        self.check_clock(cx);
        let state = state.and_then(|next| {
            if let Ok(previous) = &self.state
                && previous.inspection.epoch == next.inspection.epoch
            {
                previous.check_run(&next).map_err(|e| e.to_string())?;
            }
            Ok(next)
        });
        if let Some(progress) = &mut self.remote {
            match &state {
                Ok(s) if !progress.observe_sample(s, started) => {
                    self.interrupt_monitor(cx);
                    return;
                }
                Err(reason) => {
                    progress.failed(reason);
                    if self.state.is_ok() {
                        self.interrupt_monitor(cx);
                        return;
                    }
                }
                Ok(s) => {
                    progress.record(s, started, Some(ready));
                    if progress.expired() {
                        if self.state.is_err() {
                            self.state = Err(progress.diagnostic());
                        }
                        self.check_clock(cx);
                        return;
                    }
                }
            }
        }
        if let Some(c) = &mut self.controls {
            c.observe(state.as_ref().ok());
            if let Ok(s) = &state {
                let reset = self.samples.observe(Some(s));
                self.samples.retain_mark(c.pinned_mark(s));
                self.samples.track_moments(c.moment_ticks());
                if self
                    .reviewing
                    .as_ref()
                    .is_some_and(|review| reset || !review.current(c, s))
                {
                    c.review_changed();
                    self.close_review(cx);
                }
            }
        }
        if let Ok(old) = &mut self.state {
            for output in [&mut old.programme_output, &mut old.preview_output]
                .into_iter()
                .flatten()
            {
                if let Some(image) = output.proxy.take() {
                    cx.drop_image(image, None);
                }
            }
        }
        self.state = state;
        cx.notify();
    }
}

const AMBER: u32 = 0xffad72;
const MINT: u32 = 0x73dfb6;
const MUTED: u32 = 0xa2b5c8;

fn panel(title: String, accent: u32) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .gap_2()
        .p_5()
        .rounded_lg()
        .bg(rgb(0x1a2532))
        .child(div().text_color(rgb(accent)).child(title))
}

impl Snapshot {
    fn has_mark(&self, mark: [u64; 3]) -> bool {
        self.latest_mark == Some(mark)
            || self
                .shared_marks
                .as_ref()
                .is_some_and(|all| all.contains(&mark))
    }
    fn parent_label(&self, grade: &Grade) -> String {
        let Some(parent) = &grade.parent else {
            return "Parent unavailable".into();
        };
        match self
            .inputs
            .iter()
            .flatten()
            .find(|input| &input.flow == parent)
        {
            Some(input) => format!("Parent {}  ·  {parent}", self.camera(&input.source)),
            None => format!("Parent  ·  {parent}"),
        }
    }

    fn camera(&self, id: &str) -> &'static str {
        match self
            .inputs
            .iter()
            .position(|i| i.as_ref().is_some_and(|i| i.source == id))
        {
            Some(0) => "A",
            Some(1) => "B",
            _ => "?",
        }
    }

    fn bus(
        &self,
        title: &str,
        colour: u32,
        picture: Option<&Picture>,
        queued: Option<&Queued>,
        cut: Option<&Route>,
        output: Option<&output::Report>,
    ) -> gpui::Div {
        let mut card = panel(title.into(), colour);
        if let Some(report) = output {
            card = card.child(report.view());
        }
        if let Some(route) = cut {
            card = card.child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                "Feed cut to {} at {}   ·   in {} ticks",
                self.camera(&route.source),
                route.at,
                route.at - self.inspection.tick
            )));
        }
        if let Some(shot) = queued {
            card = card.child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                "Next: {} {} at {}   ·   in {} ticks",
                self.camera(&shot.source),
                shot.speed,
                shot.at,
                shot.at - self.inspection.tick
            )));
            if let Some(state) = &shot.first_delivery {
                let colour = match state.as_str() {
                    "ready" => MINT,
                    "recorded" | "reading" if shot.at - self.inspection.tick > 1 => MUTED,
                    _ => AMBER,
                };
                let buffer = match shot.buffered_ticks() {
                    Ok(Some(n)) => format!("   ·   {n}/{} ticks buffered", shot.finish - shot.at),
                    _ => String::new(),
                };
                card = card.child(div().text_sm().text_color(rgb(colour)).child(format!(
                    "Source [{}, {})   ·   first Grain {state}{buffer}",
                    shot.start, shot.end
                )));
            }
        }
        let Some(p) = picture else {
            return card.child("Scheduled black");
        };
        let state = p.grain.state();
        let mode = p.insert.as_ref().map_or("feed", |i| i.speed.as_str());
        let mut card = card
            .child(div().text_base().child(format!(
                "Scheduled {}   ·   {} source tick {}",
                self.inspection.tick,
                self.camera(&p.grain.source),
                p.grain.source_tick
            )))
            .child(format!("{mode}   ·   {state}"));
        if let Some(feed) = &p.underlying {
            card = card.child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                "Under insert: {}  ·  tick {}  ·  {}",
                self.camera(&feed.source),
                feed.source_tick,
                feed.state()
            )));
        }
        match &p.return_point {
            None => card,
            Some(r) => {
                if r.output_grain.is_none() {
                    return card.child(
                        div()
                            .text_color(rgb(AMBER))
                            .child("Return outside clock range"),
                    );
                }
                let target = r.source.as_ref().map_or("black", |s| self.camera(s));
                let mut card = card.child(format!(
                    "Return to {target} at {}  ·  {} ticks left",
                    r.at, r.remaining_ticks
                ));
                if let (Some(feed), Some(alt)) = (&r.feed, &r.alternate) {
                    card = card.child(format!(
                        "{}: {}   /   {}: {}",
                        self.camera(&feed.source),
                        feed.state(),
                        self.camera(&alt.source),
                        alt.state()
                    ));
                }
                if let Some(reason) = &r.cut_blocked_by {
                    card.child(
                        div()
                            .text_color(rgb(AMBER))
                            .child(format!("Cut blocked: {reason}")),
                    )
                } else {
                    card
                }
            }
        }
    }

    fn view(&self, narrow: bool) -> gpui::Div {
        let s = &self.inspection;
        let mut buses = div().flex().gap_3().child(self.bus(
            "PROGRAMME",
            AMBER,
            s.programme.as_ref(),
            self.next_programme.as_ref(),
            self.programme_cut.as_ref(),
            self.programme_output.as_ref(),
        ));
        if self.inputs[1].is_some() {
            buses = buses.child(self.bus(
                "PREVIEW",
                MINT,
                s.preview.as_ref(),
                self.next_preview.as_ref(),
                self.preview_cut.as_ref(),
                self.preview_output.as_ref(),
            ));
        }
        let mut storage = div().flex().gap_3();
        for input in self.inputs.iter().flatten() {
            let p = &input.pressure;
            let mut card = panel(
                format!("STORAGE   /   {}", self.camera(&input.source)),
                MUTED,
            )
            .child(div().text_sm().child(input.flow.clone()));
            if let Some((line, blocked)) = p.ingest() {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(rgb(if blocked { AMBER } else { MUTED }))
                        .child(line),
                );
            }
            if self.delay > 0 {
                card = card.child(format!("{} continuous feed frames", input.feed_frames()));
                if let Some(gap) = &input.feed_break {
                    card = card.child(div().text_sm().text_color(rgb(MUTED)).child(gap.label()));
                }
                if input.cue_frames() < input.feed_frames() {
                    card = card.child(div().text_sm().text_color(rgb(AMBER)).child(format!(
                        "Disk budget covers the last {} feed frames",
                        input.cue_frames()
                    )));
                }
            }
            if let Some(grade) = &input.grade {
                let colour = if grade.parent.is_some() && grade.process_list.is_some() {
                    MINT
                } else {
                    AMBER
                };
                let process = grade
                    .process_list
                    .as_deref()
                    .unwrap_or("ProcessList unavailable");
                card = card
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(colour))
                            .child(format!("{}  ·  {process}", grade.label())),
                    )
                    .child(div().text_sm().child(self.parent_label(grade)))
                    .when_some(grade.mode(), |card, mode| {
                        card.child(
                            div()
                                .text_sm()
                                .child(format!("Declared output: {}", mode.token())),
                        )
                    });
            }
            if let Some(h) = &input.capture {
                let latest = h
                    .newest_recorded
                    .map_or_else(|| "—".into(), |n| n.to_string());
                card = card
                    .child(format!("{} recorded   ·   newest {latest}", h.recorded))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(if h.consecutive_gaps > 0 { AMBER } else { MUTED }))
                            .child(h.gap_line()),
                    )
                    .when_some(h.intervals(), |card, line| {
                        card.child(div().text_sm().text_color(rgb(MUTED)).child(line))
                    });
            }
            if let Some(pending) = &p.first_unready {
                if let Some(b) = &p.backlog {
                    card = card.child(div().text_sm().child(format!(
                        "Awaiting delivery   ·   {} overdue   ·   {} due now   ·   {} ahead",
                        b.overdue, b.due, b.upcoming
                    )));
                }
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(rgb(if pending.deadline <= s.tick {
                            AMBER
                        } else {
                            MUTED
                        }))
                        .child(pending.label(s.tick)),
                );
            }
            if let Some(read) = p.blocked_read.as_ref().or(p.next_prefetch.as_ref()) {
                if let Some(q) = &p.read_queue {
                    let short = p.free_read_buffers.is_some_and(|free| q.hard > free);
                    let urgent = q.due_or_overdue.unwrap_or_default();
                    let due = if urgent > 0 {
                        format!("   ·   {urgent} due or overdue")
                    } else {
                        String::new()
                    };
                    card = card.child(
                        div()
                            .text_sm()
                            .text_color(rgb(if short || urgent > 0 { AMBER } else { MUTED }))
                            .child(format!(
                                "Queued reads   ·   {} with deadlines{due}   ·   {} best effort",
                                q.hard, q.best_effort
                            )),
                    );
                }
                let blocked = p.blocked_read.is_some();
                let label = if blocked {
                    "Waiting for read buffer"
                } else {
                    "Next eligible read"
                };
                let due = read
                    .deadline
                    .map_or_else(|| "best effort".into(), |tick| format!("deadline {tick}"));
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(rgb(if blocked { AMBER } else { MUTED }))
                        .child(format!(
                            "{label}   ·   tick {}   ·   {due}",
                            read.source_tick
                        )),
                );
                if let Some(line) = p.release_label() {
                    card = card.child(div().text_sm().text_color(rgb(AMBER)).child(line));
                }
            }
            storage = storage.child(
                card.child(format!(
                    "{} additional frames protectable",
                    p.additional_frames
                ))
                .child(format!(
                    "Hold only {}   ·   Demand only {}",
                    p.held_only, p.demanded_only
                ))
                .child(format!(
                    "Both {}   ·   Draining only {}",
                    p.held_and_demanded, p.io_only
                ))
                .child(format!(
                    "{}Reading {}   Ready {}   Retired {}   Failed {}",
                    p.free_read_buffers
                        .map_or(String::new(), |n| format!("Free {n}   ")),
                    p.reading,
                    p.ready,
                    p.retired,
                    p.failed
                )),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.session_totals())
            .when_some(self.io_timing.as_ref(), |el, io| el.children(io.history()))
            .when_some(self.ingest.as_ref(), |el, timing| {
                el.child(div().text_sm().child(timing.budget(self.delay)))
            })
            .child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                "Epoch {}    /    Next scheduled tick {}",
                s.epoch, s.tick
            )))
            .when_some(verify::alignment(self), |row, (line, aligned)| {
                row.child(
                    div()
                        .text_sm()
                        .text_color(rgb(if aligned { MINT } else { AMBER }))
                        .child(line),
                )
            })
            .when_some(self.latest_mark, |row, [start, end, until]| {
                row.child(format!(
                    "Latest shared mark {}   ·   expires in {} at tick {until}",
                    operator::pictures(start, end),
                    operator::seconds(until - s.tick)
                ))
            })
            .child(buses.when(narrow, |el| el.flex_col()))
            .child(storage.when(narrow, |el| el.flex_col()))
    }
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let layout = operator::Layout::new(window.viewport_size());
        let stale = self.remote.as_ref().is_some_and(remote::Progress::stale);
        if !stale
            && self.role == Role::Replay
            && let Some(review) = &mut self.reviewing
        {
            review.present();
        }
        if let Some(c) = &mut self.controls {
            c.bind_keys(self.state.as_ref().ok().filter(|_| {
                self.role == Role::Replay
                    && !stale
                    && self.reviewing.as_ref().is_none_or(samples::Review::can_cue)
            }));
        }
        let root = div()
            .id("desk")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::role_key))
            .on_key_up(cx.listener(|desk, event: &gpui::KeyUpEvent, _, _| {
                desk.keys_down.remove(&event.keystroke.key);
            }))
            .size_full()
            .bg(rgb(0x0e151e))
            .text_color(rgb(0xebf1f8))
            .flex()
            .flex_col()
            .gap_5()
            .p_6()
            .when(layout.compact, |root| root.gap_3().p_4())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_3()
                    .justify_between()
                    .items_center()
                    .text_lg()
                    .when(layout.compact, |bar| bar.text_base())
                    .text_color(rgb(
                        if stale
                            || self
                                .remote
                                .as_ref()
                                .is_some_and(remote::Progress::age_warning)
                        {
                            AMBER
                        } else {
                            0xebf1f8
                        },
                    ))
                    .child(if self.offline {
                        "DMF   /   Saved snapshot   ·   OFFLINE".to_owned()
                    } else if let Some(progress) = &self.remote {
                        format!("DMF   /   {}", progress.label())
                    } else {
                        "DMF   /   Local desk".to_owned()
                    })
                    .child(self.role_bar(layout.compact, cx)),
            );
        let root = match self.controls.as_ref().filter(|_| self.role == Role::Replay) {
            Some(c) if !stale && self.reviewing.is_some() => root.children(c.last_result()),
            Some(c) => root.child(c.view(
                self.state.as_ref().ok().filter(|_| !stale),
                &self.samples,
                cx,
            )),
            None => root.children(
                self.controls
                    .as_ref()
                    .and_then(preview::Controls::last_result),
            ),
        };
        let root = root.when(self.role == Role::Engineering && !stale, |root| {
            root.children(
                self.state
                    .as_ref()
                    .ok()
                    .and_then(Snapshot::engineering_alert),
            )
        });
        match &self.state {
            Ok(s) => root.child(
                div()
                    .id(self.role.name())
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .child(match self.role {
                        Role::Replay => match &self.reviewing {
                            Some(review) if !stale => {
                                review.view(s, self.controls.as_ref(), layout, cx)
                            }
                            _ => s.operator(
                                stale,
                                self.controls.as_ref().and_then(|c| c.pinned_mark(s)),
                                layout,
                            ),
                        },
                        Role::Director => s.director(stale, layout),
                        Role::Engineering => div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .when_some(
                                self.remote.as_ref().and_then(remote::Progress::delivery),
                                |el, (label, warn)| {
                                    el.child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(if warn { AMBER } else { MUTED }))
                                            .child(label),
                                    )
                                },
                            )
                            .when(stale, |el| {
                                el.child(
                                    div()
                                        .text_color(rgb(AMBER))
                                        .child(self.remote.as_ref().unwrap().diagnostic()),
                                )
                            })
                            .child(if stale {
                                s.operator(true, None, layout)
                            } else {
                                s.view(window.viewport_size().width < px(800.))
                            }),
                    }),
            ),
            Err(message) => root.child(div().text_color(rgb(AMBER)).child(message.clone())),
        }
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(target_os = "linux")]
    if let [flag, path] = args.as_slice()
        && flag == "--decide-local"
    {
        return decision::run(path.as_ref());
    }
    if let [mode, rest @ ..] = args.as_slice()
        && (mode == "--cameras" || mode == "--check-cameras")
    {
        return remote::cameras::start(rest, mode == "--check-cameras", expected_epoch()?);
    }
    if let [flag, host, path, count, rest @ ..] = args.as_slice()
        && flag == "--measure-remote"
    {
        let cadence = match rest {
            [] => remote::Cadence::Normal,
            [rate] if let Some(cadence) = remote::Cadence::parse(rate) => cadence,
            _ => anyhow::bail!("expected --measure-remote HOST SESSION COUNT [--50fps|--align50]"),
        };
        return remote::Remote::new(
            host.to_str().unwrap_or_default(),
            path.to_str().unwrap_or_default(),
        )?
        .measure(
            count.to_str().unwrap_or_default().parse()?,
            expected_epoch()?,
            cadence,
        );
    }
    if let [flag, rest @ ..] = args.as_slice()
        && flag == "--pipeline"
    {
        return pipeline::run(rest);
    }
    if let [flag, host, path, rest @ ..] = args.as_slice()
        && flag == "--check-remote"
        && (rest.is_empty() || matches!(rest,[arg] if arg=="--preview"))
    {
        return remote::Remote::new(
            host.to_str().unwrap_or_default(),
            path.to_str().unwrap_or_default(),
        )?
        .check(!rest.is_empty(), expected_epoch()?);
    }
    if let [flag, host, path, rest @ ..] = args.as_slice()
        && flag == "--review"
    {
        let remote = remote::Remote::new(
            host.to_str().unwrap_or_default(),
            path.to_str().unwrap_or_default(),
        )?;
        return review::open(remote, rest);
    }
    if let [flag, clf, path, rest @ ..] = args.as_slice()
        && flag == "--verify-grade"
        && (rest.is_empty() || matches!(rest,[mode] if mode=="--png" || mode=="--json"))
    {
        return verify::run(
            clf.as_ref(),
            path.as_ref(),
            rest.first().and_then(|m| m.to_str()),
        );
    }
    if let [flag, reference, candidate, rest @ ..] = args.as_slice()
        && flag == "--diff"
        && (rest.is_empty() || matches!(rest,[mode] if mode=="--png"))
    {
        return compare::diff(reference.as_ref(), candidate.as_ref(), !rest.is_empty());
    }
    if let [flag, path, mode] = args.as_slice()
        && flag == "--snapshot"
        && let Some(panel) = compare::Panel::parse(mode)
    {
        return saved::export(path.as_ref(), panel);
    }
    if let [flag, clf, frame, mode] = args.as_slice()
        && flag == "--compare"
        && let Some(panel) = compare::Panel::parse(mode)
    {
        return compare::export(clf.as_ref(), frame.as_ref(), panel);
    }
    if let [flag, clf, frame] = args.as_slice()
        && flag == "--compare"
    {
        return compare::open(clf.as_ref(), frame.as_ref());
    }
    let (requested, args) = Role::startup(&args)?;
    let (args, cadence) = match args {
        [flag, _, _, extra @ .., rate]
            if flag == "--remote"
                && (extra.is_empty() || matches!(extra,[p] if p=="--preview"))
                && let Some(cadence) = remote::Cadence::parse(rate) =>
        {
            (&args[..args.len() - 1], cadence)
        }
        _ => (args, remote::Cadence::Normal),
    };
    let (session, snapshot, edit) = match args {
        [flag, host, path, extra @ ..]
            if (flag == "--remote" || flag == "--remote-still")
                && (extra.is_empty()
                    || matches!(extra,[mode] if mode=="--png" || (flag=="--remote" && mode=="--preview"))) =>
        {
            let remote = std::sync::Arc::new(remote::Remote::new(
                host.to_str()
                    .ok_or_else(|| anyhow::anyhow!("invalid host"))?,
                path.to_str()
                    .ok_or_else(|| anyhow::anyhow!("invalid path"))?,
            )?);
            let still = flag == "--remote-still";
            if extra.first().is_some_and(|m| m == "--png") {
                let s = if still {
                    remote.still()?
                } else {
                    let expected = expected_epoch()?;
                    let s = remote.sample()?;
                    s.check_epoch(expected)?;
                    s
                };
                return remote::export(&s);
            }
            let snapshot = if still { Some(remote.still()?) } else { None };
            (
                Endpoint {
                    path: path.into(),
                    remote: Some(remote),
                },
                snapshot,
                !extra.is_empty(),
            )
        }
        [path] if !path.as_encoded_bytes().starts_with(b"--") => (
            Endpoint {
                path: path.into(),
                remote: None,
            },
            None,
            false,
        ),
        [flag, path] if flag == "--snapshot" => (
            Endpoint {
                path: PathBuf::new(),
                remote: None,
            },
            Some(saved::open(path.as_ref())?),
            false,
        ),
        [flag, path] if flag == "--preview" => (
            Endpoint {
                path: path.into(),
                remote: None,
            },
            None,
            true,
        ),
        _ => anyhow::bail!(
            "usage: replay-desk --pipeline\n       replay-desk --check-remote HOST SESSION [--preview]\n       replay-desk --measure-remote HOST SESSION COUNT [--50fps|--align50]\n       replay-desk (--cameras|--check-cameras) HOST SESSION [INPUT_DOMAIN]\n       replay-desk [--role replay|director|engineering] (--remote HOST SESSION [--preview] [--50fps|--align50] | --remote HOST SESSION --png | --remote-still HOST FILE.rpl [--png] | [--preview] SESSION | --snapshot FILE [--png|--waveform|--vectorscope])\n       replay-desk --review HOST DIRECTORY [TICK LEFT RIGHT | --cut CODE | --angles TICK --png] [--png] | --compare FILE.clf FRAME.v210 [--png|--waveform|--vectorscope] | --diff REFERENCE.v210 CANDIDATE.v210 [--png] | --verify-grade FILE.clf FILE.rpl [--png|--json]"
        ),
    };
    let expected = if snapshot.is_none() {
        expected_epoch()?
    } else {
        None
    };
    let role = requested.unwrap_or(if edit || session.remote.is_some() {
        Role::Replay
    } else {
        Role::Engineering
    });
    let previous = if role == Role::Replay {
        Role::Director
    } else {
        Role::Replay
    };
    let controls = edit.then(|| preview::Controls::new(session.clone()));
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx: &mut Context<Desk>| {
                    let focus = cx.focus_handle();
                    window.focus(&focus);
                    if let Some(snapshot) = snapshot {
                        return Desk {
                            keys_down: Default::default(),
                            state: Ok(snapshot),
                            offline: true,
                            role,
                            previous,
                            focus,
                            remote: None,
                            controls: None,
                            samples: Default::default(),
                            reviewing: None,
                        };
                    }
                    let remote = Some(remote::Progress::new(session.remote.is_some(), cadence));
                    {
                        cx.spawn(async move |this, cx| {
                            loop {
                                Timer::after(Duration::from_millis(50)).await;
                                if this
                                    .update(cx, |desk, cx| {
                                        desk.check_clock(cx);
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    if edit && session.remote.is_some() {
                        Desk::connect_preview(session.clone(), cx);
                    }
                    cx.spawn(async move |this, cx| {
                        let mut due = std::time::Instant::now();
                        loop {
                            let Ok(generation) = this.read_with(cx, |desk, _| {
                                desk.controls.as_ref().map(|c| c.generation)
                            }) else {
                                break;
                            };
                            let path = session.clone();
                            // Arm one request before GPUI paints the current
                            // picture. A slow redraw must not also postpone
                            // the timer. Never queue a second unconsumed reply.
                            let (start, reply, ready) = cx
                                .background_executor()
                                .spawn(async move {
                                    let wait =
                                        due.saturating_duration_since(std::time::Instant::now());
                                    if !wait.is_zero() {
                                        Timer::after(wait).await;
                                    }
                                    let start = std::time::Instant::now();
                                    let reply = path.sample();
                                    (start, reply, std::time::Instant::now())
                                })
                                .await;
                            let state = reply
                                .and_then(|s| {
                                    s.check_epoch(expected)?;
                                    Ok(s)
                                })
                                .map_err(|e| {
                                    format!(
                                        "Disconnected   /   {}   /   {e:#}",
                                        session.path.display()
                                    )
                                });
                            let interval = if state.is_err() {
                                Duration::from_secs(1)
                            } else if session.remote.is_some() {
                                cadence.next(
                                    state.as_ref().ok().and_then(|s| s.return_timing.as_ref()),
                                    start.elapsed(),
                                )
                            } else {
                                Duration::from_millis(250)
                            };
                            if this
                                .update(cx, |desk, cx| {
                                    // A receipt can supersede a picture taken
                                    // before the edit, never a link failure.
                                    if state.is_ok()
                                        && desk.controls.as_ref().map(|c| c.generation)
                                            != generation
                                    {
                                        return;
                                    }
                                    desk.replace(state, start, ready, cx);
                                })
                                .is_err()
                            {
                                break;
                            }
                            due = start + interval;
                        }
                    })
                    .detach();
                    Desk {
                        keys_down: Default::default(),
                        state: Err("Connecting…".into()),
                        offline: false,
                        role,
                        previous,
                        focus,
                        remote,
                        controls,
                        samples: Default::default(),
                        reviewing: None,
                    }
                })
            },
        )
        .expect("open replay monitor");
        cx.activate(true);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn buffered_duration_respects_repeats_and_rejects_contradictory_readiness() {
        let mut shot: super::Queued = serde_json::from_value(serde_json::json!({
            "source":"A","at":30,"finish":70,"speed":"quarter","start":4,"end":14,
            "first_delivery":"ready","ready_grains":2
        }))
        .unwrap();
        assert_eq!(shot.buffered_ticks().unwrap(), Some(8));
        shot.ready_grains = Some(0);
        assert!(shot.buffered_ticks().is_err());
        shot.ready_grains = Some(11);
        assert!(shot.buffered_ticks().is_err());
        shot.speed = "freeze".into();
        shot.ready_grains = Some(1);
        assert!(shot.buffered_ticks().is_err());
        shot.end = 5;
        assert_eq!(shot.buffered_ticks().unwrap(), Some(40));
        shot.ready_grains = None;
        assert_eq!(shot.buffered_ticks().unwrap(), None);
    }

    use super::*;

    #[test]
    fn blocked_read_distinguishes_kernel_ownership_from_scheduled_release() {
        let mut s = decode(include_bytes!("../monitor-example.json")).unwrap();
        let p = &mut s.inputs[0].as_mut().unwrap().pressure;
        p.free_read_buffers = Some(0);
        p.retired = 8;
        p.blocked_read = p.next_prefetch.take();
        assert!(p.release_label().unwrap().contains("I/O completion"));
        p.retired = 7;
        p.failed = 1;
        assert!(p.release_label().is_none()); // older snapshot
        p.next_read_release = Some((12, 1));
        for (due, label) in [
            (11, "after deadline"),
            (12, "at deadline"),
            (13, "before deadline"),
        ] {
            p.blocked_read.as_mut().unwrap().deadline = Some(due);
            assert!(p.release_label().unwrap().contains(label));
        }
    }

    #[test]
    fn capture_interruption_can_span_more_than_one_cause() {
        let mut data: serde_json::Value =
            serde_json::from_str(include_str!("../monitor-example.json")).unwrap();
        data["inputs"][0]["capture"] = serde_json::json!({
            "recorded":2,"newest_recorded":3,"gaps":5,"gap_runs":2,"longest_gap":3,
            "consecutive_gaps":3,"longest_gap_range":[4,7],"last_gap_range":[4,7],
            "last_run":{"start":6,"end":7,"cause":"disk"}
        });
        let s = decode(data.to_string().as_bytes()).unwrap();
        let h = s.inputs[0].as_ref().unwrap().capture.as_ref().unwrap();
        assert!(h.intervals().unwrap().contains("[4, 7)"));
        assert!(h.gap_line().contains("disk [6, 7)"));
        data["inputs"][0]["capture"]["last_run"]["end"] = 6.into();
        assert!(decode(data.to_string().as_bytes()).is_err());
    }

    #[test]
    fn ingest_distinguishes_a_rolling_ring_from_backpressure() {
        let mut s = decode(include_bytes!("../monitor-example.json")).unwrap();
        let p = &mut s.inputs[0].as_mut().unwrap().pressure;
        assert!(p.ingest().unwrap().0.contains("empty slots"));
        p.empty = 0;
        let (line, blocked) = p.ingest().unwrap();
        assert!(!blocked && line.contains("reusable tick 0"));
        p.oldest_evictable = None;
        assert!(p.ingest().unwrap().1);
        p.free_write_buffers = Some(0);
        assert!(p.ingest().unwrap().0.contains("waiting for write buffer"));
    }

    #[test]
    fn feed_history_must_end_at_the_elapsed_edge() {
        let mut data: serde_json::Value =
            serde_json::from_str(include_str!("../monitor-example.json")).unwrap();
        data["inputs"][0]["protectable_feed_frames"] = 0.into();
        for range in [[0, 3], [0, 5], [4, 4], [7, 4]] {
            data["inputs"][0]["feed_range"] = serde_json::json!(range);
            assert!(decode(data.to_string().as_bytes()).is_err());
        }
        data["inputs"][0]["feed_range"] = serde_json::Value::Null;
        data["inputs"][1]["protectable_feed_frames"] = 5.into();
        assert!(decode(data.to_string().as_bytes()).is_err());
        data["inputs"][1]
            .as_object_mut()
            .unwrap()
            .remove("protectable_feed_frames");
        let s = decode(data.to_string().as_bytes()).unwrap();
        assert_eq!(s.inputs[0].as_ref().unwrap().feed_frames(), 0);
        assert_eq!(s.inputs[1].as_ref().unwrap().feed_frames(), 4);
        assert_eq!(s.inputs[1].as_ref().unwrap().cue_frames(), 4);
    }

    #[test]
    fn saved_monitor_distinguishes_capture_gaps_from_future_picture() -> Result<()> {
        let s = decode(include_bytes!("../monitor-example.json"))?;
        let i = &s.inspection;
        assert_eq!(i.programme.as_ref().unwrap().grain.state(), "disk gap");
        let preview = i.preview.as_ref().unwrap();
        assert_eq!(preview.underlying.as_ref().unwrap().state(), "input gap");
        let r = preview.return_point.as_ref().unwrap();
        let feed = r.feed.as_ref().unwrap();
        assert_eq!(s.camera(&feed.source), "B");
        let grade = s.inputs[1].as_ref().unwrap().grade.as_ref().unwrap();
        assert_eq!(grade.label(), "CLF LUT33");
        assert!(s.parent_label(grade).starts_with("Parent A "));
        assert!(s.inputs[0].as_ref().unwrap().grade.is_none());
        assert_eq!(feed.state(), "awaiting capture");
        let pressure = &s.inputs[1].as_ref().unwrap().pressure;
        assert_eq!(pressure.first_unready.as_ref().unwrap().source_tick, 4);
        assert!(
            pressure
                .first_unready
                .as_ref()
                .unwrap()
                .label(10)
                .contains("input gap")
        );
        assert_eq!(pressure.next_prefetch.as_ref().unwrap().source_tick, 5);
        assert!(
            s.inputs[0]
                .as_ref()
                .unwrap()
                .capture
                .as_ref()
                .unwrap()
                .gap_line()
                .contains("resumed")
        );
        Ok(())
    }
}
