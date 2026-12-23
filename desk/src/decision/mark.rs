//! A mark can arrive before the edit from a separate local endpoint.
//! Keep the listening socket unconnected until the edit offer arrives.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(default)]
    hold_receipt: bool,
    endpoints: Option<Endpoints>,
    last_grain: u64,
    length: u64,
    lag: u64,
    fallback_after: u64,
    deadline_grain: u64,
    deadline_mono_us: u64,
}

#[derive(Deserialize)]
struct Endpoints {
    cameras: [u8; 2],
    #[serde(deserialize_with = "comparison::pictures")]
    jpeg_base64: [Option<std::sync::Arc<gpui::RenderImage>>; 2],
}

impl Endpoints {
    fn panel(&self) -> impl IntoElement {
        let mut strip = div().flex().justify_between();
        for (i, label) in ["First", "Last"].into_iter().enumerate() {
            let camera = char::from(b'A' + self.cameras[i]);
            let image = div().w(px(320.)).h(px(180.)).bg(rgb(0x0e1722));
            let image = if let Some(sample) = &self.jpeg_base64[i] {
                image.child(crate::preview_image::paint(sample.clone()))
            } else {
                image
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(AMBER))
                    .child("Preview unavailable")
            };
            strip = strip.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .child(format!("{label} original   ·   {camera} proxy"))
                    .child(image),
            );
        }
        strip
    }
}

impl Request {
    fn valid(&self, clock: u64) -> bool {
        (2..=50).contains(&self.length)
            && self
                .endpoints
                .as_ref()
                .is_none_or(|e| e.cameras.iter().all(|&id| id < 8))
            && self.last_grain >= self.length - 1
            && (1..=3).contains(&self.lag)
            && (3..=39).contains(&self.fallback_after)
            && self
                .last_grain
                .checked_add(self.lag + self.fallback_after - 1)
                == Some(self.deadline_grain)
            && self.deadline_mono_us.saturating_sub(clock) <= (self.fallback_after - 2) * 20_000
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Action {
    Open,
    Sent,
    Scheduled(u64),
    Fallback,
    Held(u64, u8),
    Unknown,
}

pub(super) struct Mark {
    peer: PathBuf,
    request: Request,
    action: Action,
}

impl Mark {
    fn left(&self, clock: u64) -> u64 {
        self.request.deadline_mono_us.saturating_sub(clock)
    }

    // The last automatic capture ends two periods after the command
    // deadline. Give the local worker another 500 ms to report. This
    // changes only the warning: a matching late answer is still useful.
    fn overdue(&self, clock: u64) -> bool {
        let grace = match self.action {
            Action::Open | Action::Sent => 500_000,
            Action::Scheduled(_) | Action::Fallback if self.request.hold_receipt => 540_000,
            _ => return false,
        };
        clock > self.request.deadline_mono_us.saturating_add(grace)
    }

    fn version(&self, clock: u64) -> (u64, Action, bool) {
        let remaining = if self.action == Action::Open {
            // Distinguish a closed offer from the final <50 ms label.
            self.left(clock).div_ceil(50_000)
        } else {
            0
        };
        (remaining, self.action, self.overdue(clock))
    }

    fn confirm(&mut self, bytes: &[u8]) {
        if self.request.hold_receipt {
            let age = match self.action {
                Action::Scheduled(age) => Some(age),
                Action::Fallback => Some(self.request.fallback_after),
                _ => None,
            };
            if let Some(age) = age {
                let prefix = format!("held {} {age} ", self.request.last_grain);
                if let Some(raw) = bytes.strip_prefix(prefix.as_bytes())
                    && let Ok(text) = std::str::from_utf8(raw)
                    && let Ok(mask) = text.parse::<u8>()
                    && mask.to_string() == text
                {
                    self.action = Action::Held(age, mask);
                }
                return;
            }
        }
        if !matches!(self.action, Action::Open | Action::Sent) {
            return;
        }
        let last = self.request.last_grain;
        let fallback = self.request.fallback_after;
        let matches = |state: &str, age: u64| bytes == format!("{state} {last} {age}").as_bytes();
        self.action = if self.action == Action::Sent
            && let Some(age) = (2..fallback).find(|&age| matches("scheduled", age))
        {
            Action::Scheduled(age)
        } else if ["timeout", "late", "invalid", "unavailable"]
            .iter()
            .any(|state| matches(state, fallback))
        {
            Action::Fallback
        } else {
            Action::Unknown
        };
    }

    fn title(&self, clock: u64) -> (String, u32) {
        let left = self.left(clock);
        match self.action {
            Action::Open if left > 0 => ("Protect this replay".into(), MINT),
            Action::Open | Action::Sent if self.overdue(clock) => {
                ("Mark unconfirmed · Check the report".into(), AMBER)
            }
            Action::Scheduled(_) if self.overdue(clock) => {
                ("No HQ confirmation for this mark".into(), AMBER)
            }
            Action::Fallback if self.overdue(clock) => {
                ("Automatic hold · No HQ confirmation".into(), AMBER)
            }
            Action::Open => ("Mark window closed · Awaiting receipt".into(), MUTED),
            Action::Sent => ("Mark sent · Awaiting receipt".into(), MUTED),
            Action::Scheduled(age) => (format!("Hold scheduled at +{} ms", age * 20), MUTED),
            Action::Fallback => ("Automatic hold scheduled".into(), AMBER),
            Action::Held(age, mask) => {
                let automatic = age == self.request.fallback_after;
                let kind = if automatic {
                    "Automatic hold"
                } else {
                    "Replay hold"
                };
                (
                    format!(
                        "{kind} +{} ms · {}/8 HQ angles",
                        age * 20,
                        mask.count_ones()
                    ),
                    if automatic || mask != 255 {
                        AMBER
                    } else {
                        MINT
                    },
                )
            }
            Action::Unknown => ("Mark unconfirmed · Check the report".into(), AMBER),
        }
    }

    fn detail(&self) -> (String, u32) {
        match self.action {
            Action::Held(_, 255) => ("All eight cameras held the full mark".into(), MINT),
            Action::Held(_, mask) => {
                let names = (0..8)
                    .filter(|id| mask & (1 << id) == 0)
                    .map(|id| char::from(b'A' + id).to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                (format!("Incomplete HQ · {names}"), AMBER)
            }
            _ => ("HQ hold unconfirmed".into(), MUTED),
        }
    }
}

impl View {
    pub(super) fn trigger(&mut self, cx: &mut Context<Self>) {
        let Some(mark) = &mut self.mark else { return };
        if self.state != State::Waiting || mark.action != Action::Open || mark.left(now()) == 0 {
            return;
        }
        let text = format!("mark {}", mark.request.last_grain);
        mark.action = if self
            .endpoint
            .socket
            .send_to(text.as_bytes(), &mark.peer)
            .is_ok()
        {
            Action::Sent
        } else {
            Action::Unknown
        };
        cx.notify();
    }

    pub(super) fn mark_status(&self) -> (String, u32) {
        self.mark.as_ref().map_or_else(
            || ("Waiting for a proposed edit".to_string(), MUTED),
            |m| m.title(now()),
        )
    }

    pub(super) fn mark_version(&self) -> Option<(u64, Action, bool)> {
        if self.state != State::Waiting {
            return None;
        }
        Some(self.mark.as_ref()?.version(now()))
    }

    pub(super) fn mark_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(m) = &self.mark else {
            return div()
                .text_color(rgb(MUTED))
                .child(self.endpoint.path.display().to_string());
        };
        let request = &m.request;
        let clock = now();
        let left = m.left(clock);
        let open = m.action == Action::Open && left > 0;
        let mut panel = div().flex().flex_col().gap_4().child(format!(
            "{} originals   ·   {} ms   ·   {}",
            request.length,
            request.length * 20,
            if open {
                "Request all eight angles"
            } else {
                "Original edit"
            }
        ));
        if open {
            let remaining = if left <= 50_000 {
                "≤50 ms".into()
            } else {
                format!("{} ms", (left - 1) / 50_000 * 50)
            };
            panel = panel.child(
                div()
                    .id("hold-now")
                    .rounded_md()
                    .p_4()
                    .bg(rgb(0x163837))
                    .text_xl()
                    .flex()
                    .justify_between()
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(|v, _, _, cx| v.trigger(cx)))
                    .child("M   Mark now")
                    .child(div().text_color(rgb(AMBER)).child(remaining)),
            );
        } else {
            let (status, color) = if m.overdue(clock) {
                ("Camera availability unknown".into(), AMBER)
            } else {
                m.detail()
            };
            panel = panel.child(
                div()
                    .h(px(64.))
                    .flex()
                    .items_center()
                    .text_color(rgb(color))
                    .child(status),
            );
        }
        panel = panel.child(div().text_color(rgb(MUTED)).child(if open {
            format!(
                "Otherwise the rehearsal requests a hold at +{} ms.",
                request.fallback_after * 20
            )
        } else if matches!(m.action, Action::Held(..)) {
            "The proposed edit will show which angles passed the replay checks.".into()
        } else {
            "Check HQ availability when the proposed edit arrives.".into()
        }));
        if let Some(endpoints) = &request.endpoints {
            panel = panel.child(
                div()
                    .bg(rgb(0x172331))
                    .rounded_md()
                    .p_4()
                    .child(endpoints.panel()),
            );
        }
        panel
    }
}

pub(super) fn receive(mark: &mut Option<Mark>, bytes: &[u8], peer: &Path, clock: u64) -> bool {
    if let Some(m) = mark {
        if m.peer != peer {
            return false;
        }
        m.confirm(bytes);
    } else {
        let Ok(request) = serde_json::from_slice::<Request>(bytes) else {
            return false;
        };
        if !request.valid(clock) {
            return false;
        }
        *mark = Some(Mark {
            peer: peer.to_owned(),
            request,
            action: Action::Open,
        });
    }
    true
}

#[test]
fn mark_receipt_is_bound_to_peer_and_original_and_cannot_reopen() {
    let peer = Path::new("/mark");
    let mut m = None;
    let mut packet = serde_json::json!({"last_grain":100,"length":25,"lag":2,"fallback_after":39,"deadline_grain":140,"deadline_mono_us":740001});
    assert!(!receive(&mut m, packet.to_string().as_bytes(), peer, 0));
    assert!(receive(&mut m, packet.to_string().as_bytes(), peer, 1));
    m.as_mut().unwrap().action = Action::Sent;
    assert!(!receive(&mut m, b"scheduled 100 3", Path::new("/edit"), 2));
    assert!(receive(&mut m, b"scheduled 100 3", peer, 3));
    assert!(receive(&mut m, b"timeout 100 39", peer, 4));
    assert!(m.unwrap().action == Action::Scheduled(3));
    packet["deadline_grain"] = 139.into();
    assert!(!receive(&mut None, packet.to_string().as_bytes(), peer, 1));
}

#[test]
fn no_mark_confirmation_from_early_stale_or_out_of_range_receipts() {
    let mut m = Mark {
        peer: "/mark".into(),
        request: Request {
            hold_receipt: false,
            endpoints: None,
            last_grain: 100,
            length: 25,
            lag: 2,
            fallback_after: 39,
            deadline_grain: 140,
            deadline_mono_us: 740000,
        },
        action: Action::Open,
    };
    m.confirm(b"scheduled 100 5");
    assert!(m.action == Action::Unknown);
    for reply in [
        "scheduled 99 5",
        "scheduled 100 1",
        "scheduled 100 39",
        "timeout 100 2",
    ] {
        m.action = Action::Sent;
        m.confirm(reply.as_bytes());
        assert!(m.action == Action::Unknown);
    }
    m.action = Action::Open;
    m.confirm(b"timeout 100 39");
    assert!(m.action == Action::Fallback);
}

#[test]
fn missing_hold_receipt_warns_without_rejecting_a_later_answer() {
    let peer = Path::new("/mark");
    let mut mark = None;
    let offer = serde_json::json!({"last_grain":100,"length":25,"lag":2,"fallback_after":39,"deadline_grain":140,"deadline_mono_us":740000,"hold_receipt":true});
    assert!(receive(&mut mark, offer.to_string().as_bytes(), peer, 0));
    let mut m = mark.unwrap();
    assert_eq!(m.version(689999).0, 2);
    assert_eq!(m.version(690000).0, 1);
    assert_eq!(m.version(740000).0, 0);
    for (state, message) in [
        (Action::Scheduled(8), "held 100 8 255"),
        (Action::Fallback, "held 100 39 255"),
    ] {
        m.action = state;
        assert!(!m.version(1_280_000).2);
        assert!(m.version(1_280_001).2);
        assert_eq!(m.title(1_280_001).1, AMBER);
        m.confirm(message.as_bytes());
        assert!(!m.version(1_280_002).2);
        assert_eq!(m.detail().1, MINT);
    }
    m.request.hold_receipt = false;
    m.action = Action::Scheduled(8);
    assert!(!m.overdue(u64::MAX));
}

#[test]
fn held_status_needs_the_same_peer_original_and_scheduled_turn() {
    let peer = Path::new("/mark");
    let mut m = None;
    let offer = serde_json::json!({"last_grain":100,"length":25,"lag":2,"fallback_after":39,"deadline_grain":140,"deadline_mono_us":740001,"hold_receipt":true});
    assert!(receive(&mut m, offer.to_string().as_bytes(), peer, 2));
    m.as_mut().unwrap().action = Action::Sent;
    assert!(receive(&mut m, b"scheduled 100 6", peer, 3));
    assert!(!receive(&mut m, b"held 100 6 255", Path::new("/other"), 4));
    for invalid in [
        "held 101 6 255",
        "held 100 7 255",
        "held 100 6 256",
        "held 100 6 01",
        "held 100 6 +2",
    ] {
        assert!(receive(&mut m, invalid.as_bytes(), peer, 5));
        assert!(m.as_ref().unwrap().action == Action::Scheduled(6));
    }
    assert!(receive(&mut m, b"held 100 6 126", peer, 6));
    assert!(receive(&mut m, b"held 100 6 255", peer, 7));
    let mut mark = m.unwrap();
    assert_eq!(mark.detail(), ("Incomplete HQ · A, H".to_string(), AMBER));
    assert_eq!(mark.title(8).1, AMBER);
    mark.action = Action::Fallback;
    mark.confirm(b"held 100 39 255");
    assert_eq!(mark.title(9).1, AMBER);
    assert_eq!(mark.detail().1, MINT);
}

#[test]
fn mark_previews_allow_missing_pixels_but_require_real_camera_ids() {
    let mut offer = serde_json::json!({"last_grain":100,"length":25,"lag":2,"fallback_after":39,"deadline_grain":140,"deadline_mono_us":740001,"endpoints":{"cameras":[1,0],"jpeg_base64":[null,"!"]}});
    let mut m = None;
    assert!(receive(
        &mut m,
        offer.to_string().as_bytes(),
        Path::new("/mark"),
        2
    ));
    assert!(
        m.unwrap()
            .request
            .endpoints
            .unwrap()
            .jpeg_base64
            .iter()
            .all(Option::is_none)
    );
    offer["endpoints"]["cameras"][1] = 8.into();
    assert!(!receive(
        &mut None,
        offer.to_string().as_bytes(),
        Path::new("/mark"),
        2
    ));
}
