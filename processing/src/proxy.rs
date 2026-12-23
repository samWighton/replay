//! Bounded framing shared by the headless bridge and the native desk.
//! One reply per request. Empty image slots explicitly mean unavailable.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

pub const MAX_REPORT: usize = 8192;
pub const MAX_JPEG: usize = 256 * 1024;
pub const MAX_REQUEST: usize = 512;
const MAGIC: &[u8; 4] = b"RPL1";

/// An immutable set of frame-aligned 50 Hz proxy sequences. `end` is
/// exclusive. This is editorial review, independent of any playout bus.
#[derive(Debug, Serialize, Deserialize)]
pub struct Review {
    pub id: String,
    pub title: String,
    pub first: u64,
    pub end: u64,
    pub angles: Vec<String>,
    #[serde(default)]
    pub markers: Vec<(u64, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub tick: u64,
    pub angles: [usize; 2],
}

impl Review {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= MAX_REPORT, "review manifest too large");
        let r: Self = serde_json::from_slice(bytes)?;
        let token = |s: &str| {
            (1..=64).contains(&s.len())
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        };
        let label = |s: &str| (1..=120).contains(&s.len()) && !s.chars().any(char::is_control);
        ensure!(
            token(&r.id) && label(&r.title) && r.first < r.end && (2..=8).contains(&r.angles.len()),
            "invalid review manifest"
        );
        for (i, angle) in r.angles.iter().enumerate() {
            ensure!(
                token(angle) && !r.angles[..i].contains(angle),
                "invalid or repeated review angle"
            );
        }
        ensure!(
            r.markers.len() <= 16
                && r.markers
                    .iter()
                    .all(|(n, s)| (r.first..r.end).contains(n) && label(s)),
            "invalid review markers"
        );
        Ok(r)
    }
    pub fn validate(&self, s: Selection) -> Result<()> {
        let [a, b] = s.angles;
        ensure!(
            (self.first..self.end).contains(&s.tick)
                && a != b
                && a < self.angles.len()
                && b < self.angles.len(),
            "invalid review selection"
        );
        Ok(())
    }
}

#[derive(Default)]
pub struct Packet {
    pub report: Vec<u8>,
    pub images: [Vec<u8>; 2],
}

impl Packet {
    /// Reply bytes before transport framing, encryption or compression.
    pub fn encoded_len(&self) -> usize {
        MAGIC.len()
            + 3 * size_of::<u32>()
            + self.report.len()
            + self.images.iter().map(Vec::len).sum::<usize>()
    }

    pub fn write(&self, mut out: impl Write) -> Result<()> {
        ensure!(
            (1..=MAX_REPORT).contains(&self.report.len())
                && self.images.iter().all(|i| i.len() <= MAX_JPEG),
            "invalid bridge payload"
        );
        out.write_all(MAGIC)?;
        for field in [&self.report, &self.images[0], &self.images[1]] {
            out.write_all(&u32::try_from(field.len())?.to_be_bytes())?;
            out.write_all(field)?;
        }
        out.flush()?;
        Ok(())
    }

    pub fn read(mut input: impl Read) -> Result<Self> {
        let mut word = [0; 4];
        input
            .read_exact(&mut word)
            .context("reading bridge header")?;
        ensure!(&word == MAGIC, "unexpected bridge version");
        let mut field = |max| -> Result<Vec<u8>> {
            input
                .read_exact(&mut word)
                .context("reading field length")?;
            let len = usize::try_from(u32::from_be_bytes(word))?;
            ensure!(len <= max, "oversized bridge field");
            let mut bytes = vec![0; len];
            input
                .read_exact(&mut bytes)
                .with_context(|| format!("reading {len}-byte payload"))?;
            Ok(bytes)
        };
        let report = field(MAX_REPORT).context("bridge report")?;
        ensure!(!report.is_empty(), "missing bridge reply");
        Ok(Self {
            report,
            images: [
                field(MAX_JPEG).context("first image slot")?,
                field(MAX_JPEG).context("second image slot")?,
            ],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stream_boundaries_are_unambiguous_and_truncation_is_fatal() -> Result<()> {
        let packet = Packet {
            report: b"monitor".to_vec(),
            images: [vec![0, 10, 255], vec![1, 2]],
        };
        let mut wire = vec![];
        packet.write(&mut wire)?;
        assert_eq!(packet.encoded_len(), wire.len());
        for i in 0..wire.len() {
            let error = Packet::read(&wire[..i]).err().expect("truncated packet");
            let slot = match i {
                0..4 => "reading bridge header",
                4..15 => "bridge report",
                15..22 => "first image slot",
                _ => "second image slot",
            };
            assert_eq!(error.to_string(), slot);
        }
        packet.write(&mut wire)?;
        let mut input = wire.as_slice();
        for _ in 0..2 {
            assert_eq!(Packet::read(&mut input)?.images, packet.images);
        }
        assert!(input.is_empty());
        wire[4..8].fill(255);
        assert!(Packet::read(&wire[..]).is_err());
        Ok(())
    }
}
