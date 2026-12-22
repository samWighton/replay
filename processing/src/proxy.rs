//! Bounded framing shared by the headless bridge and the native desk.
//! One reply per request. Empty image slots explicitly mean unavailable.
use anyhow::{Result, ensure};
use std::io::{Read, Write};

pub const MAX_REPORT: usize = 8192;
pub const MAX_JPEG: usize = 256 * 1024;
pub const MAX_REQUEST: usize = 512;
const MAGIC: &[u8; 4] = b"RPL1";

#[derive(Default)]
pub struct Packet {
    pub report: Vec<u8>,
    pub images: [Vec<u8>; 2],
}

impl Packet {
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
        input.read_exact(&mut word)?;
        ensure!(&word == MAGIC, "unexpected bridge version");
        let mut field = |max| -> Result<Vec<u8>> {
            input.read_exact(&mut word)?;
            let len = usize::try_from(u32::from_be_bytes(word))?;
            ensure!(len <= max, "oversized bridge field");
            let mut bytes = vec![0; len];
            input.read_exact(&mut bytes)?;
            Ok(bytes)
        };
        let report = field(MAX_REPORT)?;
        ensure!(!report.is_empty(), "missing bridge reply");
        Ok(Self {
            report,
            images: [field(MAX_JPEG)?, field(MAX_JPEG)?],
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
        for i in 0..wire.len() {
            assert!(Packet::read(&wire[..i]).is_err());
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
