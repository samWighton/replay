//! A portable editorial decision, never a command to the recorder.
use super::{Remote, Review, Selection, decode};
use anyhow::{Context, Result, ensure};
use image::RgbaImage;

#[derive(Clone, Copy)]
pub(super) enum Mark {
    In,
    Switch,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cut {
    pub first: u64,
    pub switch: u64,
    pub last: u64,
    angles: [usize; 2],
}

/// The current decision stays in Viewer. History contains only the
/// neighbouring decisions; jogging and bookmarks never enter this stack.
#[derive(Default)]
pub(super) struct Edits {
    past: std::collections::VecDeque<Cut>,
    future: Vec<Cut>,
}

impl Edits {
    pub fn commit(&mut self, current: &mut Cut, next: Cut) {
        if *current == next {
            return;
        }
        if self.past.len() == 64 {
            self.past.pop_front();
        }
        self.past.push_back(std::mem::replace(current, next));
        self.future.clear();
    }

    pub fn restore(&mut self, current: &mut Cut, redo: bool) -> &'static str {
        if redo {
            let Some(next) = self.future.pop() else {
                return "No cut changes to redo";
            };
            self.past.push_back(std::mem::replace(current, next));
            "Redid cut change"
        } else {
            let Some(previous) = self.past.pop_back() else {
                return "No cut changes to undo";
            };
            self.future.push(std::mem::replace(current, previous));
            "Undid cut change"
        }
    }
}

impl Cut {
    pub fn new(r: &Review, s: Selection) -> Self {
        Self {
            first: r.first,
            switch: s.tick.max(r.first + 1).min(r.end - 1),
            last: r.end - 1,
            angles: s.angles,
        }
    }
    pub fn at(self, tick: u64) -> Selection {
        Selection {
            tick,
            angles: self.angles,
        }
    }
    pub fn mark(&mut self, mark: Mark, s: Selection) -> Result<()> {
        let mut next = *self;
        match mark {
            Mark::In => next.first = s.tick,
            Mark::Switch => {
                next.switch = s.tick;
                next.angles = s.angles;
            }
            Mark::Out => next.last = s.tick,
        }
        ensure!(
            next.first < next.switch && next.switch <= next.last,
            "In must precede the cut; Out includes the last frame"
        );
        *self = next;
        Ok(())
    }
    pub fn summary(self, r: &Review) -> String {
        let [a, b] = self.angles;
        let n = self.last - self.first + 1;
        format!(
            "{}   {}–{}    →    {}   {}–{}      ·      {n} frames   /   {}.{:02} s      ·      C saves both angles",
            r.angles[a],
            self.first,
            self.switch - 1,
            r.angles[b],
            self.switch,
            self.last,
            n / 50,
            (n % 50) * 2
        )
    }
    pub fn code(self, r: &Review) -> String {
        let [a, b] = self.angles;
        format!(
            "DMF1:{}:{}:{}:{}:{}:{}",
            r.id, self.first, self.switch, self.last, r.angles[a], r.angles[b]
        )
    }
    pub fn parse(text: &str, r: &Review) -> Result<Self> {
        ensure!(text.len() <= 512, "Invalid cut code");
        let words: Vec<_> = text.trim().split(':').collect();
        let ["DMF1", id, start, cut, out, a, b] = words.as_slice() else {
            anyhow::bail!("Expected a DMF1 cut code")
        };
        ensure!(r.id == *id, "Cut belongs to another archive");
        let index = |name: &str| {
            r.angles
                .iter()
                .position(|s| s == name)
                .context("Unknown cut angle")
        };
        let edit = Self {
            first: start.parse()?,
            switch: cut.parse()?,
            last: out.parse()?,
            angles: [index(a)?, index(b)?],
        };
        r.validate(edit.at(edit.first))?;
        r.validate(edit.at(edit.last))?;
        ensure!(
            edit.first < edit.switch && edit.switch <= edit.last,
            "Invalid cut range"
        );
        Ok(edit)
    }
    pub fn boundaries(self) -> [(u64, usize); 4] {
        let [a, b] = self.angles;
        [
            (self.first, a),
            (self.switch - 1, a),
            (self.switch, b),
            (self.last, b),
        ]
    }

    /// The four visible boundaries share one bounded review transaction.
    /// Decode only the camera actually used on each side of the switch.
    pub fn pictures(self, remote: &Remote, r: &Review) -> Result<Vec<Option<RgbaImage>>> {
        let [a, b] = self.angles;
        let points = self.boundaries();
        let mut requests = Vec::with_capacity(4);
        for (tick, _) in points {
            r.validate(self.at(tick))?;
            requests.push(format!("pair {} {tick} {a} {b}", r.id));
        }
        remote
            .review_batch(&requests)?
            .into_iter()
            .zip(points)
            .map(|(mut packet, (tick, camera))| {
                ensure!(
                    serde_json::from_slice::<Selection>(&packet.report)? == self.at(tick),
                    "wrong cut boundary at {tick}"
                );
                let bytes = std::mem::take(&mut packet.images[usize::from(camera == b)]);
                Ok(decode(bytes)?.map(|source| {
                    image::imageops::resize(
                        &source,
                        640,
                        360,
                        image::imageops::FilterType::Triangle,
                    )
                }))
            })
            .collect()
    }

    pub fn storyboard(self, remote: &Remote, r: &Review) -> Result<()> {
        let mut sheet = RgbaImage::new(1280, 720);
        for (i, image) in self.pictures(remote, r)?.into_iter().enumerate() {
            let (tick, camera) = self.boundaries()[i];
            let tile =
                image.with_context(|| format!("Missing {} at tick {tick}", r.angles[camera]))?;
            image::imageops::replace(
                &mut sheet,
                &tile,
                if i % 2 == 0 { 0 } else { 640 },
                if i < 2 { 0 } else { 360 },
            );
        }
        eprintln!("{}", self.summary(r));
        sheet.write_with_encoder(image::codecs::png::PngEncoder::new(
            std::io::stdout().lock(),
        ))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn undo_restores_camera_order_and_redo_survives_noop_until_a_new_edit() {
        let mut edits = Edits::default();
        let initial = Cut {
            first: 0,
            switch: 1,
            last: 100,
            angles: [0, 1],
        };
        let mut current = initial;
        for switch in 2..=70 {
            edits.commit(&mut current, Cut { switch, ..initial });
        }
        for _ in 0..70 {
            edits.restore(&mut current, false);
        }
        assert_eq!(current.switch, 6);
        let same = current;
        edits.commit(&mut current, same);
        edits.restore(&mut current, true);
        assert_eq!(current.switch, 7);
        let alternate = Cut {
            angles: [2, 0],
            first: 4,
            last: 8,
            ..current
        };
        edits.commit(&mut current, alternate);
        edits.restore(&mut current, true);
        assert_eq!(current, alternate);
        edits.restore(&mut current, false);
        assert_eq!(
            current,
            Cut {
                switch: 7,
                ..initial
            }
        );
        edits.restore(&mut current, true);
        assert_eq!(current, alternate);
    }
    #[test]
    fn cut_code_tracks_named_angles_and_inclusive_last_frame() -> Result<()> {
        let mut r=Review::parse(br#"{"id":"test","title":"Example","first":10,"end":41,"angles":["wide","tight","high"]}"#)?;
        let mut c = Cut::new(
            &r,
            Selection {
                tick: 10,
                angles: [0, 1],
            },
        );
        c.mark(
            Mark::Switch,
            Selection {
                tick: 20,
                angles: [2, 1],
            },
        )?;
        c.mark(Mark::Out, c.at(20))?;
        let code = c.code(&r);
        assert!(c.mark(Mark::In, c.at(20)).is_err());
        assert_eq!(code, "DMF1:test:10:20:20:high:tight");
        assert_eq!(Cut::parse(&code, &r)?, c);
        assert_eq!(c.boundaries(), [(10, 2), (19, 2), (20, 1), (20, 1)]);
        r.angles.swap(2, 0);
        assert_eq!(Cut::parse(&code, &r)?.angles, [0, 1]);
        for bad in [
            "DMF1:test:10:20:41:high:tight",
            "DMF1:test:10:10:20:high:tight",
            "DMF1:test:10:20:21:high:high",
            "DMF1:old:10:20:21:high:tight",
        ] {
            assert!(Cut::parse(bad, &r).is_err());
        }
        Ok(())
    }
}
