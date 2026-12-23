//! A role chooses the presentation, never the permissions or the connection.
use crate::{Desk, MINT, MUTED};
use anyhow::{Result, bail};
use gpui::{Context, KeyDownEvent, Window, div, prelude::*, rgb};
use std::ffi::OsString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Replay,
    Director,
    Engineering,
}

impl Role {
    const ALL: [Role; 3] = [Self::Replay, Self::Director, Self::Engineering];
    pub fn name(self) -> &'static str {
        match self {
            Self::Replay => "Replay",
            Self::Director => "Director",
            Self::Engineering => "Engineering",
        }
    }
    pub fn startup(args: &[OsString]) -> Result<(Option<Self>, &[OsString])> {
        if !args.first().is_some_and(|a| a == "--role") {
            return Ok((None, args));
        }
        let [_, name, rest @ ..] = args else {
            bail!("--role requires replay, director or engineering")
        };
        let Some(role) = Self::ALL.into_iter().find(|role| {
            name.to_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(role.name()))
        }) else {
            bail!("expected --role replay, director or engineering")
        };
        Ok((Some(role), rest))
    }
}

impl Desk {
    fn switch_role(&mut self, next: Role, cx: &mut Context<Self>) {
        if next == self.role {
            return;
        }
        // A role is only a layout. Keep the local draft while the
        // normal sample/mark checks continue in Desk::replace.
        if let Some(review) = &mut self.reviewing {
            review.hide();
        }
        if let Some(c) = &mut self.controls {
            c.close_menu()
        }
        self.previous = std::mem::replace(&mut self.role, next);
        cx.notify();
    }

    pub fn role_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // GPUI 0.2.2 on X11 suppresses synthetic releases but reports
        // is_held=false on repeated presses. Keep the latch across
        // layout changes so holding a key never becomes a fresh edit.
        let repeat = event.is_held || self.keys_down.contains(&event.keystroke.key);
        if !repeat {
            self.keys_down.insert(event.keystroke.key.clone());
        }
        let mods = event.keystroke.modifiers;
        if self.role == Role::Replay
            && self.reviewing.is_some()
            && mods == Default::default()
            && matches!(event.keystroke.key.as_str(), "left" | "right")
        {
            self.jog_key(event.keystroke.key == "right", repeat, cx);
            cx.stop_propagation();
            return;
        }
        if !repeat
            && self.role == Role::Replay
            && event.keystroke.key == "v"
            && (mods.platform || mods.control)
            && !mods.alt
            && !mods.shift
        {
            self.paste_spot(cx);
            return;
        }
        if repeat || event.keystroke.modifiers != Default::default() {
            return;
        }
        let next = match event.keystroke.key.as_str() {
            "1" => Role::Replay,
            "2" => Role::Director,
            "3" => Role::Engineering,
            "tab" => self.previous,
            key if self.role == Role::Replay => {
                if self.sample_key(key, cx) || self.preview_key(key, cx) {
                    cx.stop_propagation();
                }
                return;
            }
            _ => return,
        };
        self.switch_role(next, cx);
        cx.stop_propagation();
    }

    pub fn role_bar(&self, compact: bool, cx: &Context<Self>) -> gpui::Div {
        let status = if self.controls.as_ref().is_some_and(|c| c.pending) {
            "Preview edit pending"
        } else if self.state.is_err()
            || self
                .remote
                .as_ref()
                .is_some_and(crate::remote::Progress::stale)
        {
            "Controls unavailable"
        } else if let Some(c) = &self.controls
            && self.role == Role::Replay
        {
            c.status()
        } else if self.reviewing.is_some() {
            "Read only · Review paused"
        } else {
            "Read only"
        };
        let mut bar = div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(div().mr_2().text_color(rgb(MUTED)).child(status));
        for (index, role) in Role::ALL.into_iter().enumerate() {
            let active = self.role == role;
            bar = bar.child(
                div()
                    .id(("role", index))
                    .px_3()
                    .py_2()
                    .when(compact, |item| item.px_2().py_1())
                    .rounded_md()
                    .cursor_pointer()
                    .text_color(rgb(if active { MINT } else { MUTED }))
                    .when(active, |item| item.bg(rgb(0x20393e)))
                    .hover(|item| item.bg(rgb(0x253a47)))
                    .child(format!("{}  {}", index + 1, role.name()))
                    .on_click(cx.listener(move |desk, _, _, cx| desk.switch_role(role, cx))),
            );
        }
        bar
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_view_is_independent_of_preview_permission() {
        let args = [
            "--role",
            "director",
            "--remote",
            "test",
            "/session",
            "--preview",
        ]
        .map(OsString::from);
        let (role, rest) = Role::startup(&args).unwrap();
        assert_eq!(role, Some(Role::Director));
        assert_eq!(rest, &args[2..]);
        let mut read_only = args[..5].to_vec();
        read_only[1] = "replay".into();
        assert_eq!(Role::startup(&read_only).unwrap().1, &args[2..5]);
        read_only[1] = "unknown".into();
        assert!(Role::startup(&read_only).is_err());
    }
}
