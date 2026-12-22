use super::{Action, MINT, MUTED, Viewer};
use gpui::{Bounds, Context, MouseButton, Pixels, canvas, div, prelude::*, px, relative, rgb};
use std::{cell::Cell, rc::Rc};

fn seek(first: u64, last: u64, fraction: f64) -> u64 {
    first
        .saturating_add(((last - first) as f64 * fraction.clamp(0., 1.)).round() as u64)
        .min(last)
}

impl Viewer {
    pub(super) fn timeline(&self, cx: &Context<Self>) -> gpui::Div {
        let r = &self.archive;
        let first = r.first;
        let last = r.end - 1;
        let pos = |tick: u64| (tick - first) as f32 / (last - first).max(1) as f32;
        let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measured = bounds.clone();
        let tick_at = move |x: Pixels| {
            let b = bounds.get();
            seek(
                first,
                last,
                ((x - b.origin.x) / b.size.width.max(px(1.))) as f64,
            )
        };
        let down = tick_at.clone();
        let mut strip = div()
            .relative()
            .w_full()
            .h(px(48.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, event: &gpui::MouseDownEvent, _, cx| {
                    v.request(Action::Seek(down(event.position.x)), cx)
                }),
            )
            .on_mouse_move(cx.listener(move |v, event: &gpui::MouseMoveEvent, _, cx| {
                if event.dragging() {
                    let tick = tick_at(event.position.x);
                    if tick != v.wanted.tick {
                        v.request(Action::Seek(tick), cx);
                    }
                }
            }))
            .child(
                canvas(move |b, _, _| measured.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(14.))
                    .w_full()
                    .h(px(20.))
                    .rounded_sm()
                    .bg(rgb(0x233143)),
            );
        let c = self.cut;
        for (a, b, color) in [(c.first, c.switch, 0x237667), (c.switch, c.last, 0x446b99)] {
            strip = strip.child(
                div()
                    .absolute()
                    .top(px(14.))
                    .left(relative(pos(a)))
                    .w(relative(pos(b) - pos(a)))
                    .h(px(20.))
                    .bg(rgb(color)),
            );
        }
        for (tick, _) in &r.markers {
            strip = strip.child(
                div()
                    .absolute()
                    .left(relative(pos(*tick)))
                    .top(px(7.))
                    .h(px(7.))
                    .w(px(2.))
                    .bg(rgb(MUTED)),
            );
        }
        for &at in &self.marks {
            strip = strip.child(
                div()
                    .absolute()
                    .left(relative(pos(at)))
                    .top(px(34.))
                    .h(px(10.))
                    .w(px(3.))
                    .bg(rgb(super::AMBER)),
            );
        }
        let tick = self.visible().tick;
        strip = strip.child(
            div()
                .absolute()
                .left(relative(pos(tick)))
                .w(px(3.))
                .h_full()
                .bg(rgb(0xffffff)),
        );
        if self.wanted.tick != tick {
            strip = strip.child(
                div()
                    .absolute()
                    .left(relative(pos(self.wanted.tick)))
                    .w(px(2.))
                    .h_full()
                    .bg(rgb(MINT)),
            );
        }
        let mut labels = div().flex().justify_between().flex_wrap().gap_2().text_sm();
        for (i, (at, label)) in r.markers.iter().enumerate() {
            let at = *at;
            labels = labels.child(
                div()
                    .id(("marker", i))
                    .cursor_pointer()
                    .text_color(rgb(if tick == at { MINT } else { MUTED }))
                    .hover(|s| s.text_color(rgb(0xffffff)))
                    .child(format!("{label}  {at}"))
                    .on_click(cx.listener(move |v, _, _, cx| v.request(Action::Seek(at), cx))),
            );
        }
        div().child(strip).child(labels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seek_clamps_to_real_frames() {
        assert_eq!(seek(450, 590, -0.1), 450);
        assert_eq!(seek(450, 590, 0.5), 520);
        assert_eq!(seek(450, 590, 1.1), 590);
        assert_eq!(seek(50, 50, 0.3), 50);
    }
}
