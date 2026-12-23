//! Original camera stills for the first output where the edits differ.
use super::Offer;
use crate::{MUTED, preview_image};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::{RenderImage, div, prelude::*, px, rgb};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
struct Timing {
    repeats: u64,
    section: Option<(u64, u64)>,
}

#[derive(Deserialize)]
pub(super) struct Pair {
    timing: Option<Timing>,
    mark: Option<(u64, u64)>,
    first_missing: Option<[Option<u64>; 8]>,
    pub output_grain: Option<u64>,
    #[serde(default)]
    pub insert_returns: bool,
    source: u64,
    cameras: [u8; 2],
    #[serde(deserialize_with = "pictures")]
    jpeg_base64: [Option<Arc<RenderImage>>; 2],
}

#[derive(Deserialize)]
struct Receipt {
    output_grain: u64,
    dispatch_grain: u64,
    status: String,
    verified: Option<(u8, u64)>,
    finish_us: Option<u64>,
    jpeg_base64: Option<String>,
}

pub(super) struct Return {
    pub sample: Option<(Option<u64>, Option<u8>)>,
    choice: usize,
    image: Option<Arc<RenderImage>>,
    label: String,
    issue: Option<&'static str>,
}

impl Return {
    pub fn issue(&self) -> Option<&'static str> {
        self.issue
    }

    fn color(&self) -> u32 {
        if self.issue.is_some() {
            crate::AMBER
        } else {
            crate::MINT
        }
    }

    pub fn unknown(take: bool) -> Self {
        Self {
            sample: None,
            choice: usize::from(take),
            image: None,
            label: "Return unconfirmed".into(),
            issue: Some("Return unconfirmed"),
        }
    }
}

fn decode(s: Option<String>) -> Option<Arc<RenderImage>> {
    let bytes = STANDARD.decode(s?).ok()?;
    if bytes.len() > 44 * 1024 {
        return None;
    }
    preview_image::decode(&bytes).ok()
}

pub(super) fn pictures<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<[Option<Arc<RenderImage>>; 2], D::Error> {
    Ok(<[Option<String>; 2]>::deserialize(d)?.map(decode))
}

impl Pair {
    // Derive the repeat from the actual edit boundary. A valid timestamp
    // somewhere else inside the held mark is not sufficient.
    fn position(&self, o: &Offer) -> Option<(u64, u64)> {
        use replay_pipeline::{Insert, ReplaySpeed};
        let timing = self.timing.as_ref()?;
        let (start, end) = self.mark?;
        let speed = match timing.repeats {
            1 => ReplaySpeed::Normal,
            2 => ReplaySpeed::Half,
            4 => ReplaySpeed::Quarter,
            _ => return None,
        };
        let (a, b) = timing.section.unwrap_or((0, end.checked_sub(start)?));
        let replay = Insert::with_section(start..end, o.entry, speed, a..b)?;
        if replay.section() != timing.section
            || replay.presentation().end != o.entry.checked_add(o.outputs)?
        {
            return None;
        }
        let outputs = replay.presentations(self.source)?;
        outputs.contains(&o.first_change).then(|| {
            (
                o.first_change - outputs.start + 1,
                outputs.end - outputs.start,
            )
        })
    }

    fn speed_label(&self, o: &Offer) -> String {
        match self.position(o) {
            Some((n, 4)) => format!(" · ¼× {n}/4"),
            Some((n, 2)) => format!(" · ½× {n}/2"),
            Some(_) => " · 1×".into(),
            None => String::new(),
        }
    }

    pub(super) fn gap(&self, camera: u8) -> Option<u64> {
        self.first_missing?[usize::from(camera)]
    }

    fn valid_mark(&self, o: &Offer) -> bool {
        match (self.mark, self.first_missing) {
            (None, None) => true,
            (Some((start, end)), Some(gaps)) => {
                (2..=50).contains(&end.saturating_sub(start))
                    && end <= o.entry
                    && (start..end).contains(&self.source)
                    && gaps.into_iter().enumerate().all(|(id, gap)| {
                        gap.is_none_or(|tick| {
                            (start..end).contains(&tick) && o.held & (1 << id) == 0
                        })
                    })
            }
            _ => false,
        }
    }

    pub(super) fn matches(&self, o: &Offer) -> bool {
        self.source < o.entry
            && self.valid_mark(o)
            && (self.timing.is_none() || self.position(o).is_some())
            && self
                .output_grain
                .is_none_or(|g| (13..=51).contains(&g.saturating_sub(o.dispatch_grain)))
            && self.cameras == [false, true].map(|new| o.angle(new, o.first_change) as u8 - b'A')
    }

    pub(super) fn until(&self, o: &Offer) -> Option<u64> {
        let ticks = self.output_grain?.checked_sub(o.dispatch_grain)?;
        o.deadline_mono_us.checked_add(ticks * 20_000 + 500_000)
    }

    pub(super) fn received(
        &self,
        dispatch: u64,
        held: u8,
        take: bool,
        packet: &[u8],
    ) -> Option<Return> {
        let r: Receipt = serde_json::from_slice(packet).ok()?;
        if r.dispatch_grain != dispatch || Some(r.output_grain) != self.output_grain {
            return None;
        }
        let choice = usize::from(take);
        let (issue, label) = match (r.status.as_str(), r.verified, r.finish_us) {
            ("missing", None, None) if r.jpeg_base64.is_none() => {
                (Some("Return missed"), "Monitor missed this output".into())
            }
            ("black", None, Some(us)) => (
                Some("Programme black"),
                format!("Black confirmed · +{:.3} ms", us as f64 / 1000.),
            ),
            ("verified", Some((camera, source)), Some(us))
                if camera == self.cameras[choice]
                    && camera < 8
                    && held & (1 << camera) != 0
                    && source == self.source =>
            {
                let issue = (us >= 20_000).then_some("Return late");
                (
                    issue,
                    format!("Programme verified · +{:.3} ms", us as f64 / 1000.),
                )
            }
            _ => return None,
        };
        let image = match r.jpeg_base64 {
            Some(s) => Some(decode(Some(s))?),
            None => None,
        };
        Some(Return {
            sample: Some((r.finish_us, r.verified.map(|v| v.0))),
            choice,
            image,
            label,
            issue,
        })
    }

    pub(super) fn render(
        &self,
        offer: &Offer,
        returned: Option<&Return>,
        choice: Option<bool>,
    ) -> impl IntoElement {
        let mut row = div().flex().justify_between().px_4();
        let speed = self.speed_label(offer);
        for (i, label) in ["Original", "Proposed"].into_iter().enumerate() {
            let frame = div()
                .w(px(320.))
                .h(px(180.))
                .bg(rgb(0x172331))
                .flex()
                .justify_center()
                .items_center();
            let id = returned.map_or(i, |r| r.choice);
            let camera = char::from(b'A' + self.cameras[id]);
            let (image, title, color, absent) = if let Some(r) = returned.filter(|_| i == 1) {
                (&r.image, r.label.clone(), r.color(), "No return image")
            } else {
                let (label, color) = match (returned.is_some(), choice, i) {
                    (true, ..) => ("Selected", MUTED),
                    (false, Some(_), 0) => ("K   Keep", MUTED),
                    (false, Some(true), 1) => ("T   Take", 0x87caff),
                    (false, Some(false), 1) => ("Take blocked", crate::AMBER),
                    _ => (label, MUTED),
                };
                (
                    &self.jpeg_base64[id],
                    format!("{label}  ·  {camera} proxy #{}{speed}", self.source),
                    color,
                    "Camera proxy unavailable",
                )
            };
            let frame = match image {
                Some(image) => frame.child(preview_image::paint(image.clone())),
                None => frame.child(absent),
            };
            row = row.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .text_color(rgb(color))
                    .child(title)
                    .child(frame),
            );
        }
        row
    }
}

#[test]
fn comparison_binds_the_first_change_to_its_repeat_and_speed_handles() {
    use serde_json::json;
    let mut offer: Offer = serde_json::from_value(json!({
        "held":255,"dispatch_grain":1000,"deadline_mono_us":5000001,
        "entry":547,"outputs":70,"first_change":553,
        "previous":[1,553,5],"requested":[1,554,7]
    }))
    .unwrap();
    let packet = json!({
        "mark":[100,125],"first_missing":[null,null,null,null,null,null,null,null],
        "source":105,"cameras":[5,1],"jpeg_base64":[null,null],
        "timing":{"repeats":4,"section":[5,20]}
    });
    let read = |value| serde_json::from_value::<Pair>(value).unwrap();
    let pair = read(packet.clone());
    assert!(pair.matches(&offer));
    assert_eq!(pair.speed_label(&offer), " · ¼× 2/4");
    for (key, value) in [
        ("source", json!(106)),
        ("timing", json!({"repeats":4,"section":[4,20]})),
        ("timing", json!({"repeats":4,"section":[8,23]})),
        ("timing", json!({"repeats":3,"section":[5,20]})),
        ("timing", json!({"repeats":4})),
        ("mark", json!(null)),
    ] {
        let mut bad = packet.clone();
        bad[key] = value;
        assert!(!read(bad).matches(&offer));
    }
    for (at, source, repeats, outputs, expected) in [
        (551, 104, 4, 70, " · 1×"),
        (611, 119, 4, 70, " · ¼× 4/4"),
        (612, 120, 4, 70, " · 1×"),
        (553, 105, 2, 40, " · ½× 2/2"),
    ] {
        let mut p = packet.clone();
        p["source"] = source.into();
        p["timing"]["repeats"] = repeats.into();
        offer.outputs = outputs;
        offer.previous.1 = at;
        offer.requested.1 = at + 1;
        offer.first_change = at;
        let pair = read(p);
        assert!(pair.matches(&offer));
        assert_eq!(pair.speed_label(&offer), expected);
    }
}

#[test]
fn feedback_binds_dispatch_output_and_verified_original() {
    use serde_json::json;
    let pair = Pair {
        timing: None,
        mark: None,
        first_missing: None,
        insert_returns: true,
        output_grain: Some(1016),
        source: 120,
        cameras: [5, 7],
        jpeg_base64: [None, None],
    };
    let packet = json!({"dispatch_grain":1000,"output_grain":1016,"verified":[7,120],"finish_us":19999,"status":"verified"});
    let get = |p: &serde_json::Value| pair.received(1000, 255, true, p.to_string().as_bytes());
    assert!(
        pair.received(1000, 127, true, packet.to_string().as_bytes())
            .is_none()
    );
    let ok = get(&packet).unwrap();
    assert_eq!(ok.color(), crate::MINT);
    assert!(ok.image.is_none() && ok.label.contains("19.999"));
    assert!(
        pair.received(1000, 255, false, packet.to_string().as_bytes())
            .is_none()
    );
    for (key, value) in [
        ("output_grain", json!(1017)),
        ("dispatch_grain", json!(999)),
        ("verified", json!([7, 121])),
        ("verified", json!([5, 120])),
        ("status", json!("black")),
        ("finish_us", json!(null)),
        ("jpeg_base64", json!("bad data")),
    ] {
        let mut invalid = packet.clone();
        invalid[key] = value;
        assert!(get(&invalid).is_none());
    }
    let mut fault = packet;
    fault["finish_us"] = json!(20000);
    assert_eq!(get(&fault).unwrap().issue(), Some("Return late"));
    fault["status"] = json!("black");
    fault["verified"] = json!(null);
    assert_eq!(get(&fault).unwrap().issue(), Some("Programme black"));
    fault["status"] = json!("missing");
    assert!(get(&fault).is_none());
    fault["finish_us"] = json!(null);
    assert_eq!(get(&fault).unwrap().issue(), Some("Return missed"));
}
