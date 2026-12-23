//! Independent confidence samples in presentation order, including gaps.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Arc;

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

pub(super) struct Frame {
    bytes: usize,
    image: Option<Arc<gpui::RenderImage>>,
}

fn decode<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<Frame>, D::Error> {
    use serde::de::Error;
    let data = Vec::<Option<String>>::deserialize(d)?;
    if !(2..=50).contains(&data.len()) {
        return Err(D::Error::custom("Invalid replay JPEG count"));
    }
    data.into_iter()
        .map(|entry| {
            let Some(encoded) = entry else {
                return Ok(Frame {
                    bytes: 0,
                    image: None,
                });
            };
            let bytes = STANDARD.decode(encoded).map_err(D::Error::custom)?;
            if bytes.len() > replay_processing::proxy::MAX_JPEG {
                return Err(D::Error::custom("Oversized return JPEG"));
            }
            let image = crate::jpeg::live(&bytes)
                .and_then(crate::compare::image_from_bgra)
                .map_err(D::Error::custom)?;
            Ok(Frame {
                bytes: bytes.len(),
                image: Some(image),
            })
        })
        .collect()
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
    fn return_step(&self, i: usize, key: &str) -> Option<usize> {
        let first = self.replay_start?;
        let last = first + self.mark_len() - 1;
        match key {
            "home" => Some(first),
            "end" => Some(last),
            "left" if i > first => Some(i - 1),
            "right" if i < last => Some(i + 1),
            "j" => {
                (first + 1..=last).find(|&at| self.grade.camera(at) != self.grade.camera(at - 1))
            }
            _ => None,
        }
    }
}

impl View {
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
                if e.keystroke.modifiers!=Default::default() || e.is_held && !matches!(key,"left"|"right"){return;}
                if matches!(key,"escape"|"space"){v.showing_return=false;}
                else {
                    let delay=v.report.delay(v.anchor);
                    let Some(next)=v.report.return_step(v.slot-delay,key) else{return;};
                    v.slot=next+delay;
                }
                cx.notify();
            }))
            .child(div().flex().flex_col().gap_2()
                .child(row().justify_between().child("Synthetic MXL rehearsal · Independent Programme return")
                    .child(text("Esc · Back to timing",BLUE).id("back").cursor_pointer().on_click(cx.listener(|v,_,_,cx|{v.showing_return=false;cx.notify();}))))
                .child(row().justify_between()
                    .child(format!("Planned {} · Source {source} · {:.2} s old",r.grade.angle(i),(i+r.programme_delay()-source) as f64/50.))
                    .child(text(format!("Programme: {}",fault.unwrap_or("On time")),if fault.is_some(){AMBER}else{MINT}))
                    .child(text(status,if received.is_none_or(|us|us>=PERIOD){AMBER}else{BLUE})))
                .child(proof::picture(&frames[j].image,320.,"No JPEG received"))
                .child(self.retention_row(String::new(),MUTED,cx))
                .child(p.monitor_detail(i))
                .child(text(format!("Output Grain {}   ·   Flow {}",p.first+i as u64,p.flow.as_deref().unwrap()),MUTED))
                .child(text("← →  Picture     Home / End  Bounds     J  Angle change     Space  Back to timing",BLUE)))
    }
}

#[test]
fn returns_keep_empty_positions_and_bound_decoding() {
    use serde_json::json;
    let read = |rows| serde_json::from_value::<Images>(json!({"jpeg_base64":rows}));
    assert!(read(json!([null, null])).is_ok());
    assert!(read(json!([null, "YWJj"])).is_err());
    assert!(read(json!(vec![None::<String>; 51])).is_err());
    assert!(serde_json::from_value::<Images>(json!({"omitted":"other"})).is_err());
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
}
