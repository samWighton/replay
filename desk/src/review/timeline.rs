use super::{Action, MINT, MUTED, Viewer};
use gpui::{Bounds, Context, MouseButton, Pixels, canvas, div, prelude::*, px, relative, rgb};
use std::{cell::Cell, rc::Rc};

mod markers;

fn position(first: u64, last: u64, tick: u64) -> f32 {
    (tick - first) as f32 / (last - first).max(1) as f32
}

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
        let pos = |tick| position(first, last, tick);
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
        // Keep each stroke inside the track, including the final frame.
        let stroke = |at, width: f32| {
            let x = pos(at);
            div()
                .absolute()
                .left(relative(x))
                .ml(px(-width * x))
                .w(px(width))
        };
        for (tick, _) in &r.markers {
            strip = strip.child(stroke(*tick, 2.).top(px(7.)).h(px(7.)).bg(rgb(MUTED)));
        }
        for &at in &self.marks {
            strip = strip.child(stroke(at, 3.).top(px(34.)).h(px(10.)).bg(rgb(super::AMBER)));
        }
        let tick = self.visible().tick;
        strip = strip.child(stroke(tick, 3.).h_full().bg(rgb(0xffffff)));
        if self.wanted.tick != tick {
            strip = strip.child(stroke(self.wanted.tick, 2.).h_full().bg(rgb(MINT)));
        }
        div().child(strip).when(!r.markers.is_empty(), |timeline| {
            timeline.child(markers::row(self, cx))
        })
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
