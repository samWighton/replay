mod cache;
mod remote;
mod transport;

use anyhow::{Context as _, Result, ensure};
use cache::Reader;
use gpui::{
    App, Application, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, ObjectFit, Pixels, TitlebarOptions, Window, WindowBounds, WindowOptions,
    canvas, div, fill, img, point, prelude::*, px, rgb, size,
};
use replay_media::Recording;
use std::{cell::Cell, path::PathBuf, rc::Rc, time::Instant};
use transport::Transport;

const SPEEDS: [i32; 11] = [1, 2, 4, 8, 16, 24, 32, 64, 128, 256, 512]; // eighths

struct Player {
    recording: Rc<Recording>,
    remote: Option<remote::Remote>,
    take: Option<u64>,
    transport: Transport,
    mib: usize,
    magnitude: usize,
    focus: FocusHandle,
    track: Rc<Cell<Bounds<Pixels>>>,
    dragging: bool,
}

impl Player {
    fn control(&mut self, action: &str) {
        let t = &mut self.transport;
        let frame = t.desired();
        let speed = t.speed();
        let selected = SPEEDS[self.magnitude];
        match action {
            "Forward" => t.request(frame, selected),
            "Reverse" => t.request(frame, -selected),
            "Pause" => t.request(frame, 0),
            "Space" => t.request(frame, if speed == 0 { selected } else { 0 }),
            "Slower" | "Faster" => {
                self.magnitude = if action == "Faster" {
                    (self.magnitude + 1).min(SPEEDS.len() - 1)
                } else {
                    self.magnitude.saturating_sub(1)
                };
                if speed != 0 {
                    t.request(frame, speed.signum() * SPEEDS[self.magnitude]);
                }
            }
            "Prev frame" => t.request(frame.saturating_sub(1), 0),
            "Next frame" => t.request(frame.saturating_add(1), 0),
            "Home" => t.request(0, 0),
            "End" => t.request(u32::MAX, 0),
            _ => {
                if let Some(remote) = &self.remote {
                    remote.control(action, t.shown.as_ref().map(|(n, _)| *n), self.take);
                }
            }
        }
    }

    fn seek(&mut self, x: Pixels, snap: bool) {
        let bounds = self.track.get();
        if bounds.size.width <= px(0.) {
            return;
        }
        let last = self.transport.last();
        let frac = ((x - bounds.origin.x) / bounds.size.width).clamp(0., 1.);
        let mut frame = (frac * last as f32).round() as u32;
        if snap
            && let Some(event) = self
                .recording
                .events
                .iter()
                .min_by_key(|e| e.frame.abs_diff(frame))
            && event.frame.abs_diff(frame) as f32 <= 3. * last as f32 / f32::from(bounds.size.width)
        {
            frame = event.frame;
        }
        if frame != self.transport.desired() || self.transport.speed() != 0 {
            self.transport.request(frame, 0);
        }
    }

    fn button(&self, label: &'static str, active: bool, cx: &Context<Self>) -> impl IntoElement {
        div()
            .id(label)
            .px_2()
            .py_1()
            .rounded_sm()
            .cursor_pointer()
            .bg(rgb(if active { 0x126953 } else { 0x263441 }))
            .hover(|s| s.bg(rgb(0x36505c)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.control(label);
                cx.notify();
            }))
            .child(label)
    }
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.remote.as_ref().map(remote::Remote::snapshot);
        if let Some(v) = &live {
            self.transport.extend(v.frames - 1);
            self.take = v.status.as_ref().filter(|s| s.ready).map(|s| s.generation);
            window.request_animation_frame();
        }
        let old = self.transport.shown.clone();
        self.transport.update(Instant::now());
        let t = &self.transport;
        let shown = t.shown.as_ref().map(|(f, _)| *f);
        if let Some((frame, old)) = old
            && shown != Some(frame)
        {
            let _ = window.drop_image(old);
        }
        if t.error.is_none()
            && (t.preparing || t.speed() != 0 || t.cached < t.capacity && t.speed() == 0)
        {
            window.request_animation_frame();
        }
        let rec = self.recording.clone();
        let last = live.as_ref().map_or(rec.frames, |v| v.frames) - 1;
        let desired = t.desired();
        let track = self.track.clone();
        let timeline = div()
            .w_full()
            .h(px(34.))
            .bg(rgb(0x1c2a36))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.dragging = true;
                    this.seek(e.position.x, true);
                    cx.notify();
                }),
            )
            .child(
                canvas(
                    move |b, _, _| track.set(b),
                    move |b, _, w, _| {
                        let mut mark = |frame, color, height: f32, width: f32| {
                            let frac = frame as f32 / last.max(1) as f32;
                            let origin = point(
                                b.origin.x + (b.size.width - px(width)) * frac,
                                b.origin.y + b.size.height - px(height),
                            );
                            w.paint_quad(fill(
                                Bounds::new(origin, size(px(width), px(height))),
                                rgb(color),
                            ));
                        };
                        for e in &rec.events {
                            let target = e.kind.starts_with("target");
                            mark(
                                e.frame,
                                if target { 0x48c9ac } else { 0xedab62 },
                                if target { 23. } else { 14. },
                                2.,
                            );
                        }
                        mark(desired, 0x76afff, 30., 3.);
                        if let Some(f) = shown {
                            mark(f, 0xffffff, 34., 2.);
                        }
                    },
                )
                .size_full(),
            );
        let status = if let Some(err) = &t.error {
            err.clone()
        } else if t.preparing {
            "Preparing".into()
        } else if t.speed() == 0 {
            "Paused".into()
        } else {
            format!("Rolling {:+}×", t.speed() as f32 / 8.)
        };
        let on_air = shown.map_or_else(|| "—".into(), |f| f.to_string());
        let event = shown
            .and_then(|f| self.recording.events.iter().find(|e| e.frame == f))
            .map(|e| format!("  ·  {}", e.kind))
            .unwrap_or_default();
        let video = div()
            .relative()
            .overflow_hidden()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(rgb(0x080e15))
            .when_some(t.shown.as_ref(), |d, (_, pic)| {
                d.child(
                    img(pic.clone())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            });
        let controls = live.as_ref().map(|v| {
            let s = v.status.clone().unwrap_or_default();
            let frame = |n: Option<u32>| n.map_or("—".into(), |n| n.to_string());
            let mode = if !s.rolling {
                "HOLD"
            } else if s.half {
                "½×"
            } else {
                "1×"
            };
            let cue = if s.ready {
                "READY"
            } else if s.cue.is_some() {
                "BUFFERING"
            } else {
                "IDLE"
            };
            let output = if v.status.is_none() {
                "Program disconnected".to_string()
            } else {
                format!(
                    "PGM  {}  ·  {mode}  ·  {} ahead  ·  {} stalls",
                    frame(s.program),
                    s.ahead,
                    s.stalls
                )
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .bg(rgb(0x0b141c))
                .p_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(div().text_color(rgb(0xff867d)).child(output))
                        .child(
                            div()
                                .text_color(rgb(if s.ready { 0x62deb1 } else { 0xeeb964 }))
                                .child(format!(
                                    "CUE  {}  ·  {cue}  ·  {} buffered",
                                    frame(s.cue),
                                    s.buffered
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(self.button("Cue", false, cx))
                        .child(self.button("Take", s.ready, cx))
                        .child(self.button("Hold", !s.rolling, cx))
                        .child(self.button("Roll", s.rolling && !s.half, cx))
                        .child(self.button("Half", s.rolling && s.half, cx))
                        .child(v.problem.clone().or(s.error).unwrap_or_else(|| {
                            "C  Cue preview    ·    T  Take    ·    H  Hold".into()
                        })),
                )
        });
        let label = live.as_ref().map_or("", |v| {
            if v.complete {
                "PROXY  /  RECORDED   ·   "
            } else {
                "PROXY  /  RECORDING   ·   "
            }
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(rgb(0x121c25))
            .text_color(rgb(0xe2ecf2))
            .text_sm()
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if this.dragging && e.dragging() {
                    this.seek(e.position.x, false);
                    cx.notify();
                } else {
                    this.dragging = false;
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging = false),
            )
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                let action = match e.keystroke.key.as_str() {
                    "space" => "Space",
                    "left" => "Prev frame",
                    "right" => "Next frame",
                    "home" => "Home",
                    "end" => "End",
                    "j" => "Reverse",
                    "k" => "Pause",
                    "l" => "Forward",
                    "c" => "Cue",
                    "t" => "Take",
                    "h" => "Hold",
                    "r" => "Roll",
                    "f" => "Half",
                    _ => return,
                };
                this.control(action);
                cx.notify();
            }))
            .child(format!(
                "{label}{}  ·  {} × {}  ·  {} fps",
                self.recording.video.display(),
                self.recording.width,
                self.recording.height,
                self.recording.fps
            ))
            .child(video)
            .child(format!(
                "{status}  ·  Preview {on_air}  /  {last}  ·  Request {desired}{event}"
            ))
            .child(timeline)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .children(
                        [
                            "Reverse",
                            "Pause",
                            "Forward",
                            "Prev frame",
                            "Next frame",
                            "Slower",
                            "Faster",
                        ]
                        .into_iter()
                        .map(|s| {
                            self.button(
                                s,
                                matches!(
                                    (s, t.speed().signum()),
                                    ("Reverse", -1) | ("Pause", 0) | ("Forward", 1)
                                ),
                                cx,
                            )
                        }),
                    )
                    .child(format!("{}×", SPEEDS[self.magnitude] as f32 / 8.)),
            )
            .child(format!(
                "{} / {} frames cached  ·  {} MiB frame budget  ·  {}/5 preview ticks ready{}",
                t.cached,
                t.capacity,
                self.mib,
                t.ready,
                if live.is_none() {
                    "  ·  Amber: bounce   Green: target"
                } else {
                    ""
                }
            ))
            .children(controls)
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let usage = "usage: replay-player RECORDING.json|--live [--ram-mib N]";
    let path = PathBuf::from(args.next().context(usage)?);
    let mib = if let Some(flag) = args.next() {
        ensure!(flag == "--ram-mib", "{usage}");
        args.next()
            .context(usage)?
            .into_string()
            .map_err(|_| anyhow::anyhow!(usage))?
            .parse()?
    } else {
        512
    };
    ensure!(args.next().is_none(), "{usage}");
    let (recording, source, remote) = if path == std::path::Path::new("--live") {
        let (r, s, c) = remote::Remote::open()?;
        (r, s, Some(c))
    } else {
        let (r, f) = Recording::open(&path)?;
        (r, cache::Source::File(f), None)
    };
    let reader = Reader::new(&recording, source, mib)?;
    let transport = Transport::new(reader, recording.frames - 1, recording.fps);
    Application::new().run(move |cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1060.), px(780.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Replay MXL".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(720.), px(410.))),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    focus.focus(window);
                    Player {
                        recording: Rc::new(recording),
                        remote,
                        take: None,
                        transport,
                        mib,
                        magnitude: 3,
                        focus,
                        dragging: false,
                        track: Default::default(),
                    }
                })
            },
        )
        .expect("open replay window");
        cx.activate(true);
    });
    Ok(())
}
