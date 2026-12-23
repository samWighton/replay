//! Local selection of an existing shared hold. Never issue a renewal,
//! change the hold on another desk, or silently follow a replacement.
use super::{Controls, Desk, Field, Mode, Snapshot};
use crate::{Role, operator::seconds, samples::Samples};
use gpui::{Context, div, prelude::*, rgb};

type Mark = [u64; 3];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Page {
    pub mark: Mark,
    pub count: usize,
    position: usize,
    older: Option<Mark>,
    newer: Option<Mark>,
}

impl Controls {
    pub(super) fn page(&self, s: &Snapshot) -> Option<Page> {
        if !self.enabled()
            || self.epoch != Some(s.inspection.epoch)
            || s.preview_occupied()
            || s.cue_limit.is_none()
            || s.delay == 0
            || s.inputs[1].is_none()
        {
            return None;
        }
        let mut marks = s.shared_marks.clone()?;
        marks.sort_unstable_by_key(|&[start, end, until]| (end, start, until));
        marks.dedup();
        let mark = match self.menu {
            Some(Field::Marks(mark)) => mark,
            None | Some(Field::Mode) if marks.len() > 1 => self.pinned_mark(s).or(s.latest_mark)?,
            _ => return None,
        };
        let index = marks.iter().position(|&m| m == mark)?;
        Some(Page {
            mark,
            count: marks.len(),
            position: index + 1,
            older: index.checked_sub(1).map(|i| marks[i]),
            newer: marks.get(index + 1).copied(),
        })
    }

    pub(super) fn browse(&mut self, s: &Snapshot, key: &str) -> bool {
        let Some(shown) = self.mark_page else {
            return false;
        };
        if self.page(s) != Some(shown) {
            return false;
        }
        match (self.menu, key) {
            (None | Some(Field::Mode), "k") => self.menu = Some(Field::Marks(shown.mark)),
            (Some(Field::Marks(_)), "left") if shown.older.is_some() => {
                self.menu = shown.older.map(Field::Marks)
            }
            (Some(Field::Marks(_)), "right") if shown.newer.is_some() => {
                self.menu = shown.newer.map(Field::Marks)
            }
            (Some(Field::Marks(_)), "enter") => {
                if self.pinned != Some(shown.mark) {
                    self.confirmed_trim = None;
                }
                self.recipe.mode = Mode::Park;
                self.pinned = Some(shown.mark);
                self.menu = None;
                self.message = "Mark selected locally · Preview unchanged".into();
            }
            _ => return false,
        }
        self.retire_actions();
        true
    }

    pub(super) fn mark_choices(
        &self,
        mut row: gpui::Div,
        s: &Snapshot,
        samples: &Samples,
        cx: &Context<Desk>,
    ) -> gpui::Div {
        let Some(page) = self.mark_page else {
            return row.child("Mark expired or unconfirmed · Back to reselect");
        };
        let [start, end, until] = page.mark;
        let ticket = self.interaction;
        let button = |key: &'static str, label: &'static str| {
            div()
                .id(key)
                .rounded_md()
                .px_2()
                .py_2()
                .bg(rgb(0x26444b))
                .cursor_pointer()
                .hover(|b| b.bg(rgb(0x34606a)))
                .child(label)
                .on_click(cx.listener(move |desk, _, _, cx| {
                    if desk
                        .controls
                        .as_ref()
                        .is_some_and(|c| c.interaction == ticket && c.mark_page == Some(page))
                    {
                        desk.browse_marks(key, cx);
                    }
                }))
        };
        if page.older.is_some() {
            row = row.child(button("left", "← Older"));
        }
        let label = if self.pinned_mark(s) == Some(page.mark) {
            "Pinned"
        } else if s.latest_mark == Some(page.mark) {
            "Latest"
        } else {
            "Mark"
        };
        row = row.child(div().text_sm().child(format!(
            "{label} {}/{}  ·  {}  ·  {}  ·  expires in {}",
            page.position,
            page.count,
            crate::operator::pictures(start, end),
            seconds(end - start),
            seconds(until - s.inspection.tick)
        )));
        if self.path.remote.is_some() {
            row = row.child(
                div()
                    .text_sm()
                    .child(format!("{} A/B pairs", samples.sample_count(page.mark))),
            );
        }
        if page.newer.is_some() {
            row = row.child(button("right", "Newer →"));
        }
        row = row.child(button("enter", "Enter · Select"));
        if let Some([first, end]) = self.trim(s) {
            let effect = if self.pinned == Some(page.mark) {
                "Keeps"
            } else {
                "Clears"
            };
            row = row.child(
                div()
                    .text_sm()
                    .text_color(rgb(crate::AMBER))
                    .child(format!("{effect} trim {first}–{}", end - 1)),
            );
        }
        row
    }
}

impl Desk {
    pub(super) fn browse_marks(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.role != Role::Replay
            || self.reviewing.is_some()
            || self
                .remote
                .as_ref()
                .is_some_and(crate::remote::Progress::stale)
        {
            return false;
        }
        let (Some(c), Ok(s)) = (&mut self.controls, &self.state) else {
            return false;
        };
        if !c.browse(s, key) {
            return false;
        }
        if key == "enter" {
            self.samples.retain_mark(c.pinned_mark(s));
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Endpoint;

    const FIRST: Mark = [1, 3, 550];
    const SECOND: Mark = [0, 4, 650];
    const LAST: Mark = [1, 4, 750];

    fn session() -> (Controls, Snapshot) {
        let mut s = crate::decode(include_bytes!("../../monitor-example.json")).unwrap();
        s.inspection.preview = None;
        s.latest_mark = Some(LAST);
        s.shared_marks = Some(vec![LAST, FIRST, SECOND]);
        let mut c = Controls::new(Endpoint {
            path: "/fixture".into(),
            remote: None,
        });
        c.observe(Some(&s));
        c.recipe.mode = Mode::Park;
        c.pinned = Some(LAST);
        c.confirmed_trim = Some([2, 4]);
        c.bind_keys(Some(&s));
        (c, s)
    }

    #[test]
    fn browse_is_local_and_selects_the_exact_confirmed_hold() {
        let (mut c, s) = session();
        let generation = c.generation;
        assert!(c.browse(&s, "k"));
        assert!(c.rendered.is_empty());
        assert!(!c.browse(&s, "left"));
        c.bind_keys(Some(&s));
        assert!(c.rendered.is_empty() && c.browse(&s, "left"));
        assert_eq!(c.trim(&s), Some([2, 4]));
        c.close_menu();
        assert_eq!(c.pinned_mark(&s), Some(LAST));
        for key in ["k", "left", "left", "right", "enter"] {
            c.bind_keys(Some(&s));
            assert!(c.browse(&s, key));
        }
        assert_eq!(c.generation, generation);
        assert_eq!(c.pinned_mark(&s), Some(SECOND));
        assert!(c.trim(&s).is_none() && c.rendered.is_empty());
        c.bind_keys(Some(&s));
        for key in ["a", "b"] {
            let (_, action, guard) = c.rendered.iter().find(|(k, _, _)| *k == key).unwrap();
            assert!(
                action
                    .command(100, *guard)
                    .unwrap()
                    .ends_with(" 0 4 650 1500")
            );
        }
    }

    #[test]
    fn changed_neighbours_renewal_and_link_loss_cannot_retarget_selection() {
        let (mut c, mut s) = session();
        assert!(c.browse(&s, "k"));
        c.bind_keys(Some(&s));
        s.shared_marks = Some(vec![FIRST, LAST]);
        assert!(!c.browse(&s, "left"));
        c.bind_keys(Some(&s));
        assert!(c.browse(&s, "left"));
        c.bind_keys(Some(&s));
        s.shared_marks = Some(vec![[1, 3, 551], LAST]);
        assert!(!c.browse(&s, "enter"));
        c.bind_keys(Some(&s));
        assert!(c.mark_page.is_none() && c.rendered.is_empty());
        s.shared_marks = None;
        c.bind_keys(Some(&s));
        assert!(!c.browse(&s, "enter"));
        c.observe(None);
        assert!(c.menu.is_none());
        assert!(c.message.contains("mark browser closed"));
        assert_eq!(c.pinned_mark(&s), Some(LAST));
        assert_eq!(c.trim(&s), Some([2, 4]));
    }
}
