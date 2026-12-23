//! Independent capture confidence monitor. A camera sample is never
//! a bus publication, control heartbeat, or evidence of recording.
use super::{Cadence, Progress, Remote, ReturnTiming, decode_proxy};
use anyhow::{Context as _, Result, ensure};
use gpui::{
    Application, Bounds, Context, RenderImage, Timer, Window, WindowBounds, WindowOptions, div,
    img, prelude::*, px, rgb, size,
};
use replay_processing::proxy::Packet;
use std::{
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(serde::Deserialize, PartialEq, Clone)]
struct Setup {
    epoch: u64,
    sources: Vec<String>,
    input_sources: Option<Vec<Option<String>>>,
    flows: Vec<String>,
    proxy_flows: Option<[String; 2]>,
    delay: u64,
    capture_lag: u64,
    #[serde(default)]
    publication_offset: u64,
    lookback: u64,
    #[serde(default)]
    current: bool,
    #[serde(default)]
    wait_until_us: u64,
}

impl Setup {
    fn missing(&self) -> &'static str {
        if self.current && self.wait_until_us == 0 {
            "No proxy · Try --current-wait"
        } else if self.current {
            "No proxy · Try one tick back"
        } else if self.proxy_flows.is_none()
            && self.publication_offset > self.lookback
            && self.flows.len() == 2
        {
            "HQ delayed · Use --proxies"
        } else {
            "Camera proxy unavailable"
        }
    }
}
#[derive(serde::Deserialize)]
struct Report {
    schema: String,
    #[serde(flatten)]
    setup: Setup,
    grain: u64,
    next: u64,
    timing: ReturnTiming,
}

struct Sample {
    reply_bytes: usize,
    report: Report,
    images: [Option<Arc<RenderImage>>; 2],
}

fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit() && !c.is_ascii_uppercase()
            }
        })
}

impl Sample {
    fn decode(packet: Packet, expected: Option<u64>) -> Result<Self> {
        let report: Report = serde_json::from_slice(&packet.report)?;
        let c = &report.setup;
        let n = c.flows.len();
        ensure!(
            report.schema == "replay-cameras-1"
                && c.epoch > 0
                && report.grain >= c.epoch
                && (!c.current || c.proxy_flows.is_some())
                && (c.wait_until_us == 0 || c.current && c.wait_until_us == 12_000)
                && c.lookback == u64::from(c.capture_lag > 0 && !c.current)
                && report
                    .next
                    .checked_sub(1 + c.lookback)
                    .and_then(|tick| c.epoch.checked_add(tick))
                    == Some(report.grain)
                && c.delay <= 1800
                && c.capture_lag <= 1800
                && (c.publication_offset == 0 || c.publication_offset < c.capture_lag)
                && matches!(n, 1 | 2)
                && c.sources.len() == n
                && [&c.sources, &c.flows]
                    .iter()
                    .all(|ids| ids.iter().all(|id| uuid(id)) && (n == 1 || ids[0] != ids[1]))
                && (n == 2 || packet.images[1].is_empty()),
            "Invalid camera identities"
        );
        if let Some(ids) = &c.input_sources {
            ensure!(
                ids.len() == n
                    && ids.iter().flatten().all(|id| uuid(id)
                        && !c.flows.contains(id)
                        && c.proxy_flows.as_ref().is_none_or(|p| !p.contains(id))),
                "Invalid production Source identities"
            );
        }
        if let Some(p) = &c.proxy_flows {
            ensure!(
                n == 2
                    && c.capture_lag > 0
                    && c.input_sources
                        .as_ref()
                        .is_some_and(|ids| ids.iter().all(Option::is_some))
                    && p[0] != p[1]
                    && p.iter()
                        .all(|id| uuid(id) && !c.flows.contains(id) && !c.sources.contains(id)),
                "Invalid proxy Flow identities"
            );
        }
        ensure!(
            expected.is_none_or(|epoch| epoch == c.epoch),
            "Camera session epoch mismatch"
        );
        let reply_bytes = packet.encoded_len();
        let images = packet.images.map(|bytes| {
            if bytes.is_empty() {
                None
            } else {
                decode_proxy(bytes).ok()
            }
        });
        Ok(Self {
            report,
            images,
            reply_bytes,
        })
    }
}

#[test]
fn camera_sample_must_match_session_and_lookback_not_the_feed_or_recording_tick() {
    fn packet(value: &serde_json::Value) -> Packet {
        Packet {
            report: serde_json::to_vec(value).unwrap(),
            ..Default::default()
        }
    }

    let mut report = serde_json::json!({
        "schema":"replay-cameras-1","epoch":100,"grain":132,"next":34,
        "capture_lag":3,"lookback":1,"delay":20,
        "sources":["ed180445-195c-4205-a442-f69c93ab277e"],
        "flows":["2ffe612f-e339-41a8-92cd-734eac0bca45"],
        "timing":{"service_us":500,"boundary_us":25000}
    });
    assert!(Sample::decode(packet(&report), Some(100)).is_ok());
    assert!(Sample::decode(packet(&report), Some(101)).is_err());
    let mut extra = packet(&report);
    extra.images[1] = vec![1];
    assert!(Sample::decode(extra, None).is_err());
    for grain in [113, 130, 133] {
        report["grain"] = grain.into();
        assert!(Sample::decode(packet(&report), None).is_err());
    }
    report["grain"] = 132.into();
    report["proxy_flows"] = serde_json::json!([
        "ff095c88-1938-4caa-b9c3-0e8e4a400003",
        "ff095c88-1938-4caa-b9c3-0e8e4a400004"
    ]);
    assert!(Sample::decode(packet(&report), None).is_err());
    report["sources"]
        .as_array_mut()
        .unwrap()
        .push("508e5b21-824c-4eda-9601-84be40958302".into());
    report["flows"]
        .as_array_mut()
        .unwrap()
        .push("3cb163ce-1bf7-4de4-9f72-43ab915da620".into());
    assert!(Sample::decode(packet(&report), None).is_err());
    report["input_sources"] = serde_json::json!([
        "ff095c88-1938-4caa-b9c3-0e8e4a400005",
        "ff095c88-1938-4caa-b9c3-0e8e4a400006"
    ]);
    assert!(Sample::decode(packet(&report), None).is_ok());
    let mut current = report.clone();
    current["wait_until_us"] = 12000.into();
    assert!(Sample::decode(packet(&current), None).is_err());
    current["current"] = true.into();
    assert!(Sample::decode(packet(&current), None).is_err());
    current["grain"] = 133.into();
    current["lookback"] = 0.into();
    assert!(Sample::decode(packet(&current), None).is_ok());
    current["proxy_flows"] = serde_json::Value::Null;
    assert!(Sample::decode(packet(&current), None).is_err());
    for duplicate in [
        &report["sources"][0],
        &report["input_sources"][1],
        &report["flows"][1],
        &report["proxy_flows"][1],
    ] {
        let mut bad = report.clone();
        bad["proxy_flows"][0] = duplicate.clone();
        assert!(Sample::decode(packet(&bad), None).is_err());
    }
    report["schema"] = "replay-output".into();
    assert!(Sample::decode(packet(&report), None).is_err());
}

struct Link {
    current: bool,
    wait: bool,
    cadence: Cadence,
    proxies: Option<[String; 2]>,
    remote: Remote,
    request: String,
    expected: Option<u64>,
}
impl Link {
    fn interval(&self, r: &Report, start: Instant) -> Duration {
        self.cadence
            .next_after(Some(&r.timing), start.elapsed(), r.setup.lookback)
    }

    fn measure(&self, count: usize) -> Result<()> {
        ensure!(
            (2..=super::delivery::LIMIT).contains(&count),
            "Expected 2–100 camera samples"
        );
        let mut clock = Progress::default();
        let mut window = super::delivery::Window::default();
        let mut adjustments = 0;
        let connected = Instant::now();
        let first = self.read()?;
        let setup_us = connected.elapsed().as_micros();
        observe(&mut clock, &first.report, connected)?;
        std::thread::sleep(
            self.interval(&first.report, connected)
                .saturating_sub(connected.elapsed()),
        );
        let setup = first.report.setup;
        for i in 0..count {
            let start = Instant::now();
            let s = self.read()?;
            let r = &s.report;
            ensure!(r.setup == setup, "Camera session changed");
            observe(&mut clock, r, start)?;
            let decoded = s.images.each_ref().map(Option::is_some);
            window.record_images(
                (setup.epoch, r.grain - setup.epoch),
                Some(&r.timing),
                &decoded[..setup.flows.len()],
                s.reply_bytes,
                (start, None),
                clock.expired(),
            );
            if i + 1 < count {
                let next = self.interval(r, start);
                adjustments += usize::from(next != self.cadence.interval());
                std::thread::sleep(next.saturating_sub(start.elapsed()));
            }
        }
        println!(
            "{}",
            serde_json::json!({
                "setup_us":setup_us,"clock_confirmed":!clock.stale(),"lookback":setup.lookback,"wait_until_us":setup.wait_until_us,
                "flows":setup.flows,"proxy_flows":setup.proxy_flows,"publication_offset":setup.publication_offset,
                "interval_ms":self.cadence.interval().as_millis(),"align50":matches!(self.cadence,Cadence::Aligned),
                "phase_adjustments":adjustments,"camera_requests":window.camera_summary(self.cadence.interval())
            })
        );
        Ok(())
    }

    fn read(&self) -> Result<Sample> {
        let sample = Sample::decode(
            self.remote
                .request(&self.remote.pictures, "cameras", self.request.as_bytes())?,
            self.expected,
        )?;
        ensure!(
            sample.report.setup.proxy_flows == self.proxies
                && sample.report.setup.current == self.current
                && (sample.report.setup.wait_until_us != 0) == self.wait,
            "Unexpected camera proxy Flows"
        );
        Ok(sample)
    }
    fn check(&self) -> Result<()> {
        let mut clock = Progress::default();
        let mut setup = None;
        for _ in 0..4 {
            let start = Instant::now();
            let s = self.read()?;
            let r = &s.report;
            ensure!(
                setup.as_ref().is_none_or(|a| a == &r.setup),
                "Camera session changed"
            );
            observe(&mut clock, r, start)?;
            if !clock.stale() {
                let n = r.setup.flows.len();
                let decoded = s.images[..n]
                    .iter()
                    .map(Option::is_some)
                    .collect::<Vec<_>>();
                println!(
                    "{}",
                    serde_json::json!({"epoch":r.setup.epoch,"grain":r.grain,"source_tick":r.grain-r.setup.epoch,
                    "flows":r.setup.flows,"sources":r.setup.sources,"input_sources":r.setup.input_sources,"decoded":decoded,"capture_lag":r.setup.capture_lag,
                    "lookback":r.setup.lookback,"wait_until_us":r.setup.wait_until_us,"next":r.next,"proxy_flows":r.setup.proxy_flows,"publication_offset":r.setup.publication_offset,
                    "bus_delay":r.setup.delay,"age_upper_us":r.timing.age_bound(start.elapsed().as_micros().try_into()?)})
                );
                ensure!(decoded.iter().all(|ok| *ok), "{}", r.setup.missing());
                return Ok(());
            }
            setup = Some(s.report.setup);
            std::thread::sleep(Duration::from_millis(25));
        }
        anyhow::bail!("No fresh advancing camera clock")
    }
}

fn observe(clock: &mut Progress, r: &Report, start: Instant) -> Result<()> {
    let origin = start
        .checked_sub(r.timing.prior_age(start.elapsed()))
        .context("Invalid camera age")?;
    ensure!(
        clock.observe(r.setup.epoch, r.grain, origin),
        "Camera clock went backwards"
    );
    Ok(())
}

struct View {
    focus: gpui::FocusHandle,
    copy_notice: Option<(String, Instant)>,
    missing: [Option<(u64, Instant)>; 2],
    sample: Option<Sample>,
    identity: Option<Setup>,
    clock: Progress,
    error: Option<String>,
}

impl View {
    fn copy_moment(&mut self, sampled: Option<(u64, u64, Instant)>, cx: &mut Context<Self>) {
        let notice = if let Some((epoch, grain, origin)) = sampled
            && !self.clock.stale()
            && origin.elapsed() < Progress::LIMIT
            && let Some(setup) = &self.identity
            && setup.epoch == epoch
            && let Some(spot) = crate::spot::Spot::new(epoch, grain, &setup.sources, &setup.flows)
        {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(spot.code()));
            format!("Copied {} · Paste in Replay", spot.tick)
        } else {
            "Not copied · Need fresh A + B".into()
        };
        self.copy_notice = Some((notice, Instant::now()));
        cx.notify();
    }

    fn update(&mut self, result: Result<Sample>, start: Instant, cx: &mut Context<Self>) {
        let result = result.and_then(|s| {
            if let Some(a) = &self.identity {
                let b = &s.report.setup;
                ensure!(
                    a.epoch != b.epoch || a == b,
                    "Camera identity changed during session"
                );
            }
            observe(&mut self.clock, &s.report, start)?;
            Ok(s)
        });
        if let Some(old) = self.sample.take() {
            for image in old.images.into_iter().flatten() {
                cx.drop_image(image, None);
            }
        }
        match result {
            Ok(s) => {
                if self.identity.as_ref() != Some(&s.report.setup) {
                    self.copy_notice = None;
                    self.missing = [None; 2];
                    self.identity = Some(s.report.setup.clone());
                }
                if !self.clock.stale() {
                    for (i, image) in s.images.iter().take(s.report.setup.flows.len()).enumerate() {
                        if image.is_none() {
                            self.missing[i] =
                                Some((s.report.grain - s.report.setup.epoch, Instant::now()));
                        }
                    }
                }
                self.sample = Some(s);
                self.error = None;
            }
            Err(e) => {
                self.clock.failed(&e.to_string());
                self.error = Some(format!("{e:#}"));
            }
        }
        cx.notify();
    }

    fn new(link: Arc<Link>, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                let start = Instant::now();
                let reader = link.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { reader.read() })
                    .await;
                let interval = match &result {
                    Err(_) => Duration::from_secs(1),
                    Ok(s) => link.interval(&s.report, start),
                };
                if this
                    .update(cx, |view, cx| view.update(result, start, cx))
                    .is_err()
                {
                    break;
                }
                Timer::after(interval.saturating_sub(start.elapsed())).await;
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(50)).await;
                if this
                    .update(cx, |view, cx| {
                        if view.clock.mark_expired() || view.clock.mark_age_warning() {
                            cx.notify()
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            focus: cx.focus_handle(),
            copy_notice: None,
            missing: [None; 2],
            sample: None,
            identity: None,
            clock: Progress::new(true, Cadence::Fast),
            error: None,
        }
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        let compact = size.width < px(890.) || size.height < px(355.);
        let amber = rgb(0xffb473);
        let muted = rgb(0xadbed0);
        let mut view = div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .p_5()
            .gap_4()
            .when(compact, |v| v.p_2().gap_1().text_sm())
            .bg(rgb(0x101823))
            .text_color(rgb(0xf2f6fa));
        let mut header = div()
            .flex()
            .justify_between()
            .items_center()
            .child(
                div()
                    .when(!compact, |el| el.text_2xl())
                    .child("Camera inputs"),
            )
            .child(div().text_sm().text_color(muted).child(if compact {
                "Before replay"
            } else {
                "Before replay   ·   Read only"
            }));
        let Some(s) = &self.sample else {
            return view.child(header).child(
                div().text_color(amber).child(
                    self.error
                        .clone()
                        .unwrap_or_else(|| "Connecting to cameras…".into()),
                ),
            );
        };
        let r = &s.report;
        let stale = self.clock.stale();
        if r.setup.flows.len() == 2 {
            let sampled = self
                .clock
                .last
                .filter(|_| !stale && s.images.iter().all(Option::is_some));
            // Capture the picture at press, not release: even a short click
            // spans several Grains at 50 Hz.
            header = header.child(
                div()
                    .text_sm()
                    .px_2()
                    .py_1()
                    .text_color(if sampled.is_some() {
                        rgb(0x87caff)
                    } else {
                        muted
                    })
                    .child("C · Copy moment")
                    .when(sampled.is_some(), |el| {
                        el.cursor_pointer()
                            .hover(|el| el.bg(rgb(0x25435b)))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |v, _, _, cx| {
                                    v.copy_moment(sampled, cx);
                                }),
                            )
                    }),
            );
            view = view.on_key_down(cx.listener(move |v, event: &gpui::KeyDownEvent, _, cx| {
                if !event.is_held
                    && event.keystroke.modifiers == Default::default()
                    && event.keystroke.key == "c"
                {
                    v.copy_moment(sampled, cx);
                }
            }));
        }
        // Pick the layout giving two uncropped 16:9 pictures more area.
        let stack = r.setup.flows.len() == 2
            && size.width < (size.height - px(if compact { 112. } else { 210. })) * (16. / 9.);
        let mut strip = div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .when(stack, |v| v.flex_col());
        for i in 0..r.setup.flows.len() {
            let mut panel = div()
                .flex()
                .flex_col()
                .gap_2()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .when(compact, |p| p.gap_0());
            let mut picture = div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x070c12));
            let available = s.images[i].is_some() && !stale;
            picture = if stale {
                picture.child(div().text_color(amber).child(self.clock.label()))
            } else if let Some(image) = &s.images[i] {
                picture.child(
                    img(image.clone())
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                )
            } else {
                picture.child(div().text_color(amber).child(r.setup.missing()))
            };
            let incident = self.missing[i]
                .filter(|(_, at)| available && at.elapsed() < Duration::from_secs(3));
            panel = panel
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .when(!compact, |el| el.text_lg())
                        .text_color(if available { rgb(0x7de1c4) } else { amber })
                        .child(format!("Camera {}", ["A", "B"][i]))
                        .when_some(incident, |el, (tick, _)| {
                            let label = if compact {
                                format!("Proxy miss · {tick}")
                            } else {
                                format!("Proxy missed at {tick}")
                            };
                            el.child(div().text_sm().text_color(amber).child(label))
                        }),
                )
                .child(picture);
            strip = strip.child(panel);
        }
        view = view.child(header).child(strip);
        let age = match self.clock.last {
            Some((_, _, origin)) if !stale && s.images.iter().any(Option::is_some) => {
                let ms = origin.elapsed().as_micros().div_ceil(1000);
                if compact {
                    format!("Age ≤ {ms} ms")
                } else {
                    format!("Input age at render ≤ {ms} ms")
                }
            }
            _ => "No fresh picture".to_owned(),
        };
        view.child(
            div()
                .flex()
                .flex_wrap()
                .justify_between()
                .text_sm()
                .child(
                    div()
                        .when(self.clock.age_warning(), |el| el.text_color(amber))
                        .child(if compact {
                            format!("Tick {} · {age}", r.grain - r.setup.epoch)
                        } else {
                            format!("{age}   ·   Source tick {}", r.grain - r.setup.epoch)
                        }),
                )
                .when(r.setup.flows.len() == 2, |el| {
                    if let Some((notice, _)) = self
                        .copy_notice
                        .as_ref()
                        .filter(|(_, at)| at.elapsed() < Duration::from_secs(3))
                    {
                        el.child(notice.clone())
                    } else {
                        el
                    }
                })
                .when(!compact, |el| {
                    el.child(div().text_color(muted).child(format!(
                        "{}   ·   {}   ·   Feed delay {:.2} s",
                        if r.setup.proxy_flows.is_some() {
                            "MXL proxies"
                        } else {
                            "HQ thumbnails"
                        },
                        if r.setup.wait_until_us > 0 {
                            "Current · Wait to 12 ms"
                        } else if r.setup.lookback == 0 {
                            "Current"
                        } else {
                            "20 ms back"
                        },
                        r.setup.delay as f64 / 50.
                    )))
                }),
        )
    }
}

pub(crate) fn start(args: &[OsString], check: bool, expected: Option<u64>) -> Result<()> {
    let [host, path, extra @ ..] = args else {
        anyhow::bail!("Expected HOST SESSION [INPUT_DOMAIN [--proxies FLOW_A FLOW_B]]")
    };
    let (extra, measure) = match extra {
        [flag, count, rest @ ..] if check && flag == "--measure" => (
            rest,
            Some(
                count
                    .to_str()
                    .context("Expected camera sample count")?
                    .parse::<usize>()?,
            ),
        ),
        _ => (extra, None),
    };
    let (extra, cadence) = match extra {
        [rest @ .., flag] if flag == "--align50" && (!check || measure.is_some()) => {
            (rest, Cadence::Aligned)
        }
        _ => (extra, Cadence::Fast),
    };
    let (extra, current, wait) = match extra {
        [rest @ .., flag] if flag == "--current" => (rest, true, false),
        [rest @ .., flag] if flag == "--current-wait" => (rest, true, true),
        _ => (extra, false, false),
    };
    let (extra, proxies) = match extra {
        [dir, flag, a, b] if flag == "--proxies" => {
            let ids = [a, b].map(|v| v.to_str().unwrap_or_default().to_owned());
            ensure!(
                ids[0] != ids[1] && ids.iter().all(|s| uuid(s)),
                "Expected two distinct proxy UUIDs"
            );
            (std::slice::from_ref(dir), Some(ids))
        }
        _ => (extra, None),
    };
    ensure!(
        !current || proxies.is_some(),
        "--current requires dedicated --proxies"
    );
    let request = match extra {
        [] => "cameras".into(),
        [dir] if dir.to_str().is_some_and(|s| s.starts_with("/dev/shm/")) => {
            let path = dir.to_str().unwrap();
            if let Some([a, b]) = &proxies {
                let mode = if wait {
                    "cameras-current-wait"
                } else if current {
                    "cameras-current"
                } else {
                    "cameras-proxy"
                };
                format!("{mode} {a} {b} {path}")
            } else {
                format!("cameras {path}")
            }
        }
        _ => anyhow::bail!("Expected external input domain under /dev/shm"),
    };
    let link = Arc::new(Link {
        current,
        wait,
        cadence,
        proxies,
        remote: Remote::new(
            host.to_str().unwrap_or_default(),
            path.to_str().unwrap_or_default(),
        )?,
        request,
        expected,
    });
    if let Some(count) = measure {
        return link.measure(count);
    }
    if check {
        return link.check();
    }
    Application::new().run(move |cx| {
        let bounds = Bounds::centered(None, size(px(1040.), px(450.)), cx);
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let view = View::new(link, cx);
                    window.focus(&view.focus);
                    view
                })
            },
        )
        .expect("open camera monitor");
        cx.activate(true);
    });
    Ok(())
}
