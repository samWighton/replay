//! A fixed three-Grain readback, independent of the optional local bank.
use super::*;
use std::sync::Arc;

type Pictures = [Option<Arc<gpui::RenderImage>>; 3];

#[derive(Deserialize)]
pub(super) struct Proof {
    source: usize,
    flow: String,
    grain: u64,
    #[serde(deserialize_with = "images")]
    jpeg: Pictures,
}

fn images<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Pictures, D::Error> {
    use serde::de::Error;
    let bytes = <[Option<Vec<u8>>; 3]>::deserialize(d)?;
    let mut frames = std::array::from_fn(|_| None);
    for (frame, data) in frames.iter_mut().zip(bytes) {
        if let Some(data) = data {
            if data.len() > replay_processing::proxy::MAX_JPEG {
                return Err(D::Error::custom("Oversized readback JPEG"));
            }
            *frame = Some(
                crate::jpeg::live(&data)
                    .and_then(crate::compare::image_from_bgra)
                    .map_err(D::Error::custom)?,
            );
        }
    }
    Ok(frames)
}

impl Programme {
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
fn skips_are_not_substitute_pictures_and_proof_cannot_move_between_flows() {
    let mut p = super::tests::fixture().grade.programme;
    let flow = "3223289a-7d9b-42cd-bb86-060dd191e260".to_owned();
    p.flow = Some(flow.clone());
    p.proof = Some(Proof {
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
    pub(super) fn open_proof(&mut self, cx: &mut Context<Self>) {
        if self.report.grade.programme.proof.is_some() {
            self.showing_proof = true;
            cx.notify();
        }
    }
    pub(super) fn proof_button(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let proof = self.report.grade.programme.proof.as_ref()?;
        Some(
            text(format!("P · Readback {}", proof.source), BLUE)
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
            let mut picture = div()
                .w_full()
                .h(px(170.))
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x253547));
            picture = match image {
                Some(image) => picture.child(
                    gpui::img(image.clone())
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                ),
                None => picture.child("No readback"),
            };
            pictures = pictures.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .bg(rgb(PANEL))
                    .child(text(
                        format!(
                            "{} · {} · Camera {}",
                            ["Before", "Selected", "After"][j],
                            self.report
                                .replayed(i)
                                .map_or_else(|| format!("Source {i}"), |s| format!("Replay {s}")),
                            grade.angle(i)
                        ),
                        if j == 1 { BLUE } else { MUTED },
                    ))
                    .child(picture)
                    .child(text(status, colour))
                    .child(format!("Output tick {}", p.first + i as u64))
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
            .child(div().flex().flex_col().gap_4()
                .child(row().justify_between().child("PROGRAMME · Synthetic MXL readback")
                    .child(text("Esc · Back to timing",BLUE).id("back").cursor_pointer().on_click(cx.listener(|v,_,_,cx|{v.showing_proof=false;cx.notify();}))))
                .child(format!("Output Flow {}",proof.flow)).child(pictures)
                .child(text("JPEGs from verified receiver bytes · Camera labels follow the edit plan · Times relative to presentation",MUTED)))
    }
}
