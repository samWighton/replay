//! Independent confidence samples in presentation order, including gaps.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Arc;
#[path = "overview.rs"]
mod overview;
#[path = "proxy_gap.rs"]
mod proxy_gap;

#[derive(Default)]
pub(super) struct Scan {
    running: bool,
    timer: Option<gpui::Task<()>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Images {
    JpegBase64(#[serde(deserialize_with = "decode")] Vec<Frame>),
    Omitted(Reason),
}

#[derive(Deserialize)]
pub(super) enum Reason {
    #[serde(rename = "report_limit")]
    ReportLimit,
}

#[derive(Clone)]
pub(super) struct Frame {
    bytes: usize,
    pub(super) image: Option<Arc<gpui::RenderImage>>,
}

impl Frame {
    pub(super) fn agrees(&self, proof: &Option<Arc<gpui::RenderImage>>) -> bool {
        match (&self.image, proof) {
            (Some(sample), Some(expected)) => sample
                .as_bytes(0)
                .is_some_and(|pixels| expected.as_bytes(0) == Some(pixels)),
            // Absence is checked against the corresponding receipt.
            // In particular the monitor can miss a published picture.
            _ => true,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Cameras {
    Samples(#[serde(deserialize_with = "camera_frames")] Vec<(usize, u64, Frame)>),
    Omitted(Reason),
}

impl Cameras {
    pub(super) fn valid(&self, r: &Report, base: u64) -> bool {
        let Some(start) = r.replay_start else {
            return false;
        };
        let Self::Samples(frames) = self else {
            return true;
        };
        frames.len() == r.grade.replay_ticks()
            && frames.iter().enumerate().all(|(j, (id, grain, frame))| {
                let Some(source) = r.replayed(start + j) else {
                    return false;
                };
                *id == r.grade.camera(start + j)
                    && *id < 8
                    && base.checked_add(source as u64) == Some(*grain)
                    && frame.image.is_none()
                        == (mask(&r.desk.missing_masks, source) & (1 << id) != 0)
            })
    }
}

// At most one alternative per output. A camera Grain can serve
// several repeats, including a cut away and back at reduced speed.
#[derive(Deserialize)]
pub(super) struct Alternatives(#[serde(deserialize_with = "candidates")] Vec<Candidate>);

struct Candidate(usize, u64, Frame);

fn candidates<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<Candidate>, D::Error> {
    use serde::de::Error;
    let rows = Vec::<(usize, u64, Option<String>)>::deserialize(d)?;
    if !(1..=200).contains(&rows.len()) {
        return Err(D::Error::custom("Invalid alternative proxy count"));
    }
    rows.into_iter()
        .map(|(id, grain, entry)| Ok(Candidate(id, grain, frame(entry.as_deref())?)))
        .collect()
}

impl Alternatives {
    pub(super) fn agrees_at(&self, id: usize, grain: u64, frame: &Frame) -> bool {
        self.0.iter().all(|Candidate(camera, time, sample)| {
            (*camera, *time) != (id, grain) || sample.agrees(&frame.image)
        })
    }
    pub(super) fn valid(&self, r: &Report, cameras: Option<&Cameras>) -> bool {
        let (Some(receipt), Some(entry), Some(base), Some(Cameras::Samples(selected))) =
            (&r.grade.recut, r.replay_start, r.first_grain, cameras)
        else {
            return false;
        };
        let mut keys = Vec::new();
        for i in entry..entry + r.grade.replay_ticks() {
            if let Some(id) = receipt.other_camera(i) {
                let Some(source) = r.replayed(i) else {
                    return false;
                };
                keys.push((source, id));
            }
        }
        keys.sort_unstable();
        keys.dedup();
        !keys.is_empty()
            && self.0.len() == keys.len()
            && self
                .0
                .iter()
                .zip(keys)
                .all(|(Candidate(id, grain, sample), (source, camera))| {
                    *id == camera
                        && camera < 8
                        && base.checked_add(source as u64) == Some(*grain)
                        && sample.image.is_none()
                            == (mask(&r.desk.missing_masks, source) & (1 << camera) != 0)
                        && selected.iter().all(|(other, time, chosen)| {
                            (id, grain) != (other, time) || sample.agrees(&chosen.image)
                        })
                })
    }

    fn at(&self, r: &Report, i: usize) -> Option<&Candidate> {
        let id = r.grade.recut.as_ref()?.other_camera(i)?;
        let grain = r.first_grain? + r.replayed(i)? as u64;
        let j = self
            .0
            .binary_search_by_key(&(grain, id), |c| (c.1, c.0))
            .ok()?;
        self.0.get(j)
    }
}

impl Report {
    fn other_picture(&self, i: usize) -> Option<gpui::Div> {
        let proof = self.grade.programme.proof.as_ref()?;
        let Candidate(id, grain, sample) = proof.other_edit.as_ref()?.at(self, i)?;
        let angle = char::from(b'A' + *id as u8);
        let issue = self.grade.recut.as_ref()?.alternate_issue(self, i);
        Some(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_1()
                .child(text(
                    format!("Other edit · Camera {angle} proxy"),
                    if issue.is_some() { AMBER } else { MUTED },
                ))
                .child(proof::picture(
                    &sample.image,
                    240.,
                    "Other proxy not sampled",
                ))
                .child(text(format!("Grain {grain} · Not selected"), MUTED)),
        )
    }
}

fn camera_frames<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<(usize, u64, Frame)>, D::Error> {
    use serde::de::Error;
    let rows = Vec::<(usize, u64, Option<String>)>::deserialize(d)?;
    if !(2..=200).contains(&rows.len()) {
        return Err(D::Error::custom("Invalid original proxy count"));
    }
    let mut frames: Vec<(usize, u64, Frame)> = Vec::with_capacity(rows.len());
    for (id, grain, entry) in &rows {
        // Two presentations of one camera Grain share a single sample.
        // The same timestamp from another camera is a different Flow.
        // A cut away and back can revisit the same Grain. Compare
        // explicit samples with the first occurrence, while "=" may
        // only refer to the immediately preceding presentation.
        let same = |(camera, time, _): &(usize, u64, Frame)| (camera, time) == (id, grain);
        let sample = if let Some(first) = frames.iter().position(same) {
            let decoded = &frames[first].2;
            let repeated = rows.len() > 50
                && entry.as_deref() == Some("=")
                && frames.last().is_some_and(same)
                && decoded.image.is_some();
            if !repeated && &rows[first].2 != entry {
                return Err(D::Error::custom("Conflicting camera samples for one Grain"));
            }
            decoded.clone()
        } else {
            frame(entry.as_deref())?
        };
        frames.push((*id, *grain, sample));
    }
    Ok(frames)
}

fn decode<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<Frame>, D::Error> {
    use serde::de::Error;
    let data = Vec::<Option<String>>::deserialize(d)?;
    if !(2..=200).contains(&data.len()) {
        return Err(D::Error::custom("Invalid replay JPEG count"));
    }
    let mut frames: Vec<Frame> = Vec::with_capacity(data.len());
    for entry in &data {
        let next = if data.len() > 50 && entry.as_deref() == Some("=") {
            frames
                .last()
                .filter(|f| f.image.is_some())
                .ok_or_else(|| D::Error::custom("No preceding JPEG"))?
                .clone()
        } else {
            frame(entry.as_deref())?
        };
        frames.push(next);
    }
    Ok(frames)
}

pub(super) fn frame<E: serde::de::Error>(entry: Option<&str>) -> std::result::Result<Frame, E> {
    let Some(encoded) = entry else {
        return Ok(Frame {
            bytes: 0,
            image: None,
        });
    };
    let bytes = STANDARD.decode(encoded).map_err(E::custom)?;
    if bytes.len() > replay_processing::proxy::MAX_JPEG {
        return Err(E::custom("Oversized return JPEG"));
    }
    let image = proof::decode(&bytes).map_err(E::custom)?;
    Ok(Frame {
        bytes: bytes.len(),
        image: Some(image),
    })
}

impl Images {
    pub(super) fn matches(&self, m: &monitor::Monitor, start: usize, len: usize) -> bool {
        let Self::JpegBase64(frames) = self else {
            return true;
        };
        frames.len() == len
            && frames.iter().enumerate().all(|(j, f)| {
                m.turn_us
                    .get(start + j)
                    .is_some_and(|turn| turn.3 == f.bytes && turn.2.is_some() == f.image.is_some())
            })
    }
}

impl Report {
    fn replay_faults(&self, i: usize) -> (Option<&'static str>, bool, Option<&'static str>) {
        let p = &self.grade.programme;
        let proxy = self.replayed(i).is_some_and(|source| {
            mask(&self.desk.missing_masks, source) & (1 << self.grade.camera(i)) != 0
        });
        let monitor = p.monitor.as_ref().and_then(|m| match m.turn_us[i].2 {
            None => Some("missing"),
            Some(us) if us >= PERIOD => Some("late"),
            _ => None,
        });
        (p.fault_at(i), proxy, monitor)
    }

    fn next_replay_issue(&self, i: usize) -> Option<usize> {
        let first = self.replay_start?;
        let end = first + self.grade.replay_ticks();
        (i + 1..end)
            .chain(first..i)
            .find(|&at| self.new_issue(at).is_some())
    }

    // Programme continuity crosses cuts and speed changes. A separate
    // JPEG miss does not lengthen a gap in the clocked output.
    fn programme_gap(&self, i: usize) -> Option<(usize, Option<usize>)> {
        let first = self.replay_start?;
        let end = first + self.grade.replay_ticks();
        let failed = |at| self.grade.programme.fault_at(at).is_some();
        if !(first..end).contains(&i) || !failed(i) {
            return None;
        }
        let start = (first..i)
            .rev()
            .find(|&at| !failed(at))
            .map_or(first, |at| at + 1);
        let next = (i + 1..end).find(|&at| !failed(at));
        Some((next.unwrap_or(end) - start, next))
    }

    fn new_issue(&self, at: usize) -> Option<&'static str> {
        let (programme, proxy, monitor) = self.replay_faults(at);
        // An input gap on the outgoing camera cannot explain a gap
        // on the incoming camera, even at the same original timestamp.
        let (old, missed, returned) = if Some(at) == self.replay_start || self.angle_change(at) {
            (None, false, None)
        } else {
            self.replay_faults(at - 1)
        };
        if programme.is_some() && programme != old {
            programme
        } else if proxy && !missed {
            Some("Proxy gap")
        } else if monitor.is_some() && monitor != returned {
            Some(if monitor == Some("late") {
                "Late return"
            } else {
                "Return gap"
            })
        } else {
            None
        }
    }

    fn scan_step(&self, i: usize) -> Option<(usize, bool)> {
        let next = self.return_step(i, "right")?;
        let stop = self.return_step(next, "right").is_none() || self.new_issue(next).is_some();
        Some((next, stop))
    }

    pub(super) fn return_step(&self, i: usize, key: &str) -> Option<usize> {
        let first = self.replay_start?;
        let last = first + self.grade.replay_ticks() - 1;
        match key {
            "home" => Some(first),
            "end" => Some(last),
            "pageup" if last - first >= 50 => Some(i.saturating_sub(50).max(first)),
            "pagedown" if last - first >= 50 => Some((i + 50).min(last)),
            "left" if i > first => Some(i - 1),
            "right" if i < last => Some(i + 1),
            "up" | "down" if self.grade.replay_repeats.is_some() => {
                let insert = self.insert()?;
                let original = insert.timestamp(i as u64)?;
                let phase = i as u64 - insert.presentations(original)?.start;
                let target = if key == "up" {
                    original.checked_sub(1)?
                } else {
                    original.checked_add(1)?
                };
                let span = insert.presentations(target)?;
                Some((span.start + phase.min(span.end - span.start - 1)) as usize)
            }
            "n" => self.next_replay_issue(i),
            "d" => self
                .grade
                .recut
                .as_ref()?
                .next_difference(first, last + 1, i),
            "s" => {
                let (a, b) = self.grade.slow_section?;
                let out = first + a + (b - a) * self.grade.replay_repeats?;
                // At a trimmed end there is no 1× return to jump to.
                [first + a, out]
                    .into_iter()
                    .filter(|&t| t <= last && t != i)
                    .min_by_key(|&t| (t < i, t))
            }
            "c" => self.proxy_gap(i)?.resume,
            "r" => self.programme_gap(i)?.1,
            "j" => (i + 1..=last)
                .chain(first + 1..=i)
                .find(|&at| self.angle_change(at)),
            _ => None,
        }
    }
}

impl View {
    fn programme_gap_row(&self, i: usize, cx: &Context<Self>) -> Option<gpui::Div> {
        let (length, next) = self.report.programme_gap(i)?;
        let label = format!("Programme gap in replay · {} ms", length * 20);
        let row = row().justify_between().child(text(label, AMBER));
        let Some(next) = next else {
            return Some(row.child(text("Through replay end", AMBER)));
        };
        let angle = self.report.grade.angle(next);
        let link = format!(
            "R  Next on-time Programme · {angle} in {} ms ›",
            (next - i) * 20
        );
        Some(
            row.child(
                text(link, BLUE)
                    .id("next-programme")
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.stop_scan();
                        v.slot = next + v.report.delay(v.anchor);
                        cx.notify();
                    })),
            ),
        )
    }

    pub(super) fn stop_scan(&mut self) {
        self.scan = Scan::default();
    }
    fn toggle_scan(&mut self, cx: &mut Context<Self>) {
        if self.scan.running {
            self.stop_scan();
        } else {
            let delay = self.report.delay(self.anchor);
            if self
                .report
                .return_step(self.slot - delay, "right")
                .is_none()
            {
                self.slot = self.report.replay_start.unwrap() + delay;
                if self.report.new_issue(self.slot - delay).is_some() {
                    self.stop_scan();
                    cx.notify();
                    return;
                }
            }
            self.scan.running = true;
        }
        cx.notify();
    }

    // Arm only when the selected picture is rendered. A stalled desk
    // slows the inspection instead of skipping over evidence.
    pub(super) fn schedule_scan(&mut self, cx: &mut Context<Self>) {
        if !self.scan.running || self.scan.timer.is_some() {
            return;
        }
        let delay = self.report.delay(self.anchor);
        let Some((next, stop)) = self.report.scan_step(self.slot - delay) else {
            self.stop_scan();
            return;
        };
        let selection = (self.anchor, self.slot);
        self.scan.timer = Some(cx.spawn(async move |this, cx| {
            gpui::Timer::after(std::time::Duration::from_millis(100)).await;
            let _ = this.update(cx, |view, cx| {
                view.scan.timer = None;
                if !view.showing_return || (view.anchor, view.slot) != selection {
                    view.stop_scan();
                    return;
                }
                view.slot = next + delay;
                view.scan.running = !stop;
                cx.notify();
            });
        }));
    }

    fn selected_return(&self) -> Option<&Images> {
        if self.anchor < 4 {
            return None;
        }
        self.report
            .replayed(self.slot.checked_sub(self.report.delay(self.anchor))?)?;
        self.report
            .grade
            .programme
            .monitor
            .as_ref()?
            .images
            .as_ref()
    }
    pub(super) fn open_return(&mut self, cx: &mut Context<Self>) {
        if matches!(self.selected_return(), Some(Images::JpegBase64(_))) {
            self.showing_return = true;
            cx.notify();
        }
    }
    pub(super) fn return_button(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        Some(match self.selected_return()? {
            Images::Omitted(_) => text("Images over limit", MUTED).into_any_element(),
            Images::JpegBase64(_) => text("Space  Return ›", BLUE)
                .id("return-frame")
                .cursor_pointer()
                .bg(rgb(PANEL))
                .px_2()
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(|v, _, _, cx| v.open_return(cx)))
                .into_any_element(),
        })
    }
    pub(super) fn return_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let r = &self.report;
        let p = &r.grade.programme;
        let i = self.slot - r.delay(self.anchor);
        let source = r.replayed(i).unwrap();
        let j = i - r.replay_start.unwrap();
        let Images::JpegBase64(frames) = self.selected_return().unwrap() else {
            unreachable!()
        };
        let fault = p.fault_at(i);
        let cameras = p.proof.as_ref().and_then(|proof| proof.cameras.as_ref());
        let pictures = match cameras {
            Some(Cameras::Samples(samples)) => {
                let (_, grain, input) = &samples[j];
                let angle = r.grade.angle(i);
                let gap = r.mark_gap(i);
                let hq = gap.map_or_else(
                    || "HQ held".to_owned(),
                    |gap| format!("HQ rejected · Gap {gap}"),
                );
                let side = |id: &'static str| {
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .id(id)
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(0x25435b)))
                };
                row()
                    .child(
                        side("camera-sample")
                            .on_click(cx.listener(move |v, _, _, cx| v.inspect_proxy(i, cx)))
                            .child(text(
                                format!("{angle} proxy · {hq}"),
                                if gap.is_some() { AMBER } else { MUTED },
                            ))
                            .child(if let Some(gap) = r.proxy_gap(i) {
                                self.gap_panel(gap, cx)
                            } else {
                                proof::picture(&input.image, 240., "Camera proxy not sampled")
                            })
                            .child(text(format!("Grain {grain} · Inspect proxy ›"), BLUE)),
                    )
                    // Keep both moving pictures at a constant size through cuts.
                    // Pausing or jumping to a difference reveals the alternative.
                    .when(!self.scan.running, |line| line.children(r.other_picture(i)))
                    .child(
                        side("programme-sample")
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.stop_scan();
                                v.slot = i + v.report.delay(6);
                                v.anchor = 6;
                                v.showing_return = false;
                                cx.notify();
                            }))
                            .child(text("Independent Programme return", MUTED))
                            .child(proof::picture(&frames[j].image, 240., "No JPEG received"))
                            .child(text(
                                format!("Grain {} · Inspect return ›", p.first + i as u64),
                                BLUE,
                            )),
                    )
            }
            _ => div()
                .when(cameras.is_some(), |el| {
                    el.child(text("Camera sequence over report limit", MUTED))
                })
                .child(proof::picture(&frames[j].image, 320., "No JPEG received")),
        };
        let received = p.monitor.as_ref().unwrap().turn_us[i].2;
        let status = match received {
            None => "Missing return".to_owned(),
            Some(us) => format!(
                "{}return +{:.3} ms",
                if us >= PERIOD { "Late " } else { "JPEG " },
                us as f64 / 1000.
            ),
        };
        div().id("return-review").track_focus(&self.focus).size_full().overflow_y_scroll().bg(rgb(0x0e1722)).text_sm().text_color(rgb(0xf2f6fa)).p_4()
            .on_key_down(cx.listener(|v,e:&gpui::KeyDownEvent,_,cx|{
                let key=e.keystroke.key.as_str();
                if e.keystroke.modifiers!=Default::default() || e.is_held && !matches!(key,"left"|"right"|"up"|"down"){return;}
                if key=="l"{v.toggle_scan(cx);return;}
                if matches!(key,"escape"|"space"){v.stop_scan();v.showing_return=false;}
                else if key=="h"{v.trace_hq(cx);return;}
                else {
                    let delay=v.report.delay(v.anchor);
                    let Some(next)=v.report.return_step(v.slot-delay,key) else{return;};
                    v.stop_scan();
                    v.slot=next+delay;
                }
                cx.notify();
            }))
            .child(div().flex().flex_col().gap_2()
                .child(row().justify_between().child("Synthetic MXL rehearsal · Independent Programme return")
                    .child(text(if self.scan.running{"L  Pause scan"}else if j+1==frames.len(){"L  Scan from start"}else{"L  Scan · 10 fps"},if self.scan.running{MINT}else{BLUE})
                        .id("scan").cursor_pointer().hover(|el|el.bg(rgb(0x25435b)))
                        .on_click(cx.listener(|v,_,_,cx|v.toggle_scan(cx))))
                    .child(text("Esc · Back to timing",BLUE).id("back").cursor_pointer().on_click(cx.listener(|v,_,_,cx|{v.stop_scan();v.showing_return=false;cx.notify();}))))
                .child(row().justify_between()
                    .child(format!("{}Planned {} · Picture {} · {:.2} s old",r.speed_at(i),r.grade.angle(i),r.replay_position(i),(i+r.programme_delay()-source) as f64/50.))
                    .child(text(format!("Programme: {}",fault.unwrap_or("On time")),if fault.is_some(){AMBER}else{MINT}))
                    .child(text(status,if received.is_none_or(|us|us>=PERIOD){AMBER}else{BLUE})))
                .child(pictures)
                .children(self.shot_row(i,cx))
                .children(self.edit_row(i,cx))
                .children(self.section_row(i,cx))
                .when(frames.len()>50,|el|el.child(self.replay_overview(i,cx)))
                .child(self.retention_row(String::new(),MUTED,cx))
                .child(p.monitor_detail(i))
                .children(self.programme_gap_row(i,cx))
                .child(row().justify_between()
                    .child(text(if matches!(cameras,Some(Cameras::Samples(_))){
                        format!("Output Flow {}",p.flow.as_deref().unwrap())
                    }else{format!("Output {}   ·   Flow {}",p.first+i as u64,p.flow.as_deref().unwrap())},MUTED))
                    .children(self.trace_button(cx)))
                .child(row().flex_wrap()
                    .child(text(if frames.len()>50{
                        "← →  Output    ↑ ↓  Original    PgUp / PgDn  1 s    J  Cut    Space  Back"
                    }else if r.grade.replay_repeats.is_some(){
                        "← →  Output     ↑ ↓  Original     Home / End  Bounds     J  Cut     Space  Back"
                    }else{"← →  Picture     Home / End  Bounds     J  Angle change     Space  Back to timing"},BLUE))
                    .when_some(r.next_replay_issue(i),|el,next|el.child(
                        text(format!("N  {} · {} {} ›",r.new_issue(next).unwrap(),r.grade.angle(next),r.replay_position(next)),AMBER)
                        .id("return-issue").cursor_pointer().on_click(cx.listener(move|v,_,_,cx|{
                            v.stop_scan();
                            v.slot=next+v.report.delay(v.anchor);
                            cx.notify();
                        }))
                    ))))
    }
}

#[test]
fn stepping_between_originals_respects_both_speed_changes() {
    let mut r = super::tests::fixture();
    r.schema = "replay-window-12".into();
    r.replay_start = Some(50);
    r.replay_source = Some(10);
    r.grade.replay_len = Some(25);
    r.grade.replay_repeats = Some(4);
    r.grade.slow_section = Some((5, 20));
    assert!(r.valid_length());
    assert_eq!(r.grade.replay_ticks(), 70);
    assert_eq!(r.speed_at(54), "1× ");
    assert_eq!(r.speed_at(55), "¼× ");
    assert_eq!(r.replay_position(54), "14");
    assert_eq!(r.replay_position(55), "15 (1/4)");
    assert_eq!(r.replay_position(114), "29 (4/4)");
    assert_eq!(r.replay_position(115), "30");
    assert_eq!(r.return_step(54, "down"), Some(55));
    assert_eq!(r.return_step(58, "up"), Some(54));
    assert_eq!(r.return_step(114, "down"), Some(115));
    assert_eq!(r.return_step(115, "up"), Some(111));
    assert_eq!(r.return_step(119, "down"), None);
    assert_eq!(r.return_step(50, "up"), None);
    assert_eq!(r.return_step(50, "s"), Some(55));
    assert_eq!(r.return_step(55, "s"), Some(115));
    assert_eq!(r.return_step(115, "s"), Some(55));
    r.grade.slow_section = Some((5, 25));
    assert_eq!(r.return_step(55, "s"), None);
    assert_eq!(r.return_step(56, "s"), Some(55));
    r.grade.slow_section = Some((0, 10));
    assert_eq!(r.return_step(90, "s"), Some(50));
    for section in [
        None,
        Some((0, 25)),
        Some((2, 1)),
        Some((5, 5)),
        Some((1, usize::MAX)),
    ] {
        r.grade.slow_section = section;
        assert!(!r.valid_length());
    }
}

#[test]
fn scan_stops_for_a_second_camera_gap_between_repeats() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_len = Some(12);
    r.grade.replay_repeats = Some(4);
    r.grade.replay_cut = Some((50, 1, 55, 5));
    r.desk.missing_masks = vec![(9, 34)];
    assert_eq!(r.next_replay_issue(50), Some(54));
    assert_eq!(r.new_issue(54), Some("Proxy gap"));
    assert_eq!(r.scan_step(54), Some((55, true)));
    assert_eq!(r.next_replay_issue(54), Some(55));
    assert_eq!(r.next_replay_issue(55), Some(54));
    assert_eq!(r.scan_step(55), Some((56, false)));
}

#[test]
fn programme_recovery_follows_output_across_cuts_and_stops_at_replay_end() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    r.grade.programme.black_staged = (49..57).chain(73..77).collect();
    r.grade.programme.offset_us[57] = None;
    r.grade.programme.offset_us[58] = Some(PERIOD);
    r.desk.missing_masks = vec![(17, 32)];
    assert_eq!(r.programme_gap(49), None);
    assert_eq!(r.programme_gap(50), Some((9, Some(59))));
    assert_eq!(r.programme_gap(58), Some((9, Some(59))));
    assert_eq!(r.return_step(56, "r"), Some(59));
    assert!(r.replay_faults(59).1);
    assert_eq!(r.return_step(59, "r"), None);
    assert_eq!(r.programme_gap(73), Some((2, None)));
    assert_eq!(r.return_step(74, "r"), None);
}

#[test]
fn next_issue_skips_an_ongoing_black_run_but_stops_for_a_new_proxy_miss() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.replay_source = Some(8);
    r.grade.replay_cut = Some((50, 1, 57, 5));
    r.grade.programme.black_staged = (57..75).collect();
    r.desk.missing_masks = vec![(19, 32)];
    assert_eq!(r.next_replay_issue(50), Some(57));
    assert_eq!(r.next_replay_issue(57), Some(61));
    assert_eq!(r.next_replay_issue(61), Some(57));
    assert_eq!(r.next_replay_issue(74), Some(57));
    assert_eq!(r.scan_step(55), Some((56, false)));
    assert_eq!(r.scan_step(56), Some((57, true)));
    assert_eq!(r.scan_step(57), Some((58, false)));
    assert_eq!(r.scan_step(60), Some((61, true)));
    assert_eq!(r.scan_step(73), Some((74, true)));
    assert_eq!(r.scan_step(74), None);
}

#[test]
fn alternative_proxy_is_bound_to_changed_camera_original_and_sampling_mask() {
    use serde_json::json;
    let mut r = super::tests::fixture();
    r.first_grain = Some(1000);
    r.replay_start = Some(50);
    r.replay_source = Some(10);
    r.grade.replay_len = Some(2);
    r.grade.replay_repeats = Some(4);
    r.grade.replay_cut = Some((50, 1, 53, 5));
    r.grade.recut = Some(
        serde_json::from_value(json!({
            "previous":[1,55,5],"requested":[1,53,5],"first_change":53,
            "notice":1,"held":255,"start_us":20,"finish_us":21,"outcome":"accepted"
        }))
        .unwrap(),
    );
    r.desk.missing_masks = vec![(10, 2), (11, 2)];
    let selected = Cameras::Samples(Vec::new());
    let read = |rows| serde_json::from_value::<Alternatives>(rows).unwrap();
    let correct = read(json!([[1, 1010, null], [1, 1011, null]]));
    assert!(correct.valid(&r, Some(&selected)));
    assert!(correct.at(&r, 52).is_none());
    assert_eq!(correct.at(&r, 53).unwrap().1, 1010);
    assert_eq!(correct.at(&r, 54).unwrap().1, 1011);
    assert!(correct.at(&r, 55).is_none());
    for rows in [
        json!([[1, 1010, null]]),
        json!([[1, 1011, null], [1, 1010, null]]),
        json!([[1, 1010, null], [1, 1010, null]]),
        json!([[5, 1010, null], [1, 1011, null]]),
    ] {
        assert!(!read(rows).valid(&r, Some(&selected)));
    }
    r.desk.missing_masks.pop();
    assert!(!correct.valid(&r, Some(&selected)));
}

#[test]
fn original_proxy_sequence_follows_original_ticks_even_for_missing_hq() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(574);
    r.replay_source = Some(127);
    r.grade.replay_len = Some(2);
    r.grade.replay_cut = Some((574, 1, 575, 5));
    r.desk.missing_masks = vec![(127, 2), (128, 32)];
    r.missing_masks = vec![(127, 32)];
    let cameras: Cameras =
        serde_json::from_value(serde_json::json!({"samples":[[1,1127,null],[5,1128,null]]}))
            .unwrap();
    assert!(cameras.valid(&r, 1000));
    assert!(!cameras.valid(&r, 1001));
    r.grade.replay_cut = Some((574, 1, 575, 0));
    assert!(!cameras.valid(&r, 1000));
    r.grade.replay_cut = Some((574, 1, 575, 5));
    r.desk.missing_masks.pop();
    assert!(!cameras.valid(&r, 1000));
}

#[test]
fn repeated_proxy_positions_must_agree_on_the_one_sample() {
    let read = |samples| serde_json::from_value::<Cameras>(serde_json::json!({"samples":samples}));
    assert!(read(serde_json::json!([[1, 131, null], [1, 131, null]])).is_ok());
    let Err(error) = read(serde_json::json!([[1, 131, null], [1, 131, "YWJj"]])) else {
        panic!()
    };
    assert!(error.to_string().contains("Conflicting camera samples"));
}

#[test]
fn returning_to_an_angle_reuses_the_original_grain_without_crossing_the_cut() {
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
    use serde_json::json;
    let jpeg = |value| {
        let mut bytes = Vec::new();
        JpegEncoder::new(&mut bytes)
            .encode(
                &vec![value; 320 * 180 * 3],
                320,
                180,
                ExtendedColorType::Rgb8,
            )
            .unwrap();
        STANDARD.encode(bytes)
    };
    let b = jpeg(60);
    let f = jpeg(128);
    let read = |last: serde_json::Value| {
        let mut rows = vec![
            json!([1, 124, b]),
            json!([5, 124, f]),
            json!([5, 124, "="]),
            json!([1, 124, last]),
        ];
        rows.extend((125..175).map(|i| json!([1, i, null])));
        serde_json::from_value::<Cameras>(json!({"samples":rows}))
    };
    for invalid in [json!(null), json!("="), json!(f)] {
        assert!(read(invalid).is_err());
    }
    let Cameras::Samples(frames) = read(json!(b)).unwrap() else {
        panic!()
    };
    assert!(Arc::ptr_eq(
        frames[0].2.image.as_ref().unwrap(),
        frames[3].2.image.as_ref().unwrap()
    ));
}

#[test]
fn compact_sequences_share_decodes_but_cannot_bridge_a_gap_or_an_angle_cut() {
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
    use serde_json::json;
    let mut bytes = Vec::new();
    JpegEncoder::new(&mut bytes)
        .encode(&vec![60; 320 * 180 * 3], 320, 180, ExtendedColorType::Rgb8)
        .unwrap();
    let mut rows = vec![json!(null); 200];
    rows[0] = json!(STANDARD.encode(&bytes));
    rows[1] = json!("=");
    rows[2] = json!("=");
    let read =
        |rows: &[serde_json::Value]| serde_json::from_value::<Images>(json!({"jpeg_base64":rows}));
    let Images::JpegBase64(images) = read(&rows).unwrap() else {
        panic!()
    };
    assert_eq!(images[2].bytes, bytes.len());
    assert!(Arc::ptr_eq(
        images[0].image.as_ref().unwrap(),
        images[2].image.as_ref().unwrap()
    ));
    rows[3] = json!("=");
    let samples = |angle| {
        serde_json::from_value::<Cameras>(
            json!({"samples":rows.iter().enumerate().map(|(j,entry)|json!([if j==2{angle}else{1},127+j/4,entry])).collect::<Vec<_>>()}),
        )
    };
    assert!(samples(1).is_ok());
    assert!(samples(5).is_err());
    rows[1] = json!(null);
    assert!(read(&rows).is_err());
}

#[test]
fn returns_keep_empty_positions_and_bound_decoding() {
    use serde_json::json;
    let read = |rows| serde_json::from_value::<Images>(json!({"jpeg_base64":rows}));
    assert!(read(json!([null, null])).is_ok());
    assert!(read(json!([null, "YWJj"])).is_err());
    assert!(read(json!(vec![None::<String>; 201])).is_err());
    let mut rows = vec![None::<String>; 200];
    assert!(read(json!(rows)).is_ok());
    rows[199] = Some("=".into());
    assert!(read(json!(rows)).is_err());
    assert!(serde_json::from_value::<Images>(json!({"omitted":"other"})).is_err());
}

#[test]
fn extended_comparison_pages_follow_outputs_even_between_repeats() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(574);
    r.replay_source = Some(127);
    r.grade.replay_len = Some(50);
    r.grade.replay_repeats = Some(4);
    assert_eq!(r.replay_page(623), 574..624);
    assert_eq!(r.replay_page(624), 624..674);
    assert_eq!(r.replayed(623), r.replayed(624));
    assert_eq!(r.return_step(624, "pageup"), Some(574));
    assert_eq!(r.return_step(723, "pagedown"), Some(773));
    assert_eq!(r.return_step(765, "pagedown"), Some(773));
    r.grade.replay_len = Some(39);
    assert_eq!(r.replay_page(729), 724..730);
}

#[test]
fn return_review_stops_at_both_ends_and_uses_the_effective_angle() {
    let mut r = super::tests::fixture();
    r.replay_start = Some(50);
    r.grade.replay_len = Some(50);
    r.grade.replay_cut = Some((50, 1, 99, 0));
    assert_eq!(r.return_step(50, "left"), None);
    assert_eq!(r.return_step(50, "j"), Some(99));
    assert_eq!(r.return_step(99, "right"), None);
    assert_eq!(r.return_step(99, "home"), Some(50));
    r.grade.replay_len = Some(2);
    assert_eq!(r.return_step(50, "end"), Some(51));
    assert_eq!(r.return_step(50, "down"), None);
    r.grade.replay_repeats = Some(4);
    r.grade.replay_cut = Some((50, 1, 51, 5));
    assert_eq!(r.return_step(50, "j"), Some(51));
    assert_eq!(r.return_step(51, "up"), None);
    assert_eq!(r.return_step(51, "down"), Some(55));
    assert_eq!(r.return_step(55, "up"), Some(51));
    assert_eq!(r.return_step(55, "down"), None);
    assert_eq!(r.return_step(55, "right"), Some(56));
    assert_eq!(r.return_step(55, "end"), Some(57));
}
