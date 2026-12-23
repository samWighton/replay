//! Camera JPEGs are released on the live clock, programme JPEGs on
//! presentation. A model peak is always a release turn on this FIFO.
use super::*;

impl Report {
    // The other picture competing on the link usually has a different
    // source index. Never offer a jump outside that lane's schedule.
    pub(super) fn link_peer(&self, slot: usize, lane: usize) -> Option<(usize, usize, u64)> {
        let other = match lane {
            1 => 6,
            6 => 1,
            _ => return None,
        };
        let turn = self.release_turn(slot, lane);
        let (slot, point) = self.at_turn(turn, other)?;
        point.us.map(|us| (slot, other, us))
    }

    pub(super) fn link_ready(&self, turn: usize) -> (u64, usize) {
        let camera = self.desk.finish_us.samples.get(turn).copied();
        let output = turn
            .checked_sub(self.programme_delay())
            .and_then(|i| self.grade.programme.monitor.as_ref()?.turn_us.get(i)?.2);
        match (camera, output) {
            (Some(a), Some(b)) if a > b => (a, 1),
            (_, Some(b)) => (b, 6),
            (Some(a), None) => (a, 1),
            (None, None) => unreachable!("outside combined delivery window"),
        }
    }

    pub(super) fn link_target(&self, turn: usize) -> (usize, usize) {
        let (_, lane) = self.link_ready(turn);
        if lane == 6 && !self.release {
            (turn - self.programme_delay(), lane)
        } else {
            (turn, lane)
        }
    }

    pub(super) fn valid_joint_link(&self) -> bool {
        let Some(link) = &self.desk.with_return else {
            return true;
        };
        if !self
            .desk
            .payload_model
            .as_ref()
            .is_some_and(|base| link.extends_cameras(base))
            || self.desk.complete_sets != self.frames
            || !self
                .grade
                .programme
                .monitor
                .as_ref()
                .is_some_and(|m| m.turn_us.iter().all(|row| row.2.is_some()))
        {
            return false;
        }
        let n = self.frames + self.programme_delay() - READ;
        let ready = (0..n).map(|t| self.link_ready(t).0).collect::<Vec<_>>();
        link.valid(n, n, &ready)
    }
}

impl View {
    pub(super) fn sharing(&self) -> bool {
        self.joint && matches!(self.anchor, 1 | 6)
    }

    pub(super) fn peer(&self) -> Option<(usize, usize, u64)> {
        if !self.sharing()
            || self
                .report
                .concurrent_fault(self.slot, self.anchor)
                .is_some()
        {
            return None;
        }
        self.report.link_peer(self.slot, self.anchor)
    }

    pub(super) fn shared_turn(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let r = &self.report;
        let turn = r.release_turn(self.slot, self.anchor);
        let Some(target @ (slot, lane, us)) = self.peer() else {
            let which = if r.link_peer(self.slot, self.anchor).is_some() {
                "Cameras + return"
            } else if self.anchor == 1 {
                "Camera lead-in"
            } else {
                "Return tail"
            };
            return text(format!("Link turn {turn} · {which}"), MUTED).into_any_element();
        };
        let name = if lane == 6 { "Return" } else { "Cameras" };
        let source = slot - r.delay(lane);
        text(
            format!(
                "Link turn {turn} · Tab  {name} {source} +{:.3} ms ›",
                us as f64 / 1000.
            ),
            BLUE,
        )
        .id("link-peer")
        .cursor_pointer()
        .bg(rgb(PANEL))
        .px_2()
        .hover(|el| el.bg(rgb(0x25435b)))
        .on_click(cx.listener(move |v, _, _, cx| {
            if v.peer() == Some(target) {
                v.same_turn(cx);
            }
        }))
        .into_any_element()
    }
    pub(super) fn link(&self) -> Option<&payload::Link> {
        match (self.anchor, self.joint) {
            (1, false) => self.report.desk.payload_model.as_ref(),
            (1 | 6, true) => self.report.desk.with_return.as_ref(),
            _ => None,
        }
    }
    pub(super) fn toggle_joint(&mut self, cx: &mut Context<Self>) {
        if matches!(self.anchor, 1 | 6) && self.report.desk.with_return.is_some() {
            self.joint = !self.joint;
            cx.notify();
        }
    }
    pub(super) fn joint_button(&self, cx: &Context<Self>) -> gpui::Stateful<gpui::Div> {
        let joint = self.joint;
        let label = match (joint, self.anchor) {
            (true, _) => "B  8 + PGM",
            (false, 6) => "B  Link model",
            _ => "B  8 cams",
        };
        text(label,BLUE).id("joint-model").cursor_pointer().bg(rgb(PANEL)).px_2()
            .hover(|el|el.bg(rgb(0x25435b)))
            .tooltip(|_,cx|cx.new(|_|super::super::TimelineTip("Compare eight camera JPEGs with the same traffic plus the delayed programme return · One deadline per release turn".into())).into())
            .on_click(cx.listener(move|v,_,_,cx|if v.joint==joint {v.toggle_joint(cx)}))
    }
}
