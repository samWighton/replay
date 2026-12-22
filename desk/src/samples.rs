//! Sparse local history of published camera pairs, independent of recorder retention.
use crate::{AMBER, Desk, MINT, MUTED, Snapshot};
use gpui::{Context, RenderImage, div, prelude::*, px, rgb};
use replay_processing::v210::PROXY_BYTES;
use std::{collections::VecDeque, sync::Arc};

// Remote decoding supplies one fixed-size BGRA frame per proxy.
const MAX_PAIRS: usize = 50;
const _: () = assert!(MAX_PAIRS * 2 * PROXY_BYTES <= 24 * 1024 * 1024);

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

#[derive(Default)]
pub(crate) struct Samples {
    epoch: u64,
    inputs: [(String, String); 2],
    next: u64,
    edge: Option<u64>,
    pairs: VecDeque<Arc<Pair>>,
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
        self.pairs.push_back(Arc::new(pair));
        reset
    }

    pub(crate) fn review(&self, mark: [u64; 3]) -> Option<Review> {
        let [start, end, _] = mark;
        let pairs: Vec<_> = self
            .pairs
            .iter()
            .filter(|pair| (start..end).contains(&pair.tick))
            .cloned()
            .collect();
        Some(Review {
            mark,
            index: pairs.len().checked_sub(1)?,
            pairs,
        })
    }
}

pub(crate) struct Review {
    pub(crate) mark: [u64; 3],
    pairs: Vec<Arc<Pair>>,
    index: usize,
}

impl Review {
    pub(crate) fn view(&self, s: &Snapshot, cx: &Context<Desk>) -> gpui::Div {
        let [start, end, until] = self.mark;
        let mut pair = div().flex().gap_3();
        for (name, image) in ["A", "B"].into_iter().zip(self.images()) {
            pair = pair.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(format!("Camera {name}   ·   Source tick {}", self.tick()))
                    .child(
                        gpui::img(image.clone())
                            .w_full()
                            .h(px(280.))
                            .object_fit(gpui::ObjectFit::Contain),
                    ),
            );
        }
        div().flex().flex_col().gap_3()
            .child(div().text_color(rgb(AMBER)).child(format!("MARK REVIEW   ·   Sample {} of {}   ·   Not live",self.index()+1,self.len())))
            .child(pair)
            .child(div().text_color(rgb(MINT)).child(format!("← / →   Browse samples     ·     A / B   Cue full mark [{start}, {end})     ·     Esc   Back")))
            .child(div().text_sm().text_color(rgb(MUTED)).child(format!("Only matched pictures received on this desk. Browsing does not trim the mark. Protection ends in {}.",crate::operator::seconds(until.saturating_sub(s.inspection.tick)))))
            .child(div().id("exit-review").cursor_pointer().child("Back to returns").on_click(cx.listener(|desk,_,_,cx|desk.close_review(cx))))
    }
    pub(crate) fn tick(&self) -> u64 {
        self.pairs[self.index].tick
    }

    pub(crate) fn images(&self) -> &[Arc<RenderImage>; 2] {
        &self.pairs[self.index].images
    }

    pub(crate) fn step(&mut self, forward: bool) -> bool {
        if forward && self.index + 1 < self.len() {
            self.index += 1;
        } else if !forward && self.index > 0 {
            self.index -= 1;
        } else {
            return false;
        }
        true
    }

    pub(crate) fn len(&self) -> usize {
        self.pairs.len()
    }

    pub(crate) fn index(&self) -> usize {
        self.index
    }
}

impl Desk {
    pub(crate) fn close_review(&mut self, cx: &mut Context<Self>) {
        if let Some(review) = self.reviewing.take() {
            for image in review.images() {
                cx.drop_image(image.clone(), None);
            }
            cx.notify();
        }
    }

    pub(crate) fn sample_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if let Some(review) = &mut self.reviewing {
            match key {
                "escape" | "j" => self.close_review(cx),
                "left" | "right" => {
                    let previous = review.images().clone();
                    if review.step(key == "right") {
                        for image in previous {
                            cx.drop_image(image, None);
                        }
                        cx.notify();
                    }
                }
                "a" | "b" => return false,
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
        let Some(mark) = c.review_mark(s).filter(|_| c.can_review()) else {
            return false;
        };
        self.reviewing = self.samples.review(mark);
        if self.reviewing.is_none() {
            c.no_samples();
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
    fn discontinuities_clear_history_even_without_a_new_pair() {
        for change in 0..6 {
            let mut samples = Samples::default();
            samples.observe(Some(&snapshot(5)));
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
