//! A single Linux rehearsal decision. Never infer playout from a send.
use crate::{AMBER, MINT, MUTED};
use anyhow::{Result, ensure};
use gpui::{
    Application, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size,
};
use serde::Deserialize;
mod comparison;
mod coverage;
mod mark;
use std::{
    io::ErrorKind,
    os::unix::{fs::MetadataExt, net::UnixDatagram},
    path::{Path, PathBuf},
    time::Duration,
};

fn now() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000 + t.tv_nsec as u64 / 1000
}

#[test]
fn local_offer_checks_every_shot_before_display() {
    let mut o = Offer {
        comparison: None,
        held: 255,
        dispatch_grain: 501,
        deadline_mono_us: 5_000_001,
        entry: 547,
        outputs: 70,
        first_change: 612,
        previous: (1, 552, 5),
        requested: (1, 552, 5),
        previous_second: Some((616, 0)),
        requested_second: Some((612, 7)),
    };
    assert!(o.valid(1));
    assert_eq!(o.prompt(2_500_001), ("Decide in 2.5 s".into(), MINT));
    assert_eq!(o.prompt(99_999), ("Decide in <0.1 s".into(), AMBER));
    assert_eq!(o.prompt(950_000).1, AMBER);
    assert!(!o.valid(0) && !o.valid(5_000_001));
    assert_eq!(o.shots(true), "B  →  F at 0.10 s  →  H at 1.30 s");
    assert_eq!((o.angle(false, 612), o.angle(true, 612)), ('F', 'H'));
    assert_eq!(
        o.change_summary(),
        "1.30 s   ·   F → H for 80 ms   ·   A → H for 20 ms"
    );
    o.requested_second = Some((612, 0));
    assert_eq!(o.change_summary(), "1.30 s   ·   F → A for 80 ms");
    o.requested = (1, 551, 5);
    o.first_change = 551;
    assert_eq!(
        o.change_summary(),
        "0.08 s   ·   B → F for 20 ms   ·   80 ms changed later"
    );
    o.requested = (1, 552, 5);
    o.first_change = 612;
    o.requested_second = Some((612, 7));
    let mut packet = serde_json::json!({"source":120,"cameras":[5,7],"jpeg_base64":[null,"!"]});
    o.comparison = Some(serde_json::from_value(packet.clone()).unwrap());
    assert!(o.valid(1));
    assert_eq!(o.entry_timing(1_500_000), None);
    packet["output_grain"] = 517.into();
    o.comparison = Some(serde_json::from_value(packet.clone()).unwrap());
    assert_eq!(
        o.entry_timing(1_500_000),
        Some("Entry scheduled in 0.5 s".into())
    );
    assert_eq!(o.entry_timing(980_000), Some("Scheduled entry now".into()));
    assert_eq!(
        o.change_timing(4_000_001),
        Some("Picture scheduled in 1.3 s".into())
    );
    assert_eq!(
        o.change_timing(5_300_001),
        Some("Picture scheduled in <0.1 s".into())
    );
    assert_eq!(
        o.change_timing(5_320_001),
        Some("Awaiting Programme return".into())
    );
    assert_eq!(
        o.entry_timing(400_000),
        Some("0.5 s past scheduled entry".into())
    );
    let mut with_gap = packet.clone();
    with_gap["mark"] = serde_json::json!([100, 125]);
    with_gap["first_missing"] = serde_json::json!([null, null, null, null, null, null, null, 100]);
    o.comparison = Some(serde_json::from_value(with_gap.clone()).unwrap());
    assert!(!o.valid(1));
    o.held = 127;
    assert!(o.valid(1));
    assert_eq!(
        o.prompt(2_500_000),
        ("Take unavailable · K to keep · 2.5 s".into(), AMBER)
    );
    assert_eq!(o.hq_warning("H"), "HQ gap: H #100");
    with_gap["first_missing"][7] = 125.into();
    o.comparison = Some(serde_json::from_value(with_gap).unwrap());
    assert!(!o.valid(1));
    o.held = 255;
    packet["cameras"] = serde_json::json!([7, 5]);
    o.comparison = Some(serde_json::from_value(packet.clone()).unwrap());
    assert!(!o.valid(1));
    packet["cameras"] = serde_json::json!([5, 7]);
    packet["source"] = 547.into();
    o.comparison = Some(serde_json::from_value(packet).unwrap());
    assert!(!o.valid(1));
    o.comparison = None;
    assert!(o.missing(true).is_empty());
    o.held = 127;
    assert_eq!(o.missing(true), "H");
    assert!(o.missing(false).is_empty());
    o.held = 254;
    assert_eq!(o.missing(false), "A");
    assert!(o.missing(true).is_empty());
    assert_eq!(o.exposure(false), Some((69, 1)));
    assert_eq!(
        o.prompt(2_500_000),
        ("Keep risks black · 2.5 s to decide".into(), AMBER)
    );
    assert_eq!(o.exposure(true), None);
    o.held = 255 ^ (1 << 5);
    assert_eq!(o.exposure(false), Some((5, 64)));
    assert_eq!(
        o.prompt(2_500_000),
        ("Black risk · Take unavailable · 2.5 s".into(), AMBER)
    );
    assert_eq!(o.exposure(true), Some((5, 60)));
    o.requested_second = Some((612, 1));
    o.held = 255 ^ (1 << 1);
    assert_eq!(o.exposure(true), Some((0, 10)));
    assert_eq!(o.missing(true), "B");
    o.requested_second = Some((612, 7));
    o.held = 0;
    assert_eq!(o.missing(true), "BFH");
    o.first_change = 616;
    assert!(!o.valid(1));
    o.requested_second = Some((616, 7));
    assert!(o.valid(1));
    for last in [
        None,
        Some((616, 5)),
        Some((616, 8)),
        Some((617, 2)),
        Some((616, 0)),
    ] {
        o.requested_second = last;
        assert!(!o.valid(1));
    }
    o.entry = u64::MAX;
    assert!(!o.valid(1));
}

type Cut = (u8, u64, u8);

#[derive(Deserialize)]
struct Offer {
    comparison: Option<comparison::Pair>,
    held: u8,
    dispatch_grain: u64,
    deadline_mono_us: u64,
    first_change: u64,
    entry: u64,
    outputs: u64,
    previous: Cut,
    requested: Cut,
    previous_second: Option<(u64, u8)>,
    requested_second: Option<(u64, u8)>,
}

impl Offer {
    // The stills show only the first change. Show the extent of that
    // exact substitution and account for changes beyond it, including
    // edits that rejoin the old schedule between two changed shots.
    fn change_summary(&self) -> String {
        let end = self.entry + self.outputs;
        let pair = |i| (self.angle(false, i), self.angle(true, i));
        let first = self.first_change;
        let (a, b) = pair(first);
        let boundary = (first + 1..end).find(|&i| pair(i) != (a, b)).unwrap_or(end);
        let mut line = format!(
            "{:.2} s   ·   {a} → {b} for {} ms",
            (first - self.entry) as f64 / 50.,
            (boundary - first) * 20
        );
        if boundary < end {
            let (x, y) = pair(boundary);
            if x != y && (boundary..end).all(|i| pair(i) == (x, y)) {
                line.push_str(&format!(
                    "   ·   {x} → {y} for {} ms",
                    (end - boundary) * 20
                ));
            } else {
                let count = (boundary..end)
                    .filter(|&i| self.angle(false, i) != self.angle(true, i))
                    .count();
                if count > 0 {
                    line.push_str(&format!("   ·   {} ms changed later", count * 20));
                }
            }
        }
        line
    }
    fn hq_warning(&self, missing: &str) -> String {
        if let [id] = missing.as_bytes()
            && let Some(tick) = self.comparison.as_ref().and_then(|p| p.gap(id - b'A'))
        {
            return format!("HQ gap: {missing} #{tick}");
        }
        format!("HQ missing: {missing}")
    }
    // Count presentations, including repeats and any return to an
    // earlier angle. A missing mark disqualifies the entire angle.
    fn exposure(&self, new: bool) -> Option<(u64, u64)> {
        let mut gaps = (0..self.outputs).filter(|&i| {
            let id = self.angle(new, self.entry + i) as u8 - b'A';
            self.held & (1 << id) == 0
        });
        Some((gaps.next()?, 1 + gaps.count() as u64))
    }

    // Only a clock estimate. An operator can still revise a later shot
    // after scheduled entry, even without any returned pictures yet.
    fn entry_timing(&self, left: u64) -> Option<String> {
        let output = self.comparison.as_ref()?.output_grain?;
        let lead = output.checked_sub(self.dispatch_grain)?;
        let until_change = left + lead * 20_000;
        let elapsed = (self.first_change - self.entry) * 20_000;
        let tenths = until_change.abs_diff(elapsed) / 100_000;
        let seconds = tenths as f64 / 10.;
        Some(if tenths == 0 {
            "Scheduled entry now".into()
        } else if until_change > elapsed {
            format!("Entry scheduled in {seconds:.1} s")
        } else {
            format!("{seconds:.1} s past scheduled entry")
        })
    }
    fn change_at(&self) -> Option<u64> {
        let lead = self
            .comparison
            .as_ref()?
            .output_grain?
            .checked_sub(self.dispatch_grain)?;
        self.deadline_mono_us.checked_add(lead.checked_mul(20_000)?)
    }

    fn change_timing(&self, clock: u64) -> Option<String> {
        let left = self.change_at()?.saturating_sub(clock);
        Some(if left == 0 {
            "Awaiting Programme return".into()
        } else {
            format!("Picture scheduled in {}", Self::countdown(left))
        })
    }

    // Rounding up gives the operator time they may not have.
    fn countdown(left: u64) -> String {
        if left < 100_000 {
            "<0.1 s".to_string()
        } else {
            format!("{}.{} s", left / 1_000_000, (left / 100_000) % 10)
        }
    }
    fn prompt(&self, left: u64) -> (String, u32) {
        let time = Self::countdown(left);
        match (
            !self.missing(false).is_empty(),
            !self.missing(true).is_empty(),
        ) {
            (true, true) => (format!("Black risk · Take unavailable · {time}"), AMBER),
            (true, false) => (format!("Keep risks black · {time} to decide"), AMBER),
            (false, true) => (format!("Take unavailable · K to keep · {time}"), AMBER),
            (false, false) => (
                format!("Decide in {time}"),
                if left < 1_000_000 { AMBER } else { MINT },
            ),
        }
    }

    fn guidance(&self, enabled: bool, risk: bool) -> String {
        if (enabled || risk)
            && let Some((first, count)) = self.exposure(false)
        {
            let choice = if risk { "Selected edit" } else { "Keep" };
            let action = if risk {
                "Check Programme."
            } else if self.exposure(true).is_none() {
                "Take avoids this risk."
            } else {
                "Take unavailable."
            };
            return format!(
                "{choice}: black risk totals {} ms · First at {:.2} s. {action}",
                count * 20,
                first as f64 / 50.
            );
        }
        if enabled && self.exposure(true).is_some() {
            "Take disabled. The proposed edit needs complete HQ on every angle."
        } else if enabled {
            "No reply keeps the original edit. A take requires complete HQ."
        } else {
            "Check Programme and the independent return in the rehearsal report."
        }
        .into()
    }

    fn missing(&self, new: bool) -> String {
        let ((a, _, b), last) = if new {
            (self.requested, self.requested_second)
        } else {
            (self.previous, self.previous_second)
        };
        [a, b]
            .into_iter()
            .chain(last.map(|(_, c)| c).filter(|&c| c != a))
            .filter(|&id| self.held & (1 << id) == 0)
            .map(|id| char::from(b'A' + id))
            .collect()
    }
    fn valid(&self, clock: u64) -> bool {
        let Some(end) = self.entry.checked_add(self.outputs) else {
            return false;
        };
        let valid = |(a, at, b): Cut, last: Option<(u64, u8)>| {
            a < 8
                && b < 8
                && a != b
                && self.entry < at
                && at < end
                && last.is_none_or(|(k, c)| at < k && k < end && c < 8 && c != b)
        };
        self.dispatch_grain > 0
            && (2..=200).contains(&self.outputs)
            && (1..=5_000_000).contains(&self.deadline_mono_us.saturating_sub(clock))
            && self.previous_second.is_some() == self.requested_second.is_some()
            && valid(self.previous, self.previous_second)
            && valid(self.requested, self.requested_second)
            && (self.entry..end).find(|&i| self.angle(false, i) != self.angle(true, i))
                == Some(self.first_change)
            && self
                .comparison
                .as_ref()
                .is_none_or(|pair| pair.matches(self))
    }

    fn angle(&self, new: bool, i: u64) -> char {
        let ((a, at, b), last) = if new {
            (self.requested, self.requested_second)
        } else {
            (self.previous, self.previous_second)
        };
        let id = if i < at {
            a
        } else if let Some((_, c)) = last.filter(|(k, _)| i >= *k) {
            c
        } else {
            b
        };
        char::from(b'A' + id)
    }

    fn shots(&self, new: bool) -> String {
        (self.entry..self.entry + self.outputs)
            .filter(|&i| i == self.entry || self.angle(new, i) != self.angle(new, i - 1))
            .map(|i| {
                if i == self.entry {
                    self.angle(new, i).to_string()
                } else {
                    format!(
                        "{} at {:.2} s",
                        self.angle(new, i),
                        (i - self.entry) as f64 / 50.
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("  →  ")
    }
}

struct Endpoint {
    socket: UnixDatagram,
    path: PathBuf,
    identity: (u64, u64),
}

impl Endpoint {
    fn bind(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute()
                && path.parent().is_some_and(|p| p
                    .metadata()
                    .is_ok_and(|m| m.is_dir() && m.mode() & 0o077 == 0)),
            "use an absolute socket path in a private directory (mode 0700)"
        );
        let socket = UnixDatagram::bind(path)?;
        let m = path.symlink_metadata()?;
        let endpoint = Self {
            socket,
            path: path.to_owned(),
            identity: (m.dev(), m.ino()),
        };
        endpoint.socket.set_nonblocking(true)?;
        Ok(endpoint)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == self.identity)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Waiting,
    Open,
    Sent(bool),
    Confirmed(bool, &'static str, u32),
    Done(&'static str, u32),
}

impl State {
    fn receipt(self, packet: &[u8], grain: u64) -> Self {
        let matches = |action: &str| packet == format!("{action} {grain}").as_bytes();
        match self {
            Self::Sent(true) if matches("accepted") => {
                Self::Confirmed(true, "Recut accepted", MINT)
            }
            Self::Sent(false) if matches("kept") => {
                Self::Confirmed(false, "Original edit retained", MINT)
            }
            Self::Sent(true) if matches("unheld") => {
                Self::Confirmed(false, "Missing HQ · Original retained", AMBER)
            }
            _ if matches("late") => Self::Confirmed(false, "Too late · Original retained", AMBER),
            Self::Open if matches("kept") => {
                Self::Confirmed(false, "No decision · Original retained", AMBER)
            }
            _ if matches("kept") => Self::Confirmed(false, "Original retained", AMBER),
            _ => Self::Done("Unconfirmed · Check the report", AMBER),
        }
    }
}

#[test]
fn sent_is_never_treated_as_accepted_without_matching_receipt() {
    let take = State::Sent(true);
    assert!(matches!(
        take.receipt(b"accepted 123", 123),
        State::Confirmed(true, ..)
    ));
    assert!(matches!(
        take.receipt(b"unheld 123", 123),
        State::Confirmed(false, ..)
    ));
    assert!(matches!(
        take.receipt(b"accepted 122", 123),
        State::Done(..)
    ));
    assert!(matches!(
        State::Sent(false).receipt(b"accepted 123", 123),
        State::Done(..)
    ));
    assert!(matches!(
        State::Open.receipt(b"kept 123", 123),
        State::Confirmed(false, ..)
    ));
}

struct View {
    mark: Option<mark::Mark>,
    coverage: Option<coverage::Coverage>,
    returned: Option<comparison::Return>,
    packet: Vec<u8>,
    endpoint: Endpoint,
    offer: Option<Offer>,
    state: State,
    focus: gpui::FocusHandle,
}

impl View {
    fn remaining(&self) -> u64 {
        self.offer
            .as_ref()
            .map_or(0, |o| o.deadline_mono_us.saturating_sub(now()))
    }

    fn choose(&mut self, take: bool, cx: &mut Context<Self>) {
        if self.state != State::Open || self.remaining() == 0 {
            return;
        }
        if take && !self.offer.as_ref().unwrap().missing(true).is_empty() {
            return;
        }
        let action = if take { "take" } else { "keep" };
        let grain = self.offer.as_ref().unwrap().dispatch_grain;
        self.state = if self
            .endpoint
            .socket
            .send(format!("{action} {grain}").as_bytes())
            .is_ok()
        {
            State::Sent(take)
        } else {
            State::Done("Send failed · Check the report", AMBER)
        };
        cx.notify();
    }

    fn receive(&mut self) -> State {
        let packet = &mut self.packet;
        let socket = &self.endpoint.socket;
        if let State::Confirmed(take, ..) = self.state {
            let offer = self.offer.as_ref().unwrap();
            let pair = offer.comparison.as_ref().unwrap();
            let waiting_sample = self.returned.is_none();
            let remaining = if waiting_sample {
                0
            } else {
                offer.entry + offer.outputs - 1 - offer.first_change
            };
            let bytes = match socket.recv(packet) {
                Ok(n) if n < packet.len() => Some(&packet[..n]),
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock
                        && pair
                            .until(offer)
                            .is_some_and(|t| now() < t + remaining * 20_000) =>
                {
                    return self.state;
                }
                _ => None,
            };
            if waiting_sample {
                let result =
                    bytes.and_then(|b| pair.received(offer.dispatch_grain, offer.held, take, b));
                self.returned = Some(result.unwrap_or_else(|| comparison::Return::unknown(take)));
            }
            if pair.insert_returns
                && (!waiting_sample || self.returned.as_ref().unwrap().sample.is_none())
            {
                let sample = self.returned.as_ref().and_then(|r| r.sample);
                let result = bytes.and_then(|b| {
                    coverage::Coverage::read(offer, take, pair.output_grain?, b, sample)
                });
                if !waiting_sample || result.is_some() {
                    self.coverage = Some(result.unwrap_or_else(coverage::Coverage::unknown));
                }
            }
            return self.state;
        }
        match socket.recv_from(packet) {
            Ok((n, address)) if self.state == State::Waiting => {
                if n < packet.len()
                    && let Some(peer) = address.as_pathname()
                    && mark::receive(&mut self.mark, &packet[..n], peer, now())
                {
                    return State::Waiting;
                }
                let Some(offer) = serde_json::from_slice::<Offer>(&packet[..n])
                    .ok()
                    .filter(|o| n < packet.len() && o.valid(now()))
                else {
                    return State::Done("Invalid or expired proposal", AMBER);
                };
                if address.as_pathname().is_none() || socket.connect_addr(&address).is_err() {
                    return State::Done("Cannot reach rehearsal", AMBER);
                }
                self.offer = Some(offer);
                State::Open
            }
            Ok((n, _)) => {
                let grain = self.offer.as_ref().unwrap().dispatch_grain;
                self.state.receipt(&packet[..n], grain)
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if self
                    .offer
                    .as_ref()
                    .is_some_and(|o| now() > o.deadline_mono_us + 500_000)
                {
                    State::Done("No receipt · Check the report", AMBER)
                } else {
                    self.state
                }
            }
            Err(_) => State::Done("Connection failed · Check the report", AMBER),
        }
    }

    fn listen(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut last_tenth = 0;
            let mut last_mark = None;
            loop {
                gpui::Timer::after(Duration::from_millis(20)).await;
                let running = this.update(cx, |v, cx| {
                    let before = v.state;
                    let sampled = v.returned.is_some();
                    v.state = v.receive();
                    // Distinguish the final fraction from an expired offer.
                    let pending = v.awaiting_change();
                    let left = pending
                        .and_then(Offer::change_at)
                        .map_or_else(|| v.remaining(), |t| t.saturating_sub(now()));
                    let tenth = left / 100_000 + u64::from(left > 0);
                    let mark = v.mark_version();
                    if before != v.state
                        || mark != last_mark
                        || sampled != v.returned.is_some()
                        || v.coverage.is_some()
                        || (v.state == State::Open || pending.is_some()) && tenth != last_tenth
                    {
                        cx.notify();
                    }
                    last_tenth = tenth;
                    last_mark = mark;
                    match v.state {
                        State::Done(..) => false,
                        State::Confirmed(..) => v.pending_return(),
                        _ => true,
                    }
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn awaiting_change(&self) -> Option<&Offer> {
        if self.returned.is_none() && self.pending_return() {
            self.offer.as_ref()
        } else {
            None
        }
    }

    fn pending_return(&self) -> bool {
        matches!(self.state, State::Confirmed(..))
            && self.offer.as_ref().is_some_and(|o| {
                o.comparison.as_ref().is_some_and(|p| {
                    p.until(o).is_some()
                        && (self.returned.is_none() || p.insert_returns && self.coverage.is_none())
                })
            })
    }
}

impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let left = self.remaining();
        let enabled = self.state == State::Open && left > 0;
        let (status, color) = match self.state {
            State::Waiting => self.mark_status(),
            State::Open if enabled => self.offer.as_ref().unwrap().prompt(left),
            State::Open => ("Decision window closed".into(), AMBER),
            State::Sent(take) => (
                format!(
                    "{} sent · Awaiting receipt",
                    if take { "Take" } else { "Keep" }
                ),
                MUTED,
            ),
            State::Confirmed(_, label, color) | State::Done(label, color) => (label.into(), color),
        };
        let (status, color) =
            if let Some(issue) = self.returned.as_ref().and_then(comparison::Return::issue) {
                (format!("{issue} · {status}"), AMBER)
            } else if self.coverage.as_ref().is_some_and(|c| c.warning) {
                (format!("Check replay · {status}"), AMBER)
            } else {
                (status, color)
            };
        let risk = matches!(self.state, State::Confirmed(false, ..))
            && self
                .offer
                .as_ref()
                .is_some_and(|o| !o.missing(false).is_empty());
        let entry = self
            .offer
            .as_ref()
            .filter(|_| enabled)
            .and_then(|o| o.entry_timing(left))
            .or_else(|| self.awaiting_change()?.change_timing(now()));
        let mut page = div()
            .size_full()
            .bg(rgb(0x0e1722))
            .text_color(rgb(0xf2f6fa))
            .flex()
            .flex_col()
            .p_6()
            .gap_4()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, e: &gpui::KeyDownEvent, _, cx| {
                if !e.is_held && e.keystroke.modifiers == Default::default() {
                    match e.keystroke.key.as_str() {
                        "m" => v.trigger(cx),
                        "t" => v.choose(true, cx),
                        "k" => v.choose(false, cx),
                        _ => {}
                    }
                }
            }))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .flex()
                    .justify_between()
                    .child("LOCAL REHEARSAL    /    REPLAY EDIT")
                    .when_some(entry, |el, text| el.child(text)),
            )
            .child(
                div()
                    .text_2xl()
                    .text_color(rgb(if risk { AMBER } else { color }))
                    .child(status),
            );
        if let Some(o) = &self.offer {
            let i = o.first_change;
            let at = (i - o.entry) as f64 / 50.;
            let detail = if let State::Confirmed(take, ..) = self.state {
                format!(
                    "At {at:.2} s into replay   ·   Camera {} selected",
                    o.angle(take, i)
                )
            } else {
                format!("Replay at {}", o.change_summary())
            };
            page = page.child(div().text_lg().child(detail));
            if let Some(pair) = &o.comparison {
                page = page.child(pair.render(
                    o,
                    self.returned.as_ref(),
                    enabled.then(|| o.missing(true).is_empty()),
                ));
            }
            for take in [false, true] {
                let missing = o.missing(take);
                let actionable = enabled && (!take || missing.is_empty());
                let selected = matches!(self.state,State::Confirmed(choice,..) if take==choice);
                let accent = if !missing.is_empty() {
                    AMBER
                } else if selected {
                    MINT
                } else if take && enabled {
                    0x87caff
                } else {
                    MUTED
                };
                let id = if take { "take" } else { "keep" };
                let label = match (take, enabled) {
                    (_, _) if selected => "Selected",
                    (true, true) if !actionable => "Unavailable",
                    (true, true) => "T   Take recut",
                    (false, true) => "K   Keep edit",
                    (true, false) => "Proposed",
                    (false, false) => "Original",
                };
                page = page.child(
                    div()
                        .id(id)
                        .flex()
                        .items_center()
                        .gap_4()
                        .bg(rgb(if selected && risk {
                            0x462f20
                        } else if selected {
                            0x163837
                        } else {
                            0x172331
                        }))
                        .rounded_md()
                        .p_4()
                        .when(actionable, |el| {
                            el.cursor_pointer()
                                .hover(|el| el.bg(rgb(0x25435b)))
                                .on_click(cx.listener(move |v, _, _, cx| v.choose(take, cx)))
                        })
                        .child(div().w(px(142.)).text_color(rgb(accent)).child(label))
                        .child(div().text_lg().child(o.shots(take)))
                        .when(!missing.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(AMBER))
                                    .child(o.hq_warning(&missing)),
                            )
                        }),
                );
            }
            page = page.child(
                div()
                    .text_sm()
                    .text_color(rgb(if let Some(c) = &self.coverage {
                        if c.warning { AMBER } else { MINT }
                    } else if risk || enabled && o.exposure(false).is_some() {
                        AMBER
                    } else {
                        MUTED
                    }))
                    .child(if let Some(c) = &self.coverage {
                        c.text.clone()
                    } else if self.pending_return() && self.returned.is_some() && !risk {
                        "Checking the rest of the replay…".into()
                    } else if self.pending_return() && !risk {
                        "Waiting for the first affected Programme return.".into()
                    } else if self.returned.is_some() && !risk {
                        "Return covers one output. Review the full insert in the rehearsal report."
                            .into()
                    } else {
                        o.guidance(enabled, risk)
                    }),
            );
        } else if self.state == State::Waiting {
            page = page.child(self.mark_panel(cx));
        }
        page
    }
}

pub fn run(path: &Path) -> Result<()> {
    let endpoint = Endpoint::bind(path)?;
    Application::new().run(move |cx| {
        let bounds = Bounds::centered(None, size(px(760.), px(610.)), cx);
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
                let focus = cx.focus_handle();
                window.focus(&focus);
                cx.new(|cx| {
                    View::listen(cx);
                    View {
                        mark: None,
                        coverage: None,
                        returned: None,
                        packet: vec![0; 128 * 1024],
                        endpoint,
                        focus,
                        offer: None,
                        state: State::Waiting,
                    }
                })
            },
        )
        .expect("open local rehearsal decision");
        cx.activate(true);
    });
    Ok(())
}
