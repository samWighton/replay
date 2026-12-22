//! A separate GPUI client. Never open the recording file or own media buffers.
use anyhow::{Result, ensure};
use gpui::{
    App, Application, Bounds, Context, Timer, Window, WindowBounds, WindowOptions, div, prelude::*,
    px, rgb, size,
};
use serde::Deserialize;
use std::{
    os::linux::net::SocketAddrExt,
    os::unix::net::{SocketAddr, UnixDatagram},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize)]
struct Snapshot {
    inspection: Inspection,
    inputs: [Option<Input>; 2],
    misses: u64,
    capture_gaps: u64,
    late_outputs: u64,
    dropped: u64,
}

#[derive(Deserialize)]
struct Inspection {
    epoch: u64,
    tick: u64,
    programme: Option<Picture>,
    preview: Option<Picture>,
}

#[derive(Deserialize)]
struct Picture {
    source: String,
    source_tick: u64,
    delivery: String,
    capture_pending: Option<bool>,
    return_point: Option<Return>,
}

#[derive(Deserialize)]
struct Return {
    remaining_ticks: u64,
    source: Option<String>,
    cut_blocked_by: Option<String>,
}

#[derive(Deserialize)]
struct Input {
    source: String,
    flow: String,
    pressure: Pressure,
}

#[derive(Deserialize)]
struct Pressure {
    held_only: usize,
    demanded_only: usize,
    held_and_demanded: usize,
    io_only: usize,
    additional_frames: usize,
    reading: usize,
    ready: usize,
    retired: usize,
    failed: usize,
}

fn query(session: &Path, serial: u64) -> Result<Snapshot> {
    // Never reuse a reply address after a timeout.
    let name = format!("replay-desk-{}-{serial}", std::process::id());
    let socket = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes())?)?;
    let timeout = Some(Duration::from_millis(400));
    socket.set_read_timeout(timeout)?;
    socket.set_write_timeout(timeout)?;
    socket.connect(session.join("control"))?;
    socket.send(b"monitor")?;
    let mut buf = [0; 8193];
    let n = socket.recv(&mut buf)?;
    ensure!(n <= 8192, "oversized monitor reply");
    Ok(serde_json::from_slice(&buf[..n])?)
}

struct Desk {
    state: Result<Snapshot, String>,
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

    fn bus(&self, title: &str, colour: u32, picture: Option<&Picture>) -> gpui::Div {
        let card = panel(title.into(), colour);
        let Some(p) = picture else {
            return card.child("Scheduled black");
        };
        let state = if p.capture_pending == Some(true) {
            "awaiting capture"
        } else {
            &p.delivery
        };
        let card = card
            .child(div().text_2xl().child(format!(
                "{}   /   source tick {}",
                self.camera(&p.source),
                p.source_tick
            )))
            .child(format!("Delivery   ·   {state}"));
        match &p.return_point {
            None => card.child("Feed"),
            Some(r) => {
                let target = r.source.as_ref().map_or("black", |s| self.camera(s));
                let card = card.child(format!("Return to {target} in {} ticks", r.remaining_ticks));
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

    fn view(&self) -> gpui::Div {
        let s = &self.inspection;
        let mut buses =
            div()
                .flex()
                .gap_3()
                .child(self.bus("PROGRAMME", AMBER, s.programme.as_ref()));
        if self.inputs[1].is_some() {
            buses = buses.child(self.bus("PREVIEW", MINT, s.preview.as_ref()));
        }
        let mut storage = div().flex().gap_3();
        for input in self.inputs.iter().flatten() {
            let p = &input.pressure;
            storage = storage.child(
                panel(
                    format!("STORAGE   /   {}", self.camera(&input.source)),
                    MUTED,
                )
                .child(div().text_sm().child(input.flow.clone()))
                .child(format!(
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
                    "Reading {}   Ready {}   Retired {}   Failed {}",
                    p.reading, p.ready, p.retired, p.failed
                )),
            );
        }
        let warn = [
            self.misses,
            self.capture_gaps,
            self.late_outputs,
            self.dropped,
        ]
        .iter()
        .any(|n| *n != 0);
        div().flex().flex_col().gap_4()
            .child(format!("Epoch {}    /    Next tick {}    /    Scheduled pictures", s.epoch, s.tick))
            .child(buses).child(storage)
            .child(div().text_color(rgb(if warn { AMBER } else { MINT })).child(format!(
                "Session totals    /    {} misses    ·    {} capture gaps    ·    {} late outputs    ·    {} telemetry drops",
                self.misses, self.capture_gaps, self.late_outputs, self.dropped)))
    }
}

impl Render for Desk {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .size_full()
            .bg(rgb(0x0e151e))
            .text_color(rgb(0xebf1f8))
            .flex()
            .flex_col()
            .gap_5()
            .p_6()
            .child(
                div()
                    .text_xl()
                    .child("DMF   /   REPLAY      •      Monitor"),
            );
        match &self.state {
            Ok(s) => root.child(s.view()),
            Err(message) => root.child(div().text_color(rgb(AMBER)).child(message.clone())),
        }
    }
}

fn main() -> Result<()> {
    let session = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or_else(|| anyhow::anyhow!("usage: replay-desk SESSION"))?,
    );
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1000.), px(640.)), cx);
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
            |_, cx| {
                cx.new(|cx: &mut Context<Desk>| {
                    cx.spawn(async move |this, cx| {
                        for serial in 0..u64::MAX {
                            let path = session.clone();
                            let state = cx
                                .background_executor()
                                .spawn(async move { query(&path, serial) })
                                .await
                                .map_err(|e| {
                                    format!("Disconnected   /   {}   /   {e}", session.display())
                                });
                            if this
                                .update(cx, |desk, cx| {
                                    desk.state = state;
                                    cx.notify();
                                })
                                .is_err()
                            {
                                break;
                            }
                            Timer::after(Duration::from_millis(250)).await;
                        }
                    })
                    .detach();
                    Desk {
                        state: Err("Connecting…".into()),
                    }
                })
            },
        )
        .expect("open replay monitor");
        cx.activate(true);
    });
    Ok(())
}
