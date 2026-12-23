//! Inspect concurrent incidents without confusing release time and source time.
use super::*;

impl Report {
    pub(super) fn concurrent_fault(
        &self,
        slot: usize,
        lane: usize,
    ) -> Option<(usize, usize, usize)> {
        if !self.point(lane, slot)?.fault() {
            return None;
        }
        let turn = self.release_turn(slot, lane);
        (1..LANES).find_map(|step| {
            let other = (lane + step) % LANES;
            let (next, point) = self.at_turn(turn, other)?;
            point.fault().then_some((turn, next, other))
        })
    }
}

impl View {
    pub(super) fn same_turn(&mut self, cx: &mut Context<Self>) {
        let target = self
            .report
            .concurrent_fault(self.slot, self.anchor)
            .map(|(_, slot, lane)| (slot, lane))
            .or_else(|| self.peer().map(|(slot, lane, _)| (slot, lane)));
        if let Some((next, lane)) = target {
            self.slot = next;
            self.anchor = lane;
            cx.notify();
        }
    }
    pub(super) fn same_turn_button(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let target = self.report.concurrent_fault(self.slot, self.anchor)?;
        let (turn, _, lane) = target;
        Some(
            text(format!("Tab · Turn {turn} · {} ›", NAMES[lane]), AMBER)
                .id("same-turn")
                .cursor_pointer()
                .bg(rgb(PANEL))
                .px_2()
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if v.report.concurrent_fault(v.slot, v.anchor) == Some(target) {
                        v.same_turn(cx);
                    }
                }))
                .into_any_element(),
        )
    }
}

#[test]
fn same_turn_faults_are_neither_the_same_source_nor_an_adjacent_turn() {
    let mut r = super::tests::fixture();
    let t = 80;
    let hq = t - r.release_delay(2);
    let output = t - r.release_delay(5);
    r.publisher_finish_us.samples[hq] = PERIOD;
    r.grade.programme.offset_us[output] = None;
    r.proxy_finish_us.samples[output] = PERIOD;
    r.desk.finish_us.samples[t - 1] = PERIOD;
    assert_eq!(r.concurrent_fault(hq, 2), Some((t, output, 5)));
    assert_eq!(r.concurrent_fault(output, 5), Some((t, hq, 2)));
    assert_eq!(r.concurrent_fault(output, 0), None);
    assert_eq!(r.concurrent_fault(t, 0), None);
    r.release = true;
    assert_eq!(r.concurrent_fault(t, 2), Some((t, t, 5)));
    assert_eq!(r.concurrent_fault(t, 5), Some((t, t, 2)));
}
