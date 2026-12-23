//! Preflight access only. Publisher, look verifier and independent
//! Programme monitor each open their own source. No I/O during play.
use super::{BYTES, CAMERAS, Camera, Mode};
use anyhow::{Context, Result, ensure};
use replay_processing::v210::ROW_BYTES;
use std::{fs::File, os::unix::fs::FileExt};

pub(super) struct FixtureReader {
    source: Source,
    count: usize,
}

enum Source {
    File(File),
    Pattern(Vec<u8>),
}

impl Mode<'_> {
    pub(super) fn bank_count(self) -> usize {
        match self {
            Self::Clips(_) | Self::PairedClips(_) => 8,
            Self::Shared => 2,
            Self::Independent | Self::Hq => 1,
        }
    }

    pub(super) fn fixture_reader(self, id: usize) -> Result<FixtureReader> {
        ensure!(id < CAMERAS, "invalid fixture camera");
        let count = self.bank_count();
        let source = if let Self::Clips(dir) | Self::PairedClips(dir) = self {
            let label = char::from(b'A' + u8::try_from(id)?);
            let path = dir.join(format!("{label}.v210"));
            let file = File::open(&path)
                .with_context(|| format!("open motion fixture {}", path.display()))?;
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.len() == (count * BYTES) as u64,
                "expected {count} v210 frames on {label}"
            );
            Source::File(file)
        } else {
            Source::Pattern(Camera::pattern(id))
        };
        Ok(FixtureReader { source, count })
    }
}

impl FixtureReader {
    fn read(&self, bank: usize, offset: usize, dst: &mut [u8]) -> Result<()> {
        ensure!(
            bank < self.count && offset <= BYTES && dst.len() <= BYTES - offset,
            "fixture range outside picture"
        );
        match &self.source {
            Source::File(file) => file.read_exact_at(dst, (bank * BYTES + offset) as u64)?,
            Source::Pattern(frame) => dst.copy_from_slice(&frame[offset..offset + dst.len()]),
        }
        Ok(())
    }

    pub(super) fn picture(&self, bank: usize, dst: &mut [u8]) -> Result<()> {
        ensure!(dst.len() == BYTES, "wrong fixture destination size");
        self.read(bank, 0, dst)
    }

    pub(super) fn edges(&self) -> Result<Vec<[Vec<u8>; 2]>> {
        (0..self.count)
            .map(|bank| {
                let mut pair = std::array::from_fn(|_| vec![0; ROW_BYTES]);
                self.read(bank, 0, &mut pair[0])?;
                self.read(bank, BYTES - ROW_BYTES, &mut pair[1])?;
                Ok(pair)
            })
            .collect()
    }
}

#[test]
fn sparse_preflight_reads_match_full_frames_in_any_order() {
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    let path = dir.path().join("H.v210");
    let file = File::create(&path).unwrap();
    let mode = Mode::Clips(dir.path());
    let banks = mode.bank_count();
    assert!(mode.fixture_reader(7).is_err());
    file.set_len((banks * BYTES) as u64).unwrap();
    for i in 0..banks {
        let start = (i * BYTES) as u64;
        file.write_all_at(&[u8::try_from(i).unwrap()], start)
            .unwrap();
        file.write_all_at(&[u8::try_from(i + 10).unwrap()], start + BYTES as u64 - 1)
            .unwrap();
    }
    let reader = mode.fixture_reader(7).unwrap();
    let edges = reader.edges().unwrap();
    let mut frame = vec![0; BYTES];
    for i in (0..banks).rev() {
        reader.picture(i, &mut frame).unwrap();
        assert_eq!(usize::from(frame[0]), i);
        assert_eq!(usize::from(frame[BYTES - 1]), i + 10);
        assert_eq!(edges[i][0], frame[..ROW_BYTES]);
        assert_eq!(edges[i][1], frame[BYTES - ROW_BYTES..]);
    }
    assert!(reader.picture(banks, &mut frame).is_err());
    assert!(reader.picture(0, &mut frame[1..]).is_err());
    file.set_len(1).unwrap();
    assert!(reader.edges().is_err());
}
