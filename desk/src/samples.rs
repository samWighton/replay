//! Sparse local history of published camera pairs, independent of recorder retention.
use crate::{AMBER, Desk, MINT, MUTED, Snapshot};
use gpui::{Context, RenderImage, div, prelude::*, px, relative, rgb};
use replay_processing::v210::PROXY_BYTES;
use std::{collections::VecDeque, sync::Arc};

// Remote decoding supplies one fixed-size BGRA frame per proxy.
const MAX_PAIRS: usize = 50;
pub(crate) const MAX_MOMENTS: usize = 4;
const PER_MOMENT: usize = 2;
// One rolling history, one frozen selection and two pairs per reminder.
// Reviews share the pin; none of these images owns recorder storage.
const _: () =
    assert!((2 * MAX_PAIRS + MAX_MOMENTS * PER_MOMENT) * 2 * PROXY_BYTES <= 48 * 1024 * 1024);

struct Pair {
    tick: u64,
    images: [Arc<RenderImage>; 2],
}

impl Pair {
    fn published(s: &Snapshot, tick: u64) -> Option<Self> {
        let programme = s.programme_output.as_ref()?;
        let preview = s.preview_output.as_ref()?;
        let (p, pt) = programme.published_input()?;
        let (q, qt) = preview.published_input()?;
        if pt != tick || qt != tick {
            return None;
        }
        let a = programme.proxy.as_ref()?;
        let b = preview.proxy.as_ref()?;
        let images = match (p, q) {
            (0, 1) => [a.clone(), b.clone()],
            (1, 0) => [b.clone(), a.clone()],
            _ => return None,
        };
        Some(Self { tick, images })
    }
}

impl Snapshot {
    pub(super) fn matched_source_tick(&self) -> Option<u64> {
        let tick = self
            .inspection
            .tick
            .checked_sub(1)?
            .checked_sub(self.delay)?;
        Pair::published(self, tick).map(|pair| pair.tick)
    }
}

#[derive(Default)]
pub(crate) struct Samples {
    epoch: u64,
    inputs: [(String, String); 2],
    next: u64,
    edge: Option<u64>,
    pairs: VecDeque<Arc<Pair>>,
    pinned: Option<Pinned>,
    moments: Vec<Moment>,
    accepted: Option<[u64; 3]>,
}

struct Moment {
    tick: u64,
    pairs: VecDeque<Arc<Pair>>,
}

impl Moment {
    fn observe(&mut self, pair: &Arc<Pair>) {
        // Keep the last two observed pairs inside even the shortest
        // possible mark. Never fill a hole with a later picture.
        if self
            .tick
            .checked_sub(pair.tick)
            .is_none_or(|age| age >= crate::preview::LENGTHS[0].0)
        {
            return;
        }
        if self.pairs.back().is_some_and(|p| p.tick == pair.tick) {
            self.pairs.pop_back();
        }
        if self.pairs.len() == PER_MOMENT {
            self.pairs.pop_front();
        }
        self.pairs.push_back(pair.clone());
    }
}

struct Pinned {
    mark: [u64; 3],
    pairs: Vec<Arc<Pair>>,
}

impl Samples {
    pub(crate) fn observe(&mut self, s: Option<&Snapshot>) -> bool {
        let Some(s) = s else {
            *self = Self::default();
            return true;
        };
        let [Some(a), Some(b)] = &s.inputs else {
            *self = Self::default();
            return true;
        };
        let inputs = [a, b].map(|i| (i.source.clone(), i.flow.clone()));
        let next = s.inspection.tick;
        let edge = next.checked_sub(1).and_then(|t| t.checked_sub(s.delay));
        // Track continuity even across snapshots with missing or unusable pictures.
        let reset = self.epoch != s.inspection.epoch
            || self.inputs != inputs
            || next < self.next
            || edge < self.edge;
        if reset {
            self.pairs.clear();
            self.pinned = None;
            self.moments.clear();
            self.accepted = None;
        }
        self.epoch = s.inspection.epoch;
        self.inputs = inputs;
        self.next = next;
        self.edge = edge;

        let Some(pair) = edge.and_then(|tick| Pair::published(s, tick)) else {
            return reset;
        };
        if self.pairs.back().is_some_and(|last| last.tick == pair.tick) {
            self.pairs.pop_back();
        }
        if self.pairs.len() == MAX_PAIRS {
            self.pairs.pop_front();
        }
        let pair = Arc::new(pair);
        for moment in &mut self.moments {
            moment.observe(&pair);
        }
        // A repeated tick can deliver an image that was previously absent.
        // An already open comparison keeps its own original sample list.
        if let Some(pin) = &mut self.pinned
            && (pin.mark[0]..pin.mark[1]).contains(&pair.tick)
            && pin.pairs.len() < MAX_PAIRS
            && pin.pairs.last().is_none_or(|last| last.tick < pair.tick)
        {
            pin.pairs.push(pair.clone());
        }
        self.pairs.push_back(pair);
        reset
    }

    fn recent(&self, mark: [u64; 3]) -> impl Iterator<Item = &Arc<Pair>> {
        let [start, end, _] = mark;
        self.pairs
            .iter()
            .filter(move |pair| (start..end).contains(&pair.tick))
    }

    pub(crate) fn track_moments(&mut self, ticks: impl Iterator<Item = u64> + Clone) {
        self.moments.retain(|m| ticks.clone().any(|t| t == m.tick));
        for tick in ticks {
            if self.moments.len() == MAX_MOMENTS || self.moments.iter().any(|m| m.tick == tick) {
                continue;
            }
            let mut moment = Moment {
                tick,
                pairs: VecDeque::with_capacity(PER_MOMENT),
            };
            for pair in &self.pairs {
                moment.observe(pair);
            }
            self.moments.push(moment);
        }
    }

    pub(crate) fn moment_count(&self, tick: u64) -> usize {
        self.moments
            .iter()
            .find(|m| m.tick == tick)
            .map_or(0, |m| m.pairs.len())
    }

    pub(crate) fn accepted_moment(&mut self, mark: [u64; 3]) {
        self.accepted = Some(mark);
    }

    fn retained(&self, mark: [u64; 3]) -> Option<&Pinned> {
        self.pinned.as_ref().filter(|p| p.mark == mark)
    }

    pub(crate) fn has_selection(&self, mark: [u64; 3], trim: Option<[u64; 2]>) -> bool {
        let [a, b] = trim.unwrap_or([mark[0], mark[1]]);
        self.retained(mark)
            .is_some_and(|p| p.pairs.iter().any(|pair| (a..b).contains(&pair.tick)))
    }

    pub(crate) fn sample_count(&self, mark: [u64; 3]) -> usize {
        self.retained(mark)
            .map_or_else(|| self.recent(mark).count(), |p| p.pairs.len())
    }

    pub(crate) fn comparison_hint(&self, mark: [u64; 3]) -> String {
        let n = self.sample_count(mark);
        if n == 0 {
            "No pairs for this mark".into()
        } else {
            format!("J · Compare · {n}/{} mark frames", mark[1] - mark[0])
        }
    }

    /// Only an exact, locally selected and still confirmed hold retains
    /// its samples. Never extend their lifetime via a newer overlapping mark.
    pub(crate) fn retain_mark(&mut self, mark: Option<[u64; 3]>) {
        let accepted = self.accepted.take();
        if self.pinned.as_ref().map(|p| p.mark) != mark {
            self.pinned = mark.map(|mark| {
                let mut pairs: Vec<_> = self.recent(mark).cloned().collect();
                if accepted == Some(mark)
                    && let Some(m) = self
                        .moments
                        .iter()
                        .find(|m| m.tick.checked_add(1) == Some(mark[1]))
                {
                    for pair in &m.pairs {
                        if pairs.len() < MAX_PAIRS
                            && (mark[0]..mark[1]).contains(&pair.tick)
                            && let Err(i) = pairs.binary_search_by_key(&pair.tick, |p| p.tick)
                        {
                            pairs.insert(i, pair.clone());
                        }
                    }
                }
                Pinned { mark, pairs }
            });
        }
    }

    pub(crate) fn review(&self, mark: [u64; 3]) -> Option<Review> {
        let pairs = self
            .retained(mark)
            .map_or_else(|| self.recent(mark).cloned().collect(), |p| p.pairs.clone());
        let [start, end, _] = mark;
        Some(Review {
            mark,
            parked: None,
            range: [start, end],
            initial: [start, end],
            undo: Vec::new(),
            redo: Vec::new(),
            displayed: None,
            held_jog: None,
            returns: false,
            warning: None,
            index: pairs.len().checked_sub(1)?,
            pairs,
        })
    }
}

pub(crate) struct Review {
    pub(crate) mark: [u64; 3],
    parked: Option<u64>,
    range: [u64; 2],
    initial: [u64; 2],
    undo: Vec<[u64; 2]>,
    redo: Vec<[u64; 2]>,
    displayed: Option<u64>,
    held_jog: Option<bool>,
    returns: bool,
    warning: Option<&'static str>,
    pairs: Vec<Arc<Pair>>,
    index: usize,
}

// Offsets are source frames, not indices in the sparse sample list.
struct Coverage {
    frames: u64,
    count: usize,
    edges: Option<[u64; 2]>,
    longest_gap: u64,
}

impl Coverage {
    fn view(&self, review: &Review, ticket: Option<u64>, cx: &Context<Desk>) -> gpui::Div {
        let [start, end] = review.range;
        let mark = review.mark;
        let [origin, limit] = review.axis();
        let width = |frames: u64| relative(frames as f32 / (limit - origin) as f32);
        let mut strip = div()
            .relative()
            .w_full()
            .h(px(20.))
            .bg(rgb(0x161f28))
            .child(
                div()
                    .absolute()
                    .left(width(start - origin))
                    .w(width(end - start))
                    .h_full()
                    .bg(rgb(0x354451)),
            );
        for pair in &review.pairs {
            let tick = pair.tick;
            let offset = tick - origin;
            let active = tick == review.tick();
            let selected = (start..end).contains(&tick);
            strip = strip.child(
                div()
                    .id(("sample", offset as usize))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0xffffff)))
                    .on_click(cx.listener(move |desk, _, _, cx| {
                        desk.inspect_pair(ticket, mark, [start, end], tick, cx);
                    }))
                    .absolute()
                    .left(width(offset))
                    .w(width(1))
                    .h_full()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .w_full()
                            .h(px(if active || selected { 16. } else { 8. }))
                            .bg(rgb(if active {
                                AMBER
                            } else if selected {
                                MINT
                            } else {
                                MUTED
                            })),
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(strip)
            .child(self.summary(review, ticket, cx))
    }

    fn summary(&self, review: &Review, ticket: Option<u64>, cx: &Context<Desk>) -> gpui::Div {
        let mark = review.mark;
        let [start, end] = review.range;
        let mut evidence = format!("Desk samples: {} / {}", self.count, self.frames);
        if self.longest_gap > 0 {
            evidence.push_str(&format!(
                "   ·   Longest gap {}",
                crate::operator::seconds(self.longest_gap)
            ));
        }
        let mut summary = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .text_sm()
            .text_color(rgb(MUTED))
            .child(evidence);
        if let Some(edges) = self.edges {
            for (last, distance) in [false, true].into_iter().zip(edges) {
                if distance == 0 {
                    continue;
                }
                let (key, label, tick) = if last {
                    (
                        "end",
                        format!(
                            "End · Last {} before Out ›",
                            crate::operator::seconds(distance)
                        ),
                        end - 1 - distance,
                    )
                } else {
                    (
                        "home",
                        format!(
                            "Home · First {} after In ›",
                            crate::operator::seconds(distance)
                        ),
                        start + distance,
                    )
                };
                summary = summary.child(
                    div()
                        .id(key)
                        .cursor_pointer()
                        .text_color(rgb(AMBER))
                        .hover(|el| el.bg(rgb(0x25435b)))
                        .child(label)
                        .on_click(cx.listener(move |desk, _, _, cx| {
                            desk.inspect_pair(ticket, mark, [start, end], tick, cx);
                        })),
                );
            }
        }
        summary
    }
}

impl Review {
    // Keep every sample in the same place while trimming. A parked
    // comparison contains only the already booked range.
    fn axis(&self) -> [u64; 2] {
        if self.parked.is_some() {
            self.range
        } else {
            [self.mark[0], self.mark[1]]
        }
    }

    pub(crate) fn current(&self, c: &crate::preview::Controls, s: &Snapshot) -> bool {
        match self.parked {
            Some(id) => c.parked_review(s) == Some((self.mark, id)),
            None => c.review_mark(s) == Some(self.mark),
        }
    }

    fn standby(mut self, id: u64, trim: Option<[u64; 2]>) -> Option<Self> {
        self.parked = Some(id);
        if let Some([a, b]) = trim {
            self.range = [a, b];
            self.initial = self.range;
            self.pairs.retain(|p| (a..b).contains(&p.tick));
            self.index = self.pairs.len().checked_sub(1)?;
        }
        Some(self)
    }

    fn coverage(&self) -> Coverage {
        let [start, end] = self.range;
        let frames = end - start;
        let mut count = 0;
        let mut first = None;
        let mut next = 0;
        let mut longest_gap = 0;
        for pair in &self.pairs {
            if (start..end).contains(&pair.tick) {
                let offset = pair.tick - start;
                longest_gap = longest_gap.max(offset - next);
                first.get_or_insert(offset);
                count += 1;
                next = offset + 1;
            }
        }
        Coverage {
            frames,
            count,
            // Out is inclusive, and next is one past the last sample.
            edges: first.map(|offset| [offset, frames - next]),
            longest_gap: longest_gap.max(frames - next),
        }
    }

    pub(crate) fn selection(&self) -> [u64; 2] {
        self.range
    }

    pub(crate) fn can_cue(&self) -> bool {
        !self.returns
            && self.parked.is_none()
            && self.warning.is_none()
            && self.displayed == Some(self.tick())
            && (self.range[0]..self.range[1]).contains(&self.tick())
    }

    pub(crate) fn present(&mut self) {
        self.displayed = (!self.returns).then(|| self.tick());
    }

    fn toggle_returns(&mut self) {
        self.returns = !self.returns;
        self.hide();
    }

    pub(crate) fn hide(&mut self) {
        self.held_jog = None;
        // The held samples must actually be drawn again before A/B,
        // even if the operator never moved the cursor.
        self.displayed = None;
    }

    fn switch_view(&self, ticket: Option<u64>, cx: &Context<Desk>) -> gpui::Stateful<gpui::Div> {
        let returns = self.returns;
        let mark = self.mark;
        div()
            .id(if returns {
                "resume-mark"
            } else {
                "check-returns"
            })
            .text_sm()
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .bg(rgb(0x1b2937))
            .hover(|el| el.bg(rgb(0x26444b)))
            .child(if returns {
                "L · Resume review"
            } else {
                "L · View returns"
            })
            .on_click(cx.listener(move |desk, event: &gpui::ClickEvent, _, cx| {
                if event.click_count() == 1
                    && desk.role == crate::Role::Replay
                    && ticket.is_some()
                    && ticket == desk.controls.as_ref().map(|c| c.interaction)
                    && desk
                        .reviewing
                        .as_ref()
                        .is_some_and(|r| r.mark == mark && r.returns == returns)
                {
                    desk.sample_key("l", cx);
                }
            }))
    }

    fn returns_view(
        &self,
        s: &Snapshot,
        ticket: Option<u64>,
        layout: crate::operator::Layout,
        cx: &Context<Desk>,
    ) -> gpui::Div {
        let [start, end] = self.range;
        div()
            .flex()
            .flex_col()
            .h_full()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x_2()
                    .child(div().text_color(rgb(AMBER)).child("RETURNS · Read only"))
                    .child(format!(
                        "Review paused at {} · Range {}",
                        self.tick(),
                        crate::operator::pictures(start, end)
                    ))
                    .child(self.switch_view(ticket, cx)),
            )
            .child(
                div()
                    .min_h(px(0.))
                    .flex_1()
                    .child(s.operator(false, Some(self.mark), layout)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child(if self.range != self.initial {
                        "Esc · Discard trim and exit review"
                    } else {
                        "Esc · Exit review"
                    }),
            )
    }

    // History belongs to this open comparison only. Never roll back
    // a recorder action or move the picture under the operator.
    fn restore(&mut self, undo: bool) {
        let (from, to) = if undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        if let Some(saved) = from.pop() {
            to.push(self.range);
            self.range = saved;
            self.warning = None;
        }
    }

    // O names the final included frame; transport always uses [in,out).
    fn edit(&mut self, key: &str) {
        if self.parked.is_some() {
            return;
        }
        if matches!(key, "z" | "y") {
            return self.restore(key == "z");
        }
        let old = self.range;
        self.warning = None;
        if key == "r" {
            self.range = [self.mark[0], self.mark[1]];
        } else if let Some(tick) = self.displayed.filter(|t| *t == self.tick()) {
            match key {
                "i" if tick < self.range[1] => self.range[0] = tick,
                "o" if tick >= self.range[0] => self.range[1] = tick + 1,
                _ => self.warning = Some("In must not follow Out · correct the trim or R to reset"),
            }
        } else {
            self.warning = Some("Picture changed · set In or Out again, or R to reset");
        }
        if old != self.range {
            if self.undo.len() == 64 {
                self.undo.remove(0);
            }
            self.undo.push(old);
            self.redo.clear();
        }
    }
    pub(crate) fn view(
        &self,
        s: &Snapshot,
        controls: Option<&crate::preview::Controls>,
        layout: crate::operator::Layout,
        cx: &Context<Desk>,
    ) -> gpui::Div {
        if self.returns {
            return self.returns_view(s, controls.map(|c| c.interaction), layout, cx);
        }
        let [start, end] = self.range;
        let until = crate::operator::seconds(self.mark[2].saturating_sub(s.inspection.tick));
        let (selection, evidence) = match (self.parked, &s.preview_cue) {
            (Some(id), Some(cue)) => (
                format!("Cue {id} · {} · Read only", cue.label(s)),
                format!(
                    "{}   ·   Mark protection ends in {until}",
                    cue.roll_window(s).0
                ),
            ),
            _ => {
                let cue = controls
                    .map(|c| c.review_label(self.selection()))
                    .unwrap_or_else(|| "Cue unavailable".into());
                (
                    format!(
                        "{cue}   ·   In {start}   ·   Out {}   ·   {} source",
                        end - 1,
                        crate::operator::seconds(end - start)
                    ),
                    format!("Matched samples only. Protection ends in {until}."),
                )
            }
        };
        let ticket = controls.map(|c| c.interaction);
        let exit = cx.listener(move |desk, _: &gpui::ClickEvent, _, cx| {
            if desk.role == crate::Role::Replay
                && ticket == desk.controls.as_ref().map(|c| c.interaction)
            {
                desk.close_review(cx);
            }
        });
        let coverage = self.coverage();
        let cursor = (start..end)
            .contains(&self.tick())
            .then(|| self.tick() - start);
        let trimmed = self.range != self.initial;
        let back = if trimmed {
            "Esc · Discard changes and return"
        } else {
            "Esc · Back to returns"
        };
        let mut pair = div().flex().gap_3();
        for ((name, key), image) in [("A", "a"), ("B", "b")].into_iter().zip(self.images()) {
            let cue = controls
                .filter(|_| self.can_cue())
                .and_then(|c| c.review_cue(key, s.inspection.epoch, self, cx));
            pair = pair.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .min_h(px(32.))
                            .child(format!("Camera {name}   ·   Source tick {}", self.tick()))
                            .children(cue),
                    )
                    .child(
                        gpui::img(image.clone())
                            .w_full()
                            .h(px(layout.review))
                            .object_fit(gpui::ObjectFit::Contain),
                    ),
            );
        }
        let (programme, alert) = s.programme_output.as_ref().map_or_else(
            || ("No publication report".to_owned(), true),
            |report| {
                let (label, warn) = report.director_label();
                match report.recent_substitution() {
                    Some(recent) => (format!("{label} · {recent}"), true),
                    None => (label, warn),
                }
            },
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_x_2()
                    .child(div().text_color(rgb(AMBER)).child(format!(
                        "MARK REVIEW   ·   Sample {} of {}   ·   Not live",
                        self.index() + 1,
                        self.len()
                    )))
                    .child(self.switch_view(ticket, cx))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(if alert { AMBER } else { MUTED }))
                            .child(format!("Replay Programme · {programme}")),
                    ),
            )
            .child(pair)
            .child(
                div()
                    .text_color(rgb(if cursor.is_none() || self.warning.is_some() {
                        AMBER
                    } else {
                        MINT
                    }))
                    .child(selection),
            )
            .child(coverage.view(self, ticket, cx))
            .child(self.trim_tools(ticket, s.cue_range, cx))
            .when_some(self.warning.or_else(|| self.outside_hint()), |row, msg| {
                row.child(div().text_color(rgb(AMBER)).child(msg))
            })
            .child(div().text_sm().text_color(rgb(MUTED)).child(evidence))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .id("exit-review")
                            .cursor_pointer()
                            .text_color(rgb(if trimmed { AMBER } else { MUTED }))
                            .child(back)
                            .on_click(exit),
                    )
                    .when(trimmed, |v| {
                        v.child(
                            div()
                                .text_sm()
                                .text_color(rgb(MUTED))
                                .child("Local trim · Shared mark unchanged"),
                        )
                    }),
            )
    }

    fn outside_hint(&self) -> Option<&'static str> {
        if self.tick() < self.range[0] {
            Some("Before In · Home to return to selection or I to extend it")
        } else if self.tick() >= self.range[1] {
            Some("After Out · End to return to selection or O to extend it")
        } else {
            None
        }
    }

    fn neighbour(&self, forward: bool) -> Option<usize> {
        let index = if forward {
            self.index + 1
        } else {
            self.index.checked_sub(1)?
        };
        (index < self.len()).then_some(index)
    }

    // Jogging may cross a trim boundary. Show the actual source-time
    // jump so a sparse sample is never mistaken for the adjacent frame.
    fn jog(
        &self,
        forward: bool,
        ticket: Option<u64>,
        cx: &Context<Desk>,
    ) -> gpui::Stateful<gpui::Div> {
        let key = if forward { "right" } else { "left" };
        let tick = self.tick();
        let mark = self.mark;
        let target = self.neighbour(forward).map(|i| self.pairs[i].tick);
        let label = match (forward, target) {
            (true, Some(t)) => format!("+{} ms →", (t - tick) * 20),
            (false, Some(t)) => format!("← −{} ms", (tick - t) * 20),
            (true, None) => "Last sample".into(),
            (false, None) => "First sample".into(),
        };
        div()
            .id(key)
            .min_w(px(108.))
            .text_center()
            .px_2()
            .py_1()
            .rounded_md()
            .text_color(rgb(if target.is_some() { MINT } else { MUTED }))
            .child(label)
            .when(target.is_some(), |el| {
                el.cursor_pointer()
                    .bg(rgb(0x1b2937))
                    .hover(|el| el.bg(rgb(0x26444b)))
                    .on_click(cx.listener(move |desk, _, _, cx| {
                        if desk.role == crate::Role::Replay
                            && ticket.is_some()
                            && ticket == desk.controls.as_ref().map(|c| c.interaction)
                            && desk.remote.as_ref().is_some_and(|p| !p.stale())
                            && desk.reviewing.as_ref().is_some_and(|r| {
                                r.mark == mark && r.tick() == tick && r.displayed == Some(tick)
                            })
                        {
                            desk.sample_key(key, cx);
                        }
                    }))
            })
    }

    fn trim_tools(&self, ticket: Option<u64>, enabled: bool, cx: &Context<Desk>) -> gpui::Div {
        let row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(self.jog(false, ticket, cx))
            .child(self.jog(true, ticket, cx));
        if self.parked.is_some() {
            return row.child("·   Return to live controls to roll or cancel");
        }
        if !enabled {
            return row;
        }
        let tick = self.tick();
        let mark = self.mark;
        row.children(
            [
                ("i", "I · Set In", true),
                ("o", "O · Set Out", true),
                (
                    "r",
                    "R · Reset",
                    self.range != [self.mark[0], self.mark[1]] || self.warning.is_some(),
                ),
                ("z", "Z · Undo", !self.undo.is_empty()),
                ("y", "Y · Redo", !self.redo.is_empty()),
            ]
            .into_iter()
            .filter(|(key, _, _)| {
                !matches!(*key, "z" | "y") || !self.undo.is_empty() || !self.redo.is_empty()
            })
            .map(|(key, label, active)| {
                if !active {
                    return div()
                        .id(label)
                        .px_2()
                        .py_1()
                        .text_color(rgb(MUTED))
                        .child(label);
                }
                div()
                    .id(label)
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgb(0x1b2937))
                    .hover(|el| el.bg(rgb(0x26444b)))
                    .child(label)
                    .on_click(cx.listener(move |desk, event: &gpui::ClickEvent, _, cx| {
                        if event.click_count() == 1
                            && desk.role == crate::Role::Replay
                            && ticket.is_some()
                            && ticket == desk.controls.as_ref().map(|c| c.interaction)
                            && desk.reviewing.as_ref().is_some_and(|r| {
                                r.parked.is_none() && r.mark == mark && r.tick() == tick
                            })
                            && !desk
                                .remote
                                .as_ref()
                                .is_some_and(crate::remote::Progress::stale)
                        {
                            desk.sample_key(key, cx);
                        }
                    }))
            }),
        )
    }
    pub(crate) fn tick(&self) -> u64 {
        self.pairs[self.index].tick
    }

    pub(crate) fn images(&self) -> &[Arc<RenderImage>; 2] {
        &self.pairs[self.index].images
    }

    // Never round a gap to a neighbouring frame. The same parent
    // samples are available to pointers and keys for extending a trim.
    fn sample_index(&self, tick: u64) -> Option<usize> {
        self.pairs.binary_search_by_key(&tick, |p| p.tick).ok()
    }

    fn edge(&self, last: bool) -> Option<u64> {
        let [start, end] = self.range;
        let mut ticks = self
            .pairs
            .iter()
            .map(|p| p.tick)
            .filter(|tick| (start..end).contains(tick));
        if last {
            ticks.next_back()
        } else {
            ticks.next()
        }
    }

    fn move_to(&mut self, tick: u64, cx: &mut Context<Desk>) {
        self.held_jog = None;
        if let Some(index) = self.sample_index(tick)
            && index != self.index
        {
            for image in self.images() {
                cx.drop_image(image.clone(), None);
            }
            self.index = index;
            cx.notify();
        }
    }

    pub(crate) fn step(&mut self, forward: bool) -> bool {
        let Some(index) = self.neighbour(forward) else {
            return false;
        };
        self.index = index;
        true
    }

    // Only continue a key press that started on these held pictures.
    // Don't outrun drawing or carry the cursor outside the trim on repeat.
    fn repeat_allowed(&self, forward: bool) -> bool {
        self.held_jog == Some(forward)
            && self.displayed == Some(self.tick())
            && !self.returns
            && self
                .neighbour(forward)
                .is_some_and(|i| (self.range[0]..self.range[1]).contains(&self.pairs[i].tick))
    }

    pub(crate) fn len(&self) -> usize {
        self.pairs.len()
    }

    pub(crate) fn index(&self) -> usize {
        self.index
    }
}

impl Desk {
    fn inspect_pair(
        &mut self,
        ticket: Option<u64>,
        mark: [u64; 3],
        range: [u64; 2],
        tick: u64,
        cx: &mut Context<Self>,
    ) {
        if self.role == crate::Role::Replay
            && ticket.is_some()
            && ticket == self.controls.as_ref().map(|c| c.interaction)
            && self.remote.as_ref().is_some_and(|p| !p.stale())
            && let Some(review) = &mut self.reviewing
            && !review.returns
            && review.mark == mark
            && review.range == range
        {
            review.move_to(tick, cx);
        }
    }

    pub(crate) fn close_review(&mut self, cx: &mut Context<Self>) {
        if let Some(review) = self.reviewing.take() {
            if let Some(c) = &mut self.controls {
                c.close_menu();
            }
            for image in review.images() {
                cx.drop_image(image.clone(), None);
            }
            cx.notify();
        }
    }

    pub(crate) fn jog_key(&mut self, forward: bool, repeat: bool, cx: &mut Context<Self>) {
        if let Some(review) = &mut self.reviewing
            && !review.returns
            && (!repeat || review.repeat_allowed(forward))
            && self.remote.as_ref().is_some_and(|p| !p.stale())
        {
            review.held_jog = Some(forward);
            self.jog_sample(forward, cx);
        }
    }

    fn jog_sample(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(review) = &mut self.reviewing else {
            return;
        };
        let previous = review.images().clone();
        if review.step(forward) {
            for image in previous {
                cx.drop_image(image, None);
            }
            cx.notify();
        }
    }

    pub(crate) fn sample_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if let Some(review) = &mut self.reviewing {
            review.held_jog = None;
            match key {
                "escape" | "j" => self.close_review(cx),
                "l" if self.remote.as_ref().is_some_and(|p| !p.stale()) => {
                    if let (Some(c), Ok(s)) = (&mut self.controls, &self.state)
                        && review.current(c, s)
                    {
                        c.close_menu();
                        review.toggle_returns();
                        cx.notify();
                    }
                }
                _ if review.returns => {}
                "i" | "o" | "r" | "z" | "y"
                    if review.parked.is_none()
                        && self.state.as_ref().is_ok_and(|s| s.cue_range) =>
                {
                    review.edit(key);
                    if let Some(c) = &mut self.controls {
                        c.close_menu();
                    }
                    cx.notify();
                }
                "home" | "end" => {
                    if let Some(tick) = review.edge(key == "end") {
                        review.move_to(tick, cx);
                    }
                }
                "left" | "right" => self.jog_sample(key == "right", cx),
                "a" | "b" if review.can_cue() => return false,
                _ => {}
            }
            return true;
        }
        if key != "j"
            || self
                .remote
                .as_ref()
                .is_none_or(crate::remote::Progress::stale)
        {
            return false;
        }
        let (Some(c), Ok(s)) = (&mut self.controls, &self.state) else {
            return false;
        };
        if let Some((mark, id)) = c.displayed_park(s) {
            self.reviewing = self
                .samples
                .review(mark)
                .and_then(|r| r.standby(id, c.trim(s)));
            if self.reviewing.is_some() {
                c.close_menu();
                cx.notify();
            }
            return true;
        }
        let Some(mark) = c.displayed_mark(s) else {
            return false;
        };
        self.reviewing = self.samples.review(mark);
        if let Some(review) = &mut self.reviewing
            && let Some(trim) = c.trim(s)
        {
            review.initial = trim;
            review.range = trim;
            if let Some(index) = review
                .pairs
                .iter()
                .rposition(|p| (trim[0]..trim[1]).contains(&p.tick))
            {
                review.index = index;
            }
        }
        if self.reviewing.is_none() {
            c.no_samples();
        } else {
            c.begin_review(mark);
            self.samples.retain_mark(Some(mark));
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(camera: usize, tick: u64, source: u64) -> crate::output::Report {
        let mut report: crate::output::Report = serde_json::from_value(json!({
            "latest": {"kind":"present", "camera":camera, "source":source,
                       "tick":tick, "late":false},
            "misses":0, "consecutive_misses":0, "late":0
        }))
        .unwrap();
        report.proxy = Some(crate::compare::image_from_bgra(vec![0; PROXY_BYTES]).unwrap());
        report
    }

    fn snapshot(edge: u64) -> Snapshot {
        let input = |name| {
            json!({
                "source":name, "flow":name,
                "pressure":{"empty":0, "held_only":0, "demanded_only":0, "held_and_demanded":0,
                            "io_only":0, "additional_frames":0, "reading":0, "ready":0,
                            "retired":0, "failed":0}
            })
        };
        let mut s: Snapshot = serde_json::from_value(json!({
            "inspection":{"epoch":1, "tick":edge + 4}, "delay":3,
            "inputs":[input("A"), input("B")],
            "misses":0, "capture_gaps":0, "late_outputs":0, "dropped":0
        }))
        .unwrap();
        s.programme_output = Some(report(1, edge + 3, edge));
        s.preview_output = Some(report(0, edge + 3, edge));
        s
    }

    #[test]
    fn queued_moment_keeps_only_recent_matched_pairs_until_exact_confirmation() {
        let mut s = Samples::default();
        s.observe(Some(&snapshot(0)));
        s.track_moments([15, 25, 35, 45].into_iter());
        for tick in 1..120 {
            let mut state = snapshot(tick);
            if tick == 15 {
                state.preview_output = None;
            }
            s.observe(Some(&state));
        }
        for end in [15, 25, 35, 45] {
            assert_eq!(s.moment_count(end), 2);
            assert!(s.review([end - 9, end + 1, 1000]).is_none());
        }
        let mark = [6, 16, 1000];
        s.accepted_moment(mark);
        s.retain_mark(Some(mark));
        s.track_moments([25, 35, 45].into_iter());
        let review = s.review(mark).unwrap();
        assert_eq!(
            review.pairs.iter().map(|p| p.tick).collect::<Vec<_>>(),
            [13, 14]
        );
        assert_eq!(s.moment_count(15), 0);
        s.accepted_moment([16, 26, 1000]);
        s.retain_mark(Some([16, 26, 1001]));
        assert!(s.review([16, 26, 1001]).is_none());
        s.retain_mark(Some([16, 26, 1000]));
        assert!(s.review([16, 26, 1000]).is_none());
        s.observe(None);
        assert_eq!(s.moment_count(45), 0);
    }

    #[test]
    fn reminder_pairs_do_not_cross_a_flow_change_or_clock_rewind() {
        for rewind in [false, true] {
            let mut s = Samples::default();
            s.observe(Some(&snapshot(8)));
            s.track_moments([10].into_iter());
            assert_eq!(s.moment_count(10), 1);
            s.accepted_moment([1, 11, 1000]);
            let mut next = snapshot(if rewind { 7 } else { 9 });
            if !rewind {
                next.inputs[1].as_mut().unwrap().flow = "replacement".into();
            }
            next.preview_output = None;
            assert!(s.observe(Some(&next)));
            s.retain_mark(Some([1, 11, 1000]));
            assert_eq!(s.moment_count(10), 0);
            assert!(s.review([1, 11, 1000]).is_none());
        }
    }

    #[test]
    fn pasting_after_feed_reuses_pairs_without_duplicates_or_future_frames() {
        let mut s = Samples::default();
        for tick in 0..25 {
            s.observe(Some(&snapshot(tick)));
        }
        s.track_moments([10].into_iter());
        assert_eq!(s.moment_count(10), 2);
        let mark = [1, 11, 200];
        s.accepted_moment(mark);
        s.retain_mark(Some(mark));
        let review = s.review(mark).unwrap();
        assert_eq!(review.pairs.len(), 10);
        assert_eq!(review.pairs.last().unwrap().tick, 10);
    }

    #[test]
    fn standby_browses_only_the_parked_range_and_cannot_edit_or_recue() {
        let mut samples = Samples::default();
        for tick in [10, 12, 16, 18, 19] {
            samples.observe(Some(&snapshot(tick)));
        }
        let mark = [10, 20, 3030];
        samples.retain_mark(Some(mark));
        let trim = Some([12, 18]);
        assert!(samples.has_selection(mark, trim));
        let mut standby = samples.review(mark).unwrap().standby(7, trim).unwrap();
        assert_eq!((standby.tick(), standby.len()), (16, 2));
        assert_eq!(standby.axis(), [12, 18]);
        assert_eq!(standby.sample_index(10), None);
        assert!(standby.step(false));
        assert!(!standby.step(false));
        assert_eq!(standby.tick(), 12);
        standby.present();
        for key in ["o", "r", "i"] {
            standby.edit(key);
            assert!(!standby.can_cue());
            assert_eq!(standby.selection(), [12, 18]);
        }
        let absent = Some([13, 16]);
        assert!(!samples.has_selection(mark, absent));
        assert!(samples.review(mark).unwrap().standby(8, absent).is_none());
        assert_eq!(samples.review(mark).unwrap().len(), 5);
    }

    #[test]
    fn coverage_tracks_source_spacing_and_unsampled_edges_through_trims() {
        let mut samples = Samples::default();
        for tick in [14, 15, 18] {
            samples.observe(Some(&snapshot(tick)));
        }
        let mut review = samples.review([10, 25, 50]).unwrap();
        let full = review.coverage();
        assert_eq!(full.count, 3);
        assert_eq!(
            (review.edge(false), review.edge(true)),
            (Some(14), Some(18))
        );
        assert_eq!(review.sample_index(17), None);
        assert_eq!(review.sample_index(18), Some(2));
        assert_eq!(full.longest_gap, 6);
        assert_eq!(full.edges, Some([4, 6]));
        assert_eq!(crate::operator::seconds(full.frames), "0.30 s");

        review.present();
        review.edit("o");
        assert_eq!(review.coverage().longest_gap, 4);
        assert_eq!(review.coverage().edges, Some([4, 0]));
        review.step(false);
        review.present();
        review.edit("i");
        let trimmed = review.coverage();
        assert_eq!(trimmed.count, 2);
        assert_eq!(review.axis(), [10, 25]);
        assert_eq!(review.sample_index(14), Some(0));
        assert_eq!(review.sample_index(17), None);
        assert_eq!(review.edge(false), Some(15));
        assert_eq!((trimmed.frames, trimmed.longest_gap), (4, 2));
        assert_eq!(trimmed.edges, Some([0, 0]));

        review.edit("o");
        let single = review.coverage();
        assert_eq!((single.frames, single.longest_gap), (1, 0));
        assert_eq!((single.count, single.edges), (1, Some([0, 0])));
        assert_eq!(review.edge(true), Some(15));
        review.edit("r");
        assert_eq!(review.coverage().edges, full.edges);
        review.edit("i");
        assert_eq!(review.coverage().edges, Some([0, 6]));
    }

    #[test]
    fn repeat_jog_waits_for_display_stops_at_trim_and_expires_on_role_change() {
        let mut s = Samples::default();
        for i in [2, 4, 7, 9] {
            s.observe(Some(&snapshot(i)));
        }
        let mut r = s.review([1, 10, 40]).unwrap();
        r.range = [4, 10];
        r.present();
        r.held_jog = Some(false);
        assert!(r.step(false));
        assert!(!r.repeat_allowed(false));
        r.present();
        assert!(r.repeat_allowed(false));
        assert!(!r.repeat_allowed(true));
        assert!(r.step(false));
        r.present();
        assert!(!r.repeat_allowed(false));
        assert!(r.step(false));
        assert_eq!(r.tick(), 2);
        r.held_jog = Some(true);
        r.present();
        assert!(r.repeat_allowed(true));
        r.hide();
        r.present();
        assert!(!r.repeat_allowed(true));
    }

    #[test]
    fn checking_returns_preserves_trim_and_history_but_never_cues_an_unseen_sample() {
        let mut s = Samples::default();
        for i in [3, 7] {
            s.observe(Some(&snapshot(i)));
        }
        let mut r = s.review([1, 10, 40]).unwrap();
        r.present();
        r.edit("i");
        assert!(r.can_cue());
        r.toggle_returns();
        r.present();
        assert!(!r.can_cue());
        r.toggle_returns();
        assert!(!r.can_cue());
        r.present();
        assert!(r.can_cue());
        assert_eq!(r.selection(), [7, 10]);
        r.hide();
        assert!(!r.can_cue());
        r.present();
        assert!(r.can_cue());
        assert_eq!(r.selection(), [7, 10]);
        r.edit("z");
        assert_eq!(r.selection(), [1, 10]);
        assert_eq!(r.tick(), 7);
    }

    #[test]
    fn jogging_beyond_the_trim_requires_a_displayed_return_or_extension_before_cue() {
        let mut s = Samples::default();
        for tick in [2, 5, 9] {
            s.observe(Some(&snapshot(tick)));
        }
        let mut r = s.review([1, 10, 40]).unwrap();
        assert!(r.step(false));
        r.present();
        r.edit("i");
        r.edit("o");
        assert!(r.can_cue());
        for forward in [true, false] {
            assert!(r.step(forward));
            r.present();
            assert!(!r.can_cue());
            assert!(r.outside_hint().is_some());
            assert!(r.step(!forward));
            assert!(!r.can_cue());
            r.present();
            assert!(r.can_cue());
        }
        r.step(false);
        r.present();
        r.edit("i");
        assert_eq!(r.selection(), [2, 6]);
        assert!(r.can_cue());
    }

    #[test]
    fn undo_restores_the_trim_not_the_picture_or_the_shared_mark() {
        let mut samples = Samples::default();
        for tick in [2, 5, 7] {
            samples.observe(Some(&snapshot(tick)));
        }
        let mut r = samples.review([1, 10, 40]).unwrap();
        r.present();
        r.edit("i");
        r.step(false);
        r.present();
        r.edit("z");
        assert_eq!(r.selection(), [1, 10]);
        assert!(r.can_cue());
        r.edit("y");
        assert_eq!(r.selection(), [7, 10]);
        assert_eq!(r.tick(), 5);
        assert!(!r.can_cue());
        r.edit("r");
        r.edit("z");
        assert_eq!(r.selection(), [7, 10]);
        r.edit("o"); // invalid Out must not erase the redo
        r.edit("y");
        assert_eq!(r.selection(), [1, 10]);
        r.edit("z");
        r.edit("i");
        r.edit("y"); // new branch
        assert_eq!(r.selection(), [5, 10]);
        assert_eq!(r.mark, [1, 10, 40]);
    }

    #[test]
    fn in_and_out_use_only_displayed_samples_and_leave_parent_intact() {
        let mut samples = Samples::default();
        for tick in [2, 5, 7] {
            samples.observe(Some(&snapshot(tick)));
        }
        let mut review = samples.review([1, 10, 40]).unwrap();
        review.present();
        review.edit("o");
        assert_eq!(review.selection(), [1, 8]);
        review.step(false);
        review.edit("i");
        assert_eq!(review.selection(), [1, 8]);
        assert!(!review.can_cue());
        review.present();
        assert!(!review.can_cue());
        review.edit("i");
        assert!(review.can_cue());
        assert_eq!(review.selection(), [5, 8]);
        review.step(false);
        review.present();
        review.edit("o");
        assert_eq!(review.selection(), [5, 8]);
        assert!(!review.can_cue());
        review.step(true);
        assert!(!review.can_cue());
        review.edit("r");
        assert!(!review.can_cue());
        review.present();
        assert!(review.can_cue());
        assert_eq!(review.selection(), [1, 10]);
        assert_eq!(review.mark, [1, 10, 40]);
    }

    #[test]
    fn sparse_selection_is_frozen_in_camera_order_and_steps_without_wrapping() {
        let mut samples = Samples::default();
        let s = snapshot(8);
        for tick in [2, 4, 4] {
            samples.observe(Some(&snapshot(tick)));
        }
        samples.observe(Some(&s));
        samples.observe(Some(&snapshot(9)));
        assert!(samples.review([5, 8, 20]).is_none());
        let mut r = samples.review([4, 9, 20]).unwrap();
        samples.observe(None);
        assert_eq!(r.mark, [4, 9, 20]);
        assert_eq!((r.len(), r.index(), r.tick()), (2, 1, 8));
        for (image, bus) in r
            .images()
            .iter()
            .zip([s.preview_output, s.programme_output])
        {
            assert!(Arc::ptr_eq(image, &bus.unwrap().proxy.unwrap()));
        }
        assert!(!r.step(true));
        assert!(r.step(false));
        assert_eq!((r.index(), r.tick()), (0, 4));
        assert!(!r.step(false));
        assert!(r.step(true));
        assert_eq!(r.tick(), 8);
    }

    #[test]
    fn never_combines_partial_snapshots_or_accepts_non_feed_pairs() {
        let mut samples = Samples::default();
        let mut s = snapshot(5);
        s.preview_output.as_mut().unwrap().proxy = None;
        samples.observe(Some(&s));
        s.preview_output = Some(report(0, 8, 5));
        s.programme_output.as_mut().unwrap().proxy = None;
        samples.observe(Some(&s));
        for (camera, p, q) in [(0, 5, 5), (1, 4, 5), (1, 5, 4), (1, 4, 4)] {
            s.programme_output = Some(report(camera, 8, p));
            s.preview_output = Some(report(0, 8, q));
            samples.observe(Some(&s));
        }
        assert!(samples.review([0, 9, 20]).is_none());
        let mut early = snapshot(0);
        early.delay = 4;
        samples.observe(Some(&early));
        assert!(samples.review([0, 1, 20]).is_none());
    }

    #[test]
    fn repeated_tick_can_complete_a_pin_without_changing_the_open_review() {
        let mut samples = Samples::default();
        let mark = [5, 7, 100];
        samples.observe(Some(&snapshot(5)));
        let mut missing = snapshot(6);
        missing.preview_output.as_mut().unwrap().proxy = None;
        samples.observe(Some(&missing));
        samples.retain_mark(Some(mark));
        let open = samples.review(mark).unwrap();
        samples.observe(Some(&snapshot(6)));
        samples.observe(Some(&snapshot(6)));
        assert_eq!(open.coverage().edges, Some([0, 1]));
        let updated = samples.review(mark).unwrap();
        assert_eq!(updated.coverage().edges, Some([0, 0]));
        assert_eq!(updated.len(), 2);
    }

    #[test]
    fn confirmed_samples_survive_history_turnover_only_for_the_exact_pin() {
        let mut samples = Samples::default();
        for tick in [1, 4, 7] {
            samples.observe(Some(&snapshot(tick)));
        }
        let mark = [1, 8, 3000];
        samples.retain_mark(Some(mark));
        let mut draft = samples.review(mark).unwrap();
        draft.step(false);
        draft.present();
        draft.edit("o");
        assert_eq!(draft.selection(), [1, 5]);
        drop(draft);
        for tick in 8..60 {
            samples.observe(Some(&snapshot(tick)));
            samples.retain_mark(Some(mark));
        }
        let reopened = samples.review(mark).unwrap();
        assert_eq!(
            samples.comparison_hint(mark),
            "J · Compare · 3/7 mark frames"
        );
        assert_eq!(reopened.selection(), [1, 8]);
        assert!(reopened.pairs.iter().map(|p| p.tick).eq([1, 4, 7]));
        assert_eq!(samples.review([10, 60, 4000]).unwrap().len(), MAX_PAIRS);
        assert!(samples.review([1, 8, 3001]).is_none());
        samples.retain_mark(None);
        assert!(samples.review(mark).is_none());
        assert_eq!(samples.comparison_hint(mark), "No pairs for this mark");
    }

    #[test]
    fn discontinuities_clear_history_even_without_a_new_pair() {
        for change in 0..6 {
            let mut samples = Samples::default();
            samples.observe(Some(&snapshot(5)));
            samples.retain_mark(Some([5, 6, 20]));
            let mut s = snapshot(6);
            s.preview_output = None;
            match change {
                0 => s.inspection.epoch += 1,
                1 => s.inputs[0].as_mut().unwrap().flow.push('2'),
                2 => s.inputs[1].as_mut().unwrap().source.push('2'),
                3 => s.inspection.tick -= 2,
                4 => s.delay += 2,
                _ => {}
            }
            samples.observe((change != 5).then_some(&s));
            assert!(samples.review([5, 6, 20]).is_none());
        }
    }

    #[test]
    fn evicts_oldest_pair_at_capacity() {
        let mut samples = Samples::default();
        for tick in 0..=50 {
            samples.observe(Some(&snapshot(tick)));
        }
        assert!(samples.review([0, 1, 60]).is_none());
        let r = samples.review([0, 51, 60]).unwrap();
        assert_eq!((r.len(), r.tick()), (50, 50));
    }
}
