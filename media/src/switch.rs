use crate::session::FPS;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
};

pub const DELAY: u64 = 10 * FPS as u64;
pub const ADDRESS: &str = "127.0.0.1:9812";

#[derive(Debug, Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
pub enum Camera {
    A,
    B,
}
pub const CAMERAS: [Camera; 2] = [Camera::A, Camera::B];

#[derive(Debug, Serialize, Deserialize)]
pub struct Edit {
    pub frame: u64,
    pub camera: Option<Camera>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Timeline {
    pub live: u64,
    pub program: Option<Camera>,
    pub cuts: BTreeMap<u64, Camera>,
    pub rejected: Option<u64>,
}
impl Timeline {
    pub fn output(&self) -> Option<u64> {
        self.live.checked_sub(DELAY)
    }
    pub fn source(&self, n: u64) -> Camera {
        self.cuts
            .range(..=n)
            .next_back()
            .map(|(_, c)| *c)
            .or(self.program)
            .unwrap_or(Camera::A)
    }
    // Only the engine advances time. Apply edits before committing this tick;
    // the previous tick's program and anything older are already immutable.
    pub fn advance(&mut self, live: u64, edits: impl Iterator<Item = Edit>) {
        for edit in edits {
            if self.output().is_some_and(|n| edit.frame <= n) || edit.frame > self.live {
                self.rejected = Some(edit.frame);
                continue;
            }
            self.rejected = None;
            if let Some(camera) = edit.camera {
                self.cuts.insert(edit.frame, camera);
            } else {
                self.cuts.remove(&edit.frame);
            }
        }
        self.live = live;
        if let Some(n) = self.output() {
            self.program = Some(self.source(n));
            self.cuts.retain(|f, _| *f > n);
        }
    }
}

// One state update followed by contiguous A/B JPEG pairs ending at live.
// The first update backfills the editable interval, including the program frame.
#[derive(Serialize, Deserialize)]
pub struct Update {
    pub timeline: Timeline,
    pub pairs: usize,
}
pub fn write_block(out: &mut impl Write, bytes: &[u8]) -> Result<()> {
    out.write_all(&u32::try_from(bytes.len())?.to_be_bytes())?;
    out.write_all(bytes)?;
    Ok(())
}
pub fn read_block(input: &mut impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut size = [0; 4];
    input.read_exact(&mut size)?;
    let len = u32::from_be_bytes(size) as usize;
    ensure!(len <= limit, "oversized frame");
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}
pub fn send_message(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    write_block(out, &serde_json::to_vec(value)?)
}
pub fn receive_message<T: serde::de::DeserializeOwned>(input: &mut impl Read) -> Result<T> {
    Ok(serde_json::from_slice(&read_block(input, 65536)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cuts_apply_on_the_exact_delayed_frame_and_expire() {
        let mut t = Timeline::default();
        let edit = |frame, camera| Edit { frame, camera };
        for n in 0..DELAY {
            t.advance(n, std::iter::empty())
        }
        assert_eq!(t.program, None);
        t.advance(
            DELAY,
            [edit(1, Some(Camera::B)), edit(2, Some(Camera::A))].into_iter(),
        );
        assert_eq!(t.program, Some(Camera::A));
        t.advance(DELAY + 1, [edit(2, None)].into_iter());
        assert_eq!(t.program, Some(Camera::B));
        t.advance(DELAY + 2, [edit(1, Some(Camera::A))].into_iter());
        assert_eq!(t.rejected, Some(1));
        assert_eq!(t.program, Some(Camera::B));
        assert!(t.cuts.is_empty());
    }
}
