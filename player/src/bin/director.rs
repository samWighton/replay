use anyhow::{Result, ensure};
use gpui::{
    App, Application, Bounds, Context, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    ObjectFit, Pixels, Point, RenderImage, TitlebarOptions, Window, WindowBounds, WindowOptions,
    canvas, div, fill, img, point, prelude::*, px, relative, rgb, size,
};
use replay_media::{
    session::{FPS, HEIGHT, WIDTH},
    switch::*,
};
use std::{
    cell::Cell,
    collections::VecDeque,
    io::BufReader,
    net::TcpStream,
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

const BLUE: u32 = 0x55c5ee;
const GOLD: u32 = 0xffad55;
const RED: u32 = 0xff7168;
const MUTED: u32 = 0x9ca8b3;
const RULER: f32 = 34.;
const ROW: f32 = 48.;
const TRACK: f32 = RULER + 2. * ROW;

type Pair = Arc<[Vec<u8>; 2]>;
#[derive(Default)]
struct Cache {
    frames: VecDeque<Pair>,
    timeline: Timeline,
    error: Option<String>,
}
impl Cache {
    fn pair(&self, n: u64) -> Option<Pair> {
        let age = self.timeline.live.checked_sub(n)? as usize;
        self.frames.iter().rev().nth(age).cloned()
    }
}

fn follow(stream: TcpStream, shared: &Mutex<Cache>) -> Result<()> {
    let mut input = BufReader::new(stream);
    loop {
        let Update { timeline, pairs } = receive_message(&mut input)?;
        ensure!(
            (1..=DELAY as usize + 1).contains(&pairs),
            "invalid preview batch"
        );
        let mut batch = Vec::with_capacity(pairs);
        for _ in 0..pairs {
            batch.push(Arc::new([
                read_block(&mut input, 512 * 1024)?,
                read_block(&mut input, 512 * 1024)?,
            ]));
        }
        let mut cache = shared.lock().unwrap();
        if timeline.live != cache.timeline.live + pairs as u64 {
            cache.frames.clear()
        }
        cache.frames.extend(batch);
        while cache.frames.len() > DELAY as usize + 1 {
            cache.frames.pop_front();
        }
        cache.timeline = timeline;
    }
}

#[derive(Default)]
struct Screen {
    key: Option<(u64, Camera)>,
    image: Option<Arc<RenderImage>>,
}
impl Screen {
    fn display(&mut self, window: &mut Window, n: u64, cam: Camera, pair: &Pair) -> Result<()> {
        if self.key == Some((n, cam)) {
            return Ok(());
        }
        let jpeg = &pair[cam as usize];
        let mut pixels =
            image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)?.into_rgba8();
        ensure!(
            pixels.dimensions() == (WIDTH, HEIGHT),
            "unexpected proxy size"
        );
        for p in pixels.pixels_mut() {
            p.0.swap(0, 2)
        }
        let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
        if let Some(old) = self.image.replace(image) {
            let _ = window.drop_image(old);
        }
        self.key = Some((n, cam));
        Ok(())
    }
    fn panel(&self, label: String, color: u32, stamp: String) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(div().text_color(rgb(color)).child(label))
                    .child(stamp),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(rgb(0x070a0d))
                    .when_some(self.image.clone(), |d, p| {
                        d.child(
                            img(p)
                                .absolute()
                                .inset_0()
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        )
                    }),
            )
    }
}

fn tc(n: u64) -> String {
    let fps = FPS as u64;
    format!("{:02}:{:02}:{:02}", n / fps / 60, n / fps % 60, n % fps)
}

struct Director {
    cache: Arc<Mutex<Cache>>,
    commands: mpsc::Sender<Edit>,
    shown: Timeline,
    preview: [Screen; 2],
    program: Screen,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    mouse: Option<Point<Pixels>>,
    focus: gpui::FocusHandle,
}
impl Director {
    fn frame_at(&self, pos: Point<Pixels>) -> u64 {
        let b = self.bounds.get();
        let age = ((b.right() - pos.x) / b.size.width).clamp(0., 1.);
        self.shown
            .live
            .saturating_sub((age * DELAY as f32).round() as u64)
            .max(self.shown.output().map_or(0, |n| n + 1))
    }
    fn cursor(&self) -> u64 {
        self.mouse.map_or(self.shown.live, |p| self.frame_at(p))
    }
    fn edit(&self, frame: u64, camera: Option<Camera>) {
        let frame = if camera.is_none() {
            let Some(&nearest) = self.shown.cuts.keys().min_by_key(|n| n.abs_diff(frame)) else {
                return;
            };
            if nearest.abs_diff(frame) > 6 {
                return;
            }
            nearest
        } else {
            frame
        };
        let _ = self.commands.send(Edit { frame, camera });
    }
    fn track(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = self.bounds.clone();
        let timeline = self.shown.clone();
        let cursor = self.cursor();
        let live = timeline.live;
        let x = move |frame: u64| 1. - (live - frame) as f32 / DELAY as f32;
        let left = timeline.output().unwrap_or(0);
        let seconds = left.div_ceil(FPS as u64)..=live / FPS as u64;
        div()
            .relative()
            .w_full()
            .h(px(TRACK))
            .flex_none()
            .bg(rgb(0x11161c))
            .cursor_crosshair()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, _| {
                    let y = f32::from(e.position.y - this.bounds.get().top()) - RULER;
                    if y >= 0. {
                        this.edit(
                            this.frame_at(e.position),
                            Some(if y < ROW { Camera::A } else { Camera::B }),
                        );
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, _| {
                    this.edit(this.frame_at(e.position), None)
                }),
            )
            .child(
                canvas(
                    move |b, _, _| bounds.set(b),
                    move |b, _, w, _| {
                        let mut rect = |start: f32, end: f32, y: f32, h: f32, color| {
                            let origin = point(b.left() + b.size.width * start, b.top() + px(y));
                            w.paint_quad(fill(
                                Bounds::new(origin, size(b.size.width * (end - start), px(h))),
                                rgb(color),
                            ));
                        };
                        let pixel = 1. / f32::from(b.size.width);
                        for lane in 0..2 {
                            rect(x(left), 1., RULER + lane as f32 * ROW, ROW - 2., 0x242c34);
                        }
                        let mut start = left;
                        for end in timeline.cuts.keys().copied().chain([live + 1]) {
                            let (y, color) = match timeline.source(start) {
                                Camera::A => (RULER, 0x237192),
                                Camera::B => (RULER + ROW, 0xa65823),
                            };
                            rect(
                                x(start),
                                if end > live { 1. } else { x(end) },
                                y,
                                ROW - 2.,
                                color,
                            );
                            start = end;
                        }
                        for f in left..=live {
                            if f % 5 != 0 {
                                continue;
                            }
                            let major = f % FPS as u64 == 0;
                            let h = if major { 12. } else { 5. };
                            rect(x(f), x(f) + pixel, RULER - h, h, MUTED);
                            if major {
                                rect(x(f), x(f) + pixel, RULER, 2. * ROW, 0x374755)
                            }
                        }
                        for &f in timeline.cuts.keys() {
                            rect(x(f) - pixel, x(f) + pixel, RULER, 2. * ROW, 0xdfe7ee);
                            rect(
                                x(f) - 4. * pixel,
                                x(f) + 4. * pixel,
                                RULER - 6.,
                                7.,
                                0xdfe7ee,
                            );
                        }
                        rect(0., pixel * 3., 0., TRACK, RED);
                        let line = x(cursor).min(1. - 2. * pixel);
                        rect(line, line + 2. * pixel, 0., TRACK, 0xffffff);
                    },
                )
                .size_full(),
            )
            .children(seconds.filter_map(move |s| {
                let at = x(s * FPS as u64);
                (0.035..0.965).contains(&at).then(|| {
                    div()
                        .absolute()
                        .left(relative(at))
                        .top_0()
                        .text_xs()
                        .text_color(rgb(MUTED))
                        .child(format!("{:02}:{:02}", s / 60, s % 60))
                })
            }))
    }
}

impl Render for Director {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let cache = self.cache.clone();
        let (pair, program, mut error) = {
            let state = cache.lock().unwrap();
            self.shown.clone_from(&state.timeline);
            (
                state.pair(self.cursor()),
                self.shown.output().and_then(|n| state.pair(n)),
                state.error.clone(),
            )
        };
        let cursor = self.cursor();
        if let Some(pair) = pair {
            for cam in CAMERAS {
                if let Err(e) = self.preview[cam as usize].display(window, cursor, cam, &pair) {
                    error = Some(e.to_string())
                }
            }
        }
        let t = &self.shown;
        if let (Some(n), Some(cam), Some(pair)) = (t.output(), t.program, program)
            && let Err(e) = self.program.display(window, n, cam, &pair)
        {
            error = Some(e.to_string())
        }
        let pgm = t
            .program
            .map_or("PROGRAM".into(), |cam| format!("PROGRAM  /  {cam:?}"));
        let stamp = t.output().map_or_else(
            || format!("In {:.1}s", (DELAY - t.live) as f32 / FPS as f32),
            tc,
        );
        let hint = error
            .or_else(|| {
                t.rejected
                    .map(|n| format!("{} already aired. Choose a later frame.", tc(n)))
            })
            .unwrap_or_else(|| {
                "Hover to scrub     ·     Click a lane to cut     ·     Right-click a cut to remove"
                    .into()
            });
        let selected = t.source(cursor);
        div()
            .size_full()
            .bg(rgb(0x161b21))
            .text_color(rgb(0xe0e7ee))
            .text_sm()
            .flex()
            .flex_col()
            .p_5()
            .gap_4()
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, _| {
                this.mouse = this
                    .bounds
                    .get()
                    .contains(&e.position)
                    .then_some(e.position);
            }))
            .on_key_down(cx.listener(
                |this, e: &KeyDownEvent, _, _| match e.keystroke.key.as_str() {
                    "1" => this.edit(this.cursor(), Some(Camera::A)),
                    "2" => this.edit(this.cursor(), Some(Camera::B)),
                    "backspace" => this.edit(this.cursor(), None),
                    _ => {}
                },
            ))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .flex_1()
                    .min_h_0()
                    .child(self.preview[0].panel("CAM A".into(), BLUE, tc(cursor)))
                    .child(self.preview[1].panel("CAM B".into(), GOLD, tc(cursor)))
                    .child(self.program.panel(pgm, RED, stamp)),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(div().text_color(rgb(RED)).child("PROGRAM   −10s"))
                    .child(format!(
                        "{}    /    {selected:?}    /    −{:.2}s",
                        tc(cursor),
                        (t.live - cursor) as f32 / FPS as f32
                    ))
                    .child(format!("LIVE   {}", tc(t.live))),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .pt(px(RULER))
                            .child(
                                div()
                                    .h(px(ROW))
                                    .flex()
                                    .items_center()
                                    .text_color(rgb(BLUE))
                                    .child("A"),
                            )
                            .child(
                                div()
                                    .h(px(ROW))
                                    .flex()
                                    .items_center()
                                    .text_color(rgb(GOLD))
                                    .child("B"),
                            ),
                    )
                    .child(div().flex_1().child(self.track(cx))),
            )
            .child(div().text_color(rgb(MUTED)).child(hint))
    }
}

fn main() -> Result<()> {
    let stream = TcpStream::connect(ADDRESS)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    let mut writer = stream.try_clone()?;
    let (commands, edits) = mpsc::channel::<Edit>();
    thread::spawn(move || {
        for edit in edits {
            if send_message(&mut writer, &edit).is_err() {
                break;
            }
        }
    });
    let cache = Arc::new(Mutex::new(Cache::default()));
    let reader = cache.clone();
    thread::spawn(move || {
        if let Err(e) = follow(stream, &reader) {
            reader.lock().unwrap().error = Some(format!("Disconnected: {e}"))
        }
    });
    Application::new().run(move |cx: &mut App| {
        cx.on_window_closed(|cx| cx.quit()).detach();
        let bounds = Bounds::centered(None, size(px(1220.), px(560.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Director".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(820.), px(440.))),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    focus.focus(window);
                    Director {
                        cache,
                        commands,
                        shown: Timeline::default(),
                        preview: Default::default(),
                        program: Default::default(),
                        bounds: Default::default(),
                        mouse: None,
                        focus,
                    }
                })
            },
        )
        .expect("open director");
        cx.activate(true);
    });
    Ok(())
}
