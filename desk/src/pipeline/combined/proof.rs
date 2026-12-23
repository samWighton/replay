//! A fixed three-Grain readback, independent of the optional local bank.
use super::*;
use crate::preview_image;
pub(super) use preview_image::decode;
use std::sync::Arc;

type Pictures = [Option<Arc<gpui::RenderImage>>; 3];

#[derive(Deserialize)]
pub(super) struct Proof {
    pub(super) other_edit: Option<returns::Alternatives>,
    proxy_mark: Option<ProxyMark>,
    pub(super) cameras: Option<returns::Cameras>,
    inputs: Option<Inputs>,
    source: usize,
    flow: String,
    grain: u64,
    #[serde(deserialize_with = "images")]
    jpeg: Pictures,
}

#[derive(Deserialize)]
struct ProxyMark {
    tick: usize,
    depth: usize,
    pictures: [usize; 8],
    hq_matches: Option<[usize; 8]>,
    tail_matches: Option<[usize; 8]>,
}

impl ProxyMark {
    fn valid(&self, report: &Report, centre: usize) -> bool {
        let (Some(mark), Some(slots), Some(start)) = (
            &report.retrospective_mark,
            report.slots_per_input,
            report.replay_start,
        ) else {
            return false;
        };
        let lag = report.mxl_lag as usize;
        let originals = report.mark();
        lag <= 3
            && centre > start
            && centre < start + report.grade.replay_ticks() - 1
            && self.depth == slots + lag
            && self.tick == originals.end - 1 + mark.after + lag
            && self.tick < report.frames
            && self.tail_matches.is_none_or(|matched| {
                let Some(first) = slots
                    .checked_sub(originals.len())
                    .and_then(|len| report.frames.checked_sub(len))
                else {
                    return false;
                };
                self.hq_matches.is_some()
                    && matched.iter().enumerate().all(|(id, &n)| {
                        n == (first..report.frames)
                            .filter(|&s| {
                                (mask(&report.missing_masks, s)
                                    | mask(&report.desk.missing_masks, s))
                                    & (1 << id)
                                    == 0
                            })
                            .count()
                    })
            })
            && self.hq_matches.is_none_or(|matched| {
                report.held_camera_mask.is_some_and(|mask| {
                    matched.iter().enumerate().all(|(id, &n)| {
                        n == if mask & (1 << id) != 0 {
                            self.pictures[id]
                        } else {
                            0
                        }
                    })
                })
            })
            && self.pictures.iter().enumerate().all(|(id, &n)| {
                n == originals
                    .clone()
                    .filter(|&t| mask(&report.desk.missing_masks, t) & (1 << id) == 0)
                    .count()
            })
    }
    fn summary(&self, report: &Report) -> (String, u32) {
        let total = report.mark_len();
        let count = self.pictures.iter().sum::<usize>();
        let missing = self
            .pictures
            .iter()
            .enumerate()
            .filter(|&(_, n)| *n < total)
            .map(|(id, n)| format!("{} {}", char::from(b'A' + id as u8), total - n))
            .collect::<Vec<_>>();
        let mut line = format!(
            "Mark · {count}/{} JPEGs · Turn {} · {} slots per angle",
            total * 8,
            self.tick,
            self.depth
        );
        let matched = self.hq_matches.map(|counts| counts.iter().sum::<usize>());
        if let Some(n) = matched {
            line.push_str(&format!(" · {n} matched to HQ"));
        }
        if !missing.is_empty() {
            line.push_str(&format!(" · Missing: {}", missing.join(", ")));
        }
        let mut incomplete = !missing.is_empty() || matched.is_some_and(|n| n < count);
        if let (Some(tail), Some(slots)) = (self.tail_matches, report.slots_per_input) {
            let checked = tail.iter().sum::<usize>();
            let expected = (slots - total) * 8;
            incomplete |= checked < expected;
            line.push_str(&format!(" · Rolling: {checked}/{expected} matched"));
        }
        (line, if incomplete { AMBER } else { BLUE })
    }
}

#[derive(Deserialize)]
struct Inputs {
    labels: [(usize, u64, [String; 3]); 3],
    #[serde(deserialize_with = "images")]
    jpeg: Pictures,
}

impl Report {
    pub(super) fn valid_inputs(&self) -> bool {
        let Some(p) = &self.grade.programme.proof else {
            return true;
        };
        if let Some(other) = &p.other_edit
            && (p.proxy_mark.is_none() || !other.valid(self, p.cameras.as_ref()))
        {
            return false;
        }
        if let Some(mark) = &p.proxy_mark
            && (p.inputs.is_none() || p.cameras.is_none() || !mark.valid(self, p.source))
        {
            return false;
        }
        if let Some(start) = self.replay_start {
            let monitor = self
                .grade
                .programme
                .monitor
                .as_ref()
                .and_then(|m| m.images.as_ref());
            if !p.agrees_with_sequences(start, monitor) {
                return false;
            }
        }
        let Some(inputs) = &p.inputs else {
            return p.cameras.is_none();
        };
        let Some(base) = self.first_grain else {
            return false;
        };
        p.cameras.as_ref().is_none_or(|c| c.valid(self, base))
            && inputs
                .labels
                .iter()
                .enumerate()
                .all(|(j, (id, grain, ids))| {
                    let ordinal = p.source - 1 + j;
                    let source = self.replayed(ordinal).unwrap_or(ordinal);
                    *id == self.grade.camera(ordinal)
                        && base.checked_add(source as u64) == Some(*grain)
                        && ids.iter().zip(['a', 'b', 'c']).all(|(label, kind)| {
                            label == &format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7{kind}{id}")
                        })
                        && inputs.jpeg[j].is_none()
                            == (mask(&self.desk.missing_masks, source) & (1 << id) != 0)
                })
    }
}

impl Proof {
    // The readback triplet can straddle either boundary. Compare only
    // overlapping outputs and always use the original camera's JPEG
    // for the input side, including when Programme substituted black.
    fn agrees_with_sequences(&self, start: usize, monitor: Option<&returns::Images>) -> bool {
        for (j, image) in self.jpeg.iter().enumerate() {
            let Some(offset) = (self.source - 1 + j).checked_sub(start) else {
                continue;
            };
            if let Some(returns::Images::JpegBase64(frames)) = monitor
                && let Some(frame) = frames.get(offset)
                && !frame.agrees(image)
            {
                return false;
            }
            if let (Some(inputs), Some(returns::Cameras::Samples(samples))) =
                (&self.inputs, &self.cameras)
                && let Some((_, _, frame)) = samples.get(offset)
                && !frame.agrees(&inputs.jpeg[j])
            {
                return false;
            }
        }
        true
    }
}

pub(super) fn picture(
    image: &Option<Arc<gpui::RenderImage>>,
    height: f32,
    absent: &'static str,
) -> gpui::Div {
    let frame = div()
        .w_full()
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x253547));
    match image {
        Some(img) => frame.child(preview_image::paint(img.clone())),
        None => frame.child(text(absent, AMBER)),
    }
}

fn images<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Pictures, D::Error> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Jpeg {
        Bytes(Vec<u8>),
        Base64(String),
    }
    let bytes = <[Option<Jpeg>; 3]>::deserialize(d)?;
    let mut frames = std::array::from_fn(|_| None);
    for (frame, data) in frames.iter_mut().zip(bytes) {
        if let Some(data) = data {
            let data = match data {
                Jpeg::Bytes(b) => b,
                Jpeg::Base64(s) => STANDARD.decode(s).map_err(D::Error::custom)?,
            };
            if data.len() > replay_processing::proxy::MAX_JPEG {
                return Err(D::Error::custom("Oversized readback JPEG"));
            }
            *frame = Some(decode(&data).map_err(D::Error::custom)?);
        }
    }
    Ok(frames)
}

#[test]
fn compact_readbacks_preserve_pixels_gaps_and_limits() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
    use serde_json::json;
    let mut a = Vec::new();
    JpegEncoder::new(&mut a)
        .encode(&vec![70; 320 * 180 * 3], 320, 180, ExtendedColorType::Rgb8)
        .unwrap();
    let triple = images(json!([a, null, STANDARD.encode(&a)])).unwrap();
    assert!(triple[1].is_none());
    assert_eq!(
        triple[0].as_ref().unwrap().as_bytes(0),
        triple[2].as_ref().unwrap().as_bytes(0)
    );
    for bad in [
        "=".to_string(),
        "!bad".to_string(),
        STANDARD.encode(vec![0; replay_processing::proxy::MAX_JPEG + 1]),
    ] {
        assert!(images(json!([bad, null, null])).is_err());
    }
}

impl Programme {
    fn proof_return(&self, i: usize) -> Option<(String, u32)> {
        let m = self.monitor.as_ref()?;
        let Some(us) = m.turn_us[i].2 else {
            return Some(("Return missing".into(), AMBER));
        };
        let late = us >= PERIOD;
        let content = if self.black_staged.binary_search(&i).is_ok() {
            "Black returned"
        } else {
            "Return"
        };
        Some((
            format!(
                "{content}{} +{:.3} ms",
                if late { " late" } else { "" },
                us as f64 / 1000.
            ),
            if late { AMBER } else { BLUE },
        ))
    }

    pub(super) fn valid_proof(&self) -> bool {
        self.proof.as_ref().is_none_or(|p| {
            p.source > 0
                && p.source < self.offset_us.len().saturating_sub(1)
                && super::super::preflight::uuid(&p.flow)
                && self.flow.as_ref() == Some(&p.flow)
                && self.first.checked_add(p.source as u64) == Some(p.grain)
                && p.jpeg
                    .iter()
                    .enumerate()
                    .all(|(j, image)| image.is_some() == self.offset_us[p.source - 1 + j].is_some())
        })
    }
}

#[test]
fn matching_grain_numbers_cannot_hide_a_different_picture() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
    use serde_json::json;
    let jpeg = |level| {
        let mut bytes = Vec::new();
        JpegEncoder::new(&mut bytes)
            .encode(
                &vec![level; 320 * 180 * 3],
                320,
                180,
                ExtendedColorType::Rgb8,
            )
            .unwrap();
        bytes
    };
    let a = jpeg(0);
    let b = jpeg(200);
    let returns: returns::Images =
        serde_json::from_value(json!({"jpeg_base64":[STANDARD.encode(&a),null]})).unwrap();
    let mut proof:Proof=serde_json::from_value(json!({
        "source":50,"grain":1050,"flow":"test",
        "jpeg":[b,a,b],
        "inputs":{"labels":[[0,4,["a","b","c"]],[0,5,["a","b","c"]],[0,6,["a","b","c"]]],"jpeg":[a,b,a]},
        "cameras":{"samples":[[0,5,STANDARD.encode(&b)],[0,6,STANDARD.encode(&a)]]}
    })).unwrap();
    assert!(proof.agrees_with_sequences(50, Some(&returns)));
    proof.jpeg.swap(0, 1);
    assert!(!proof.agrees_with_sequences(50, Some(&returns)));
    proof.jpeg.swap(0, 1);
    proof.inputs.as_mut().unwrap().jpeg.swap(1, 2);
    assert!(!proof.agrees_with_sequences(50, Some(&returns)));
    assert!(proof.agrees_with_sequences(52, Some(&returns)));
}

#[test]
fn proxy_inventory_follows_sampler_gaps_and_clock_independently_of_hq() {
    let mut r = super::tests::fixture();
    r.frames = 800;
    r.mxl_lag = 2;
    r.replay_start = Some(547);
    r.replay_source = Some(100);
    r.slots_per_input = Some(64);
    r.grade.replay_len = Some(25);
    r.held_camera_mask = Some(254);
    r.retrospective_mark = Some(
        serde_json::from_value(serde_json::json!({
            "after":39,"capture":163,"finish_us":[4000,4000,4000,4000,4000,4000,4000,4000]
        }))
        .unwrap(),
    );
    r.missing_masks = vec![(100, 1)];
    r.desk.missing_masks = vec![(99, 255), (100, 128), (124, 128), (125, 255)];
    let mut m = ProxyMark {
        tick: 165,
        depth: 66,
        pictures: [25, 25, 25, 25, 25, 25, 25, 23],
        hq_matches: None,
        tail_matches: None,
    };
    assert!(m.valid(&r, 548));
    assert!(!m.valid(&r, 547));
    assert!(!m.valid(&r, 571));
    let (label, colour) = m.summary(&r);
    assert!(label.contains("198/200") && label.contains("H 2"));
    assert_eq!(colour, AMBER);
    m.hq_matches = Some([0, 25, 25, 25, 25, 25, 25, 23]);
    assert!(m.valid(&r, 548));
    assert!(m.summary(&r).0.contains("173 matched to HQ"));
    m.tail_matches = Some([39; 8]);
    assert!(m.valid(&r, 548));
    r.missing_masks.extend([(797, 1), (798, 1)]);
    r.desk.missing_masks.extend([(798, 1), (799, 128)]);
    assert!(!m.valid(&r, 548));
    m.tail_matches = Some([37, 39, 39, 39, 39, 39, 39, 38]);
    assert!(m.valid(&r, 548));
    assert!(m.summary(&r).0.contains("Rolling: 309/312 matched"));
    let clean = ProxyMark {
        pictures: [25; 8],
        hq_matches: Some([25; 8]),
        ..m
    };
    assert_eq!(clean.summary(&r).1, AMBER);
    assert_eq!(
        ProxyMark {
            tail_matches: Some([39; 8]),
            ..clean
        }
        .summary(&r)
        .1,
        BLUE
    );
    m.tail_matches = None;
    m.hq_matches = Some(m.pictures);
    assert!(!m.valid(&r, 548));
    m.hq_matches = Some([0, 25, 25, 25, 25, 25, 24, 24]);
    assert!(!m.valid(&r, 548));
    m.hq_matches = None;
    m.tick = 163;
    assert!(!m.valid(&r, 548));
    m.tick = 165;
    m.pictures.swap(0, 7);
    assert!(!m.valid(&r, 548));
}

#[test]
fn camera_proof_checks_original_grains_edit_and_proxy_gaps_separately() {
    let mut r = super::tests::fixture();
    r.first_grain = Some(1000);
    r.replay_start = Some(574);
    r.replay_source = Some(127);
    r.grade.replay_cut = Some((574, 1, 581, 5));
    r.desk.missing_masks = vec![(133, 2), (134, 32), (135, 32)];
    let labels = std::array::from_fn(|i| {
        let id = if i == 0 { 1 } else { 5 };
        (
            id,
            1133 + i as u64,
            ['a', 'b', 'c'].map(|kind| format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7{kind}{id}")),
        )
    });
    r.grade.programme.proof = Some(Proof {
        other_edit: None,
        proxy_mark: None,
        cameras: None,
        inputs: Some(Inputs {
            labels,
            jpeg: [None, None, None],
        }),
        source: 581,
        flow: String::new(),
        grain: 1634,
        jpeg: [None, None, None],
    });
    assert!(r.valid_inputs());
    r.missing_masks = vec![(134, 32)];
    assert!(r.valid_inputs());
    r.desk.missing_masks.remove(1);
    assert!(!r.valid_inputs());
    r.desk.missing_masks.insert(1, (134, 32));
    r.grade.replay_cut = Some((574, 1, 582, 5));
    assert!(!r.valid_inputs());
    r.grade.replay_cut = Some((574, 1, 581, 5));
    r.first_grain = Some(1001);
    assert!(!r.valid_inputs());
    r.first_grain = Some(1000);
    let inputs = r
        .grade
        .programme
        .proof
        .as_mut()
        .unwrap()
        .inputs
        .as_mut()
        .unwrap();
    inputs.labels[1].2.swap(1, 2);
    assert!(!r.valid_inputs());
}

#[test]
fn proof_separates_black_delivery_from_a_missing_or_late_return() {
    let mut p = super::tests::fixture().grade.programme;
    assert!(p.proof_return(0).is_none());
    p.black_staged = vec![0];
    p.monitor = Some(
        serde_json::from_value(serde_json::json!({
            "turn_us":[[1,2,3000,400],[1,2,null,0],[1,2,20000,400],[1,2,19999,400]],
            "received":3,"late":1,"black":[0],"phase_us":1,"clean":false
        }))
        .unwrap(),
    );
    assert_eq!(
        p.proof_return(0),
        Some(("Black returned +3.000 ms".into(), BLUE))
    );
    assert_eq!(p.proof_return(1), Some(("Return missing".into(), AMBER)));
    assert_eq!(
        p.proof_return(2),
        Some(("Return late +20.000 ms".into(), AMBER))
    );
    assert_eq!(p.proof_return(3), Some(("Return +19.999 ms".into(), BLUE)));
}

#[test]
fn skips_are_not_substitute_pictures_and_proof_cannot_move_between_flows() {
    let mut p = super::tests::fixture().grade.programme;
    let flow = "3223289a-7d9b-42cd-bb86-060dd191e260".to_owned();
    p.flow = Some(flow.clone());
    p.proof = Some(Proof {
        other_edit: None,
        proxy_mark: None,
        cameras: None,
        inputs: None,
        source: 13,
        flow,
        grain: p.first + 13,
        jpeg: [None, None, None],
    });
    assert!(!p.valid_proof());
    p.offset_us[12..15].fill(None);
    assert!(p.valid_proof());
    p.first += 1;
    assert!(!p.valid_proof());
    p.first -= 1;
    p.flow = None;
    assert!(!p.valid_proof());
}

impl View {
    pub(super) fn inspect_proxy(&mut self, i: usize, cx: &mut Context<Self>) {
        self.stop_scan();
        let source = self.report.replayed(i).unwrap_or(i);
        self.trace = self.report.proxy_trace(i);
        self.miss_index = self
            .report
            .desk
            .misses(source)
            .iter()
            .position(|m| m.camera == self.report.grade.camera(i))
            .unwrap_or_default();
        self.slot = source + self.report.delay(1);
        self.anchor = 1;
        self.showing_proof = false;
        self.showing_return = false;
        cx.notify();
    }

    fn sampled_input(
        &self,
        inputs: &Inputs,
        i: usize,
        j: usize,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let r = &self.report;
        let source = r.replayed(i).unwrap_or(i);
        let (id, grain, [source_id, production, proxy]) = &inputs.labels[j];
        let captured = mask(&r.missing_masks, source) & (1 << id) == 0;
        let status = if captured {
            "HQ captured"
        } else {
            "HQ missing"
        };
        let tip = format!("Grain {grain}\nSource {source_id}\nProxy {proxy}\nHQ {production}");
        div()
            .id(("proof-input", j))
            .flex()
            .flex_col()
            .gap_1()
            .cursor_pointer()
            .child(text(
                format!("Camera proxy · {status} ›"),
                if captured { BLUE } else { AMBER },
            ))
            .child(picture(&inputs.jpeg[j], 128., "Proxy not sampled"))
            .hover(|el| el.bg(rgb(0x25435b)))
            .tooltip(move |_, cx| cx.new(|_| super::super::TimelineTip(tip.clone())).into())
            .on_click(cx.listener(move |v, _, _, cx| v.inspect_proxy(i, cx)))
            .into_any_element()
    }

    fn proof_evidence(&self, i: usize, j: usize, cx: &Context<Self>) -> gpui::Div {
        let r = &self.report;
        let mut evidence = div().flex().flex_col().gap_1();
        if let Some((label, colour)) = r.grade.programme.proof_return(i) {
            evidence = evidence.child(text(label, colour));
        }
        if r.replayed(i).is_some() {
            if let Some(gap) = r.mark_gap(i) {
                evidence = evidence.child(
                    text(format!("HQ gap {} {gap} ›", r.grade.angle(i)), AMBER)
                        .id(("proof-gap", j))
                        .cursor_pointer()
                        .hover(|el| el.bg(rgb(0x25435b)))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.slot = i + v.report.delay(5);
                            v.anchor = 5;
                            v.showing_proof = false;
                            v.trace_hq(cx);
                        })),
                );
            } else {
                evidence = evidence.child(text("HQ mark complete", MUTED));
            }
        } else if r.replay_start.is_some() {
            evidence = evidence.child(text("Running feed", MUTED));
        }
        evidence
    }

    pub(super) fn open_proof(&mut self, cx: &mut Context<Self>) {
        if self.report.grade.programme.proof.is_some() {
            self.showing_proof = true;
            cx.notify();
        }
    }
    pub(super) fn proof_button(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let proof = self.report.grade.programme.proof.as_ref()?;
        let caption = self.report.replayed(proof.source).map_or_else(
            || format!("P · Readback {}", proof.source),
            |s| format!("P · Replay {} {s}", self.report.grade.angle(proof.source)),
        );
        Some(
            text(caption, BLUE)
                .id("proof")
                .cursor_pointer()
                .px_2()
                .bg(rgb(PANEL))
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(|v, _, _, cx| v.open_proof(cx)))
                .into_any_element(),
        )
    }

    pub(super) fn proof_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let grade = &self.report.grade;
        let p = &grade.programme;
        let proof = p.proof.as_ref().unwrap();
        let mut pictures = div().flex().gap_2();
        for (j, image) in proof.jpeg.iter().enumerate() {
            let i = proof.source - 1 + j;
            let black = p.black_staged.binary_search(&i).is_ok();
            let colour = if black || p.offset_us[i].is_none_or(|t| t >= PERIOD) {
                AMBER
            } else {
                MINT
            };
            let status = match p.offset_us[i] {
                None => "Skipped · No Grain".into(),
                Some(us) => format!(
                    "{}{} · +{:.3} ms",
                    if us >= PERIOD { "Late " } else { "" },
                    if black {
                        "Black"
                    } else if grade.look.as_ref().is_some_and(|l| l.contains(i)) {
                        "Alternate"
                    } else {
                        "Base"
                    },
                    us as f64 / 1000.
                ),
            };
            let height = if proof.inputs.is_some() { 128. } else { 170. };
            pictures = pictures.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .bg(rgb(PANEL))
                    .child(text(
                        format!(
                            "{} · {} · Cam {}",
                            ["Before", "Selected", "After"][j],
                            self.report
                                .replayed(i)
                                .map_or_else(|| format!("Source {i}"), |s| format!("Replay {s}")),
                            grade.angle(i)
                        ),
                        if j == 1 { BLUE } else { MUTED },
                    ))
                    .when_some(proof.inputs.as_ref(), |el, inputs| {
                        el.child(self.sampled_input(inputs, i, j, cx))
                            .child(text("Programme", MUTED))
                    })
                    .child(picture(image, height, "No readback"))
                    .child(text(status, colour))
                    .child(format!("Output tick {}", p.first + i as u64))
                    .child(self.proof_evidence(i, j, cx))
                    .child(
                        text("Inspect timing ›", BLUE)
                            .id(("proof-time", j))
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.slot = i + v.report.delay(5);
                                v.anchor = 5;
                                v.showing_proof = false;
                                cx.notify();
                            })),
                    ),
            );
        }
        div().id("readback").track_focus(&self.focus).size_full().overflow_y_scroll().bg(rgb(0x0e1722)).text_sm().text_color(rgb(0xf2f6fa)).p_4()
            .on_key_down(cx.listener(|v,e:&gpui::KeyDownEvent,_,cx|{
                if !e.is_held && matches!(e.keystroke.key.as_str(),"escape"|"p") && e.keystroke.modifiers==Default::default(){v.showing_proof=false;cx.notify();}
            }))
            .child(div().flex().flex_col().gap_2()
                .child(row().justify_between().child("Synthetic MXL rehearsal · Programme readback")
                    .child(text("Esc · Back to timing",BLUE).id("back").cursor_pointer().on_click(cx.listener(|v,_,_,cx|{v.showing_proof=false;cx.notify();}))))
                .child(format!("Output Flow {}",proof.flow))
                .when_some(proof.proxy_mark.as_ref(),|el,m| {
                    let (line,color)=m.summary(&self.report);
                    el.child(text(line,color))
                }).child(pictures)
                .child(text("Programme from verified receiver bytes · Camera labels follow the edit plan · Times relative to presentation",MUTED)))
    }
}
