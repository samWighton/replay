//! The selected archive is immutable. Frame stepping back through a play
//! should not need another SSH round trip for recently displayed pairs.
use super::{Displayed, Selection};
use std::collections::VecDeque;

const MAX_BYTES: usize = 24 * 1024 * 1024;
const MAX_PAIRS: usize = 12;

impl Displayed {
    pub(super) fn matches(&self, target: Selection) -> bool {
        self.selection.tick == target.tick
            && (self.selection.angles == target.angles
                || self.selection.angles == [target.angles[1], target.angles[0]])
    }

    pub(super) fn orient(&mut self, target: Selection) -> bool {
        if !self.matches(target) {
            return false;
        }
        if self.selection.angles != target.angles {
            self.selection = target;
            self.images.swap(0, 1);
        }
        true
    }

    fn bytes(&self) -> Option<usize> {
        self.images.iter().try_fold(0usize, |n, image| {
            n.checked_add(image.as_ref()?.as_bytes(0)?.len())
        })
    }
}

#[derive(Default)]
pub(super) struct History {
    pairs: VecDeque<Displayed>,
    bytes: usize,
}

impl History {
    pub fn keep(&mut self, pair: Displayed) {
        let Some(n) = pair.bytes().filter(|n| *n <= MAX_BYTES) else {
            return;
        };
        while self.pairs.len() >= MAX_PAIRS || self.bytes + n > MAX_BYTES {
            let old = self.pairs.pop_front().unwrap();
            self.bytes -= old.bytes().unwrap();
        }
        self.bytes += n;
        self.pairs.push_back(pair);
    }

    pub fn take(&mut self, target: Selection) -> Option<Displayed> {
        let i = self.pairs.iter().position(|pair| pair.matches(target))?;
        let mut pair = self.pairs.remove(i)?;
        self.bytes -= pair.bytes().unwrap();
        pair.orient(target);
        Some(pair)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::render_image;
    use image::{Rgba, RgbaImage};

    #[test]
    fn reverse_jog_preserves_angle_identity_and_skips_gaps() {
        let mut history = History::default();
        let mut target = Selection {
            tick: 0,
            angles: [0, 1],
        };
        for tick in 0..14 {
            let images = [1, 2].map(|v| {
                Some(render_image(RgbaImage::from_pixel(
                    16,
                    9,
                    Rgba([0, 0, v, 255]),
                )))
            });
            history.keep(Displayed {
                selection: Selection { tick, ..target },
                images,
            });
        }
        assert!(history.take(target).is_none());
        target.tick = 12;
        target.angles = [1, 2];
        assert!(history.take(target).is_none());
        target.angles = [1, 0];
        let mut pair = history.take(target).unwrap();
        assert_eq!(pair.images[0].as_ref().unwrap().as_bytes(0).unwrap()[0], 2);
        pair.images[1] = None;
        history.keep(pair);
        assert!(history.take(target).is_none());
        assert_eq!(history.bytes, 11 * 2 * 16 * 9 * 4);
    }
}
