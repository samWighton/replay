//! The label row shares the scrub track's coordinates, but clicks seek the
//! original integer frame. Even two markers in the same pixel stay selectable.
use super::{Action, MINT, MUTED, Viewer, position};
use gpui::{
    App, Context, Corner, Entity, FocusHandle, KeyDownEvent, Pixels, ScrollHandle, Window,
    anchored, canvas, deferred, div, point, prelude::*, px, rgb,
};
use std::ops::Range;

struct Label {
    entries: Range<usize>,
    left: Pixels,
    width: Pixels,
}

// Input is chronological. A merge can move a label left at the right edge,
// so recheck its predecessor. Never move an unrelated label to make room.
fn layout(width: Pixels, anchors: &[(Pixels, Pixels)]) -> Vec<Label> {
    let mut row: Vec<Label> = Vec::new();
    for (i, &(x, natural)) in anchors.iter().enumerate() {
        let mut start = i;
        loop {
            let center = (anchors[start].0 + x) / 2.;
            let w = if start == i {
                natural.clamp(px(48.), px(180.))
            } else {
                px(108.)
            }
            .min(width);
            let left = (center - w / 2.).clamp(px(0.), width - w);
            if let Some(prev) = row.pop_if(|prev| {
                prev.left + prev.width + px(4.) > left
                    || anchors[prev.entries.end - 1].0 == anchors[start].0
            }) {
                start = prev.entries.start;
                continue;
            }
            row.push(Label {
                entries: start..i + 1,
                left,
                width: w,
            });
            break;
        }
    }
    row
}

struct Menu {
    focus: FocusHandle,
    scroll: ScrollHandle,
    entries: Range<usize>,
    cursor: usize,
}

struct FullName(String);

impl Render for FullName {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(320.).min(window.viewport_size().width - px(16.)))
            .p_2()
            .rounded_md()
            .bg(rgb(0x1b2937))
            .text_sm()
            .text_color(rgb(0xebf1f8))
            .child(self.0.clone())
    }
}

/// Use the actual laid-out width and font, not the window width or character
/// count. The viewer owns navigation; only the open menu is local to this row.
pub(super) fn row(viewer: &Viewer, cx: &Context<Viewer>) -> impl IntoElement {
    let archive = viewer.archive.clone();
    let current = viewer.visible().tick;
    let view = cx.entity();
    canvas(
        move |bounds, window, cx| {
            let mut markers: Vec<_> = archive.markers.iter().collect();
            markers.sort_by_key(|m| m.0);
            let menu = window.use_state(cx, |_, cx| Menu {
                focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
                entries: 0..0,
                cursor: 0,
            });
            let style = window.text_style();
            let width = bounds.size.width;
            let anchors: Vec<_> = markers
                .iter()
                .map(|(at, name)| {
                    let text = format!("{at}  {name}");
                    let run = style.to_run(text.len());
                    let line = window
                        .text_system()
                        .shape_line(text.into(), px(14.), &[run], None);
                    (
                        width * position(archive.first, archive.end - 1, *at),
                        line.width.ceil() + px(14.),
                    )
                })
                .collect();
            let mut row = div().relative().size_full().text_size(px(14.));
            for Label {
                entries,
                left,
                width,
            } in layout(width, &anchors)
            {
                let group = &markers[entries.clone()];
                let active = group.iter().position(|m| m.0 == current);
                let (at, name) = group[0];
                let at = *at;
                let text = if group.len() == 1 {
                    format!("{at}  {name}")
                } else if width < px(96.) {
                    format!("{} ▾", group.len())
                } else if let Some(i) = active {
                    format!("{} ▾  {}", group.len(), group[i].1)
                } else {
                    format!("{} markers  ▾", group.len())
                };
                let menu = menu.clone();
                row = row.child(
                    div()
                        .id(("marker", entries.start))
                        .absolute()
                        .left(left)
                        .w(width)
                        .h_full()
                        .rounded_md()
                        .px(px(6.))
                        .line_height(px(28.))
                        .truncate()
                        .text_center()
                        .cursor_pointer()
                        .text_color(rgb(if active.is_some() { MINT } else { MUTED }))
                        .when(entries.len() > 1, |d| d.bg(rgb(0x1b2937)))
                        .when(
                            entries.len() == 1 && anchors[entries.start].1 > width,
                            |d| {
                                let full = text.clone();
                                d.tooltip(move |_, cx| cx.new(|_| FullName(full.clone())).into())
                            },
                        )
                        .hover(|s| s.bg(rgb(0x305164)).text_color(rgb(0xffffff)))
                        .child(text)
                        .on_click(window.listener_for(&view, move |v, _, window, cx| {
                            if entries.len() == 1 {
                                v.request(Action::Seek(at), cx);
                            } else {
                                menu.update(cx, |m, cx| {
                                    m.entries = entries.clone();
                                    m.cursor = active.unwrap_or(0);
                                    m.scroll.scroll_to_item(m.cursor);
                                    window.focus(&m.focus);
                                    cx.notify();
                                });
                            }
                        })),
                );
            }
            let m = menu.read(cx);
            if m.focus.is_focused(window) {
                let range = m.entries.clone();
                let x = (anchors[range.start].0 + anchors[range.end - 1].0) / 2.;
                let list = popup(&markers[range], &menu, &view, window, cx);
                row = row.child(deferred(
                    anchored()
                        .anchor(Corner::BottomLeft)
                        .position(bounds.origin + point(x - px(140.), -px(4.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(list),
                ));
            }
            let mut row = row.into_any_element();
            row.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
            row
        },
        |_, mut row, window, cx| row.paint(window, cx),
    )
    .w_full()
    .h(px(28.))
}

fn popup(
    markers: &[&(u64, String)],
    state: &Entity<Menu>,
    view: &Entity<Viewer>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let menu = state.read(cx);
    let ticks: Vec<_> = markers.iter().map(|m| m.0).collect();
    let state = state.clone();
    let size = window.viewport_size();
    div()
        .id("marker-choices")
        .track_focus(&menu.focus)
        .track_scroll(&menu.scroll)
        .occlude()
        .overflow_y_scroll()
        .w(px(280.).min(size.width - px(16.)))
        .max_h(px(256.).min(size.height - px(16.)))
        .p_1()
        .rounded_md()
        .bg(rgb(0x1b2937))
        .shadow_lg()
        .on_mouse_down_out(window.listener_for(view, |v, _, w, _| w.focus(&v.focus)))
        .on_key_down(
            window.listener_for(view, move |v, e: &KeyDownEvent, w, cx| {
                let modifiers = e.keystroke.modifiers;
                if modifiers.platform || modifiers.control || modifiers.alt {
                    return;
                }
                match e.keystroke.key.as_str() {
                    key @ ("up" | "down" | "home" | "end") => state.update(cx, |menu, cx| {
                        menu.cursor = match key {
                            "home" => 0,
                            "end" => ticks.len() - 1,
                            "up" => menu.cursor.saturating_sub(1),
                            _ => (menu.cursor + 1).min(ticks.len() - 1),
                        };
                        menu.scroll.scroll_to_item(menu.cursor);
                        cx.notify();
                    }),
                    "enter" => {
                        w.focus(&v.focus);
                        v.request(Action::Seek(ticks[state.read(cx).cursor]), cx);
                    }
                    "escape" => w.focus(&v.focus),
                    _ => {
                        w.focus(&v.focus);
                        return;
                    }
                }
                cx.stop_propagation();
            }),
        )
        .children(markers.iter().enumerate().map(|(i, (at, name))| {
            let at = *at;
            div()
                .id(("marker-choice", i))
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .when(i == menu.cursor, |d| d.bg(rgb(0x26444b)))
                .hover(|s| s.bg(rgb(0x305164)))
                .child(format!("{at}   {name}"))
                .on_click(window.listener_for(view, move |v, _, w, cx| {
                    w.focus(&v.focus);
                    v.request(Action::Seek(at), cx);
                }))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uneven_frames_keep_their_anchors_and_endpoints_stay_inside() {
        let width = px(1000.);
        let anchors = [450, 478, 555, 590].map(|t| (width * position(450, 590, t), px(80.)));
        let row = layout(width, &anchors);
        assert_eq!(row.len(), 4);
        assert_eq!(row[0].left, px(0.));
        assert_eq!(row[1].left, px(160.));
        assert_eq!(row[2].left, px(710.));
        assert_eq!(row[3].left + row[3].width, width);
    }

    #[test]
    fn collisions_group_only_the_nearby_frames() {
        let anchors = [0., 330., 331., 332., 600.].map(|x| (px(x), px(80.)));
        let row = layout(px(600.), &anchors);
        assert_eq!(
            row.iter().map(|l| l.entries.clone()).collect::<Vec<_>>(),
            [0..1, 1..4, 4..5]
        );
        assert_eq!(row[1].left + row[1].width / 2., px(331.));
    }

    #[test]
    fn one_frame_and_coincident_ticks_keep_exact_targets() {
        assert!(layout(px(320.), &[]).is_empty());
        assert_eq!(position(50, 50, 50), 0.);
        let ticks = [u64::MAX - 3, u64::MAX - 2, u64::MAX - 2, u64::MAX - 1];
        let anchors = ticks.map(|t| (px(400.) * position(0, u64::MAX - 1, t), px(180.)));
        let row = layout(px(400.), &anchors);
        assert_eq!(row.len(), 1);
        assert_eq!(&ticks[row[0].entries.clone()], &ticks);
        // A compact group must not leave the second label for the same
        // frame in a separate hit target, even if that label would fit.
        let anchors =
            [(0., 180.), (80., 180.), (170., 180.), (170., 48.)].map(|(x, w)| (px(x), px(w)));
        assert_eq!(layout(px(400.), &anchors)[0].entries, 0..4);
    }

    #[test]
    fn resizing_never_loses_an_entry_or_overlaps_targets() {
        for width in [0., 36., 96., 180., 320., 480., 800., 1072.] {
            for n in 1..=16 {
                let anchors: Vec<_> = (0..n)
                    .map(|i| {
                        (
                            px(width) * position(0, n - 1, i),
                            px(if i % 3 == 0 { 900. } else { 56. }),
                        )
                    })
                    .collect();
                let row = layout(px(width), &anchors);
                let mut next = 0;
                let mut min = px(0.);
                for label in row {
                    assert_eq!(label.entries.start, next);
                    assert!(!label.entries.is_empty());
                    assert!(label.left >= min && label.left + label.width <= px(width));
                    min = label.left + label.width + px(4.);
                    next = label.entries.end;
                }
                assert_eq!(next, anchors.len());
            }
        }
    }
}
