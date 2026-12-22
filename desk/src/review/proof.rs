//! Read-only cut inspection. The four pictures belong to the saved cut,
//! not whichever pair the operator has since jogged to.
use super::{Action, Cut, Viewer, render_image};
use crate::{AMBER, MINT, MUTED};
use gpui::{Context, RenderImage, div, img, prelude::*, px, rgb};
use std::sync::Arc;

pub(super) struct Proof {
    cut: Cut,
    images: Vec<Option<Arc<RenderImage>>>,
    ticket: Arc<()>,
}

impl Viewer {
    pub(super) fn show_proof(&mut self, cx: &mut Context<Self>) {
        if self.pending || self.pick_target.is_some() || self.archive.end - self.archive.first < 2 {
            return;
        }
        let cut = self.cut;
        let archive = self.archive.clone();
        let remote = self.remote.clone();
        self.proof = Some(Proof {
            cut,
            images: vec![],
            ticket: Arc::new(()),
        });
        self.pending = true;
        self.notice.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { cut.pictures(&remote, &archive) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.pending = false;
                // Escape during the request restores navigation. Respect
                // any new destination rather than reopening the sheet.
                let Some(proof) = &mut v.proof else {
                    v.request(Action::Step(0), cx);
                    return;
                };
                match result {
                    Ok(images) => {
                        proof.images = images.into_iter().map(|p| p.map(render_image)).collect()
                    }
                    Err(e) => {
                        v.proof = None;
                        v.notice = format!("Cut check failed: {e:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn close_proof(&mut self, cx: &mut Context<Self>) {
        if let Some(proof) = self.proof.take() {
            for image in proof.images.into_iter().flatten() {
                cx.drop_image(image, None);
            }
            cx.notify();
        }
    }

    pub(super) fn open_boundary(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(proof) = self.proof.as_ref().filter(|p| p.images.len() == 4) else {
            return;
        };
        let target = proof.cut.at(proof.cut.boundaries()[index].0);
        self.close_proof(cx);
        self.request(Action::Recall(target), cx);
    }
}

impl Proof {
    fn current(&self, ticket: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.ticket, ticket)
    }

    pub(super) fn view(
        &self,
        viewer: &Viewer,
        height: f32,
        cx: &Context<Viewer>,
    ) -> gpui::Stateful<gpui::Div> {
        let ticket = self.ticket.clone();
        let mut body = div().flex().flex_col().gap_3()
            .child(div().flex().justify_between().items_center()
                .child(div().text_xl().child(format!("Check cut   /   {}",viewer.archive.title)))
                .child(div().id("back-to-pair").cursor_pointer().rounded_md().px_3().py_2()
                    .bg(rgb(0x223243)).hover(|s|s.bg(rgb(0x305164))).child("Esc   Back")
                    .on_click(cx.listener(move |v,_,_,cx| {
                        if v.proof.as_ref().is_some_and(|p|p.current(&ticket)) { v.close_proof(cx); }
                    }))))
            .child(div().text_color(rgb(MUTED)).child("Boundary frames only   ·   Click a picture or press 1–4 to inspect that frame with both cameras"));
        if self.images.is_empty() {
            body = body.child("Loading cut boundaries…");
        } else {
            let points = self.cut.boundaries();
            for row in 0..2 {
                let mut pair = div().flex().gap_4();
                for i in [row * 2, row * 2 + 1] {
                    let (tick, camera) = points[i];
                    let ticket = self.ticket.clone();
                    let label = ["In", "Before cut", "After cut", "Out"][i];
                    let mut screen = div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w_full()
                        .h(px(height))
                        .bg(rgb(0x060a10));
                    screen = if let Some(image) = &self.images[i] {
                        screen.child(
                            img(image.clone())
                                .size_full()
                                .object_fit(gpui::ObjectFit::Contain),
                        )
                    } else {
                        screen.child(
                            div()
                                .text_color(rgb(AMBER))
                                .child("Missing frame · open to inspect"),
                        )
                    };
                    pair = pair.child(
                        div()
                            .id(("boundary", i))
                            .flex_1()
                            .min_w(px(0.))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_color(rgb(if row == 0 { MINT } else { 0x91c9ff }))
                            .hover(|s| s.text_color(rgb(0xffffff)))
                            .child(format!(
                                "{}   {label}   /   {}    ·    {tick}",
                                i + 1,
                                viewer.archive.angles[camera]
                            ))
                            .child(screen)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.proof.as_ref().is_some_and(|p| p.current(&ticket)) {
                                    v.open_boundary(i, cx);
                                }
                            })),
                    );
                }
                body = body.child(pair);
            }
        }
        div()
            .id("cut-proof")
            .track_focus(&viewer.focus)
            .on_key_down(cx.listener(Viewer::key))
            .size_full()
            .overflow_y_scroll()
            .bg(rgb(0x0e151e))
            .text_color(rgb(0xebf1f8))
            .p_6()
            .child(body)
    }
}
