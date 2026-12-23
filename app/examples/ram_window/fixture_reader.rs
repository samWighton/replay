//! Preflight access only. Publisher, look verifier and independent
//! Programme monitor each open their own source. No I/O during play.
use super::{BYTES, CAMERAS, Camera, Mode, rows};
use anyhow::{Context, Result, ensure};
use replay_processing::v210::ROW_BYTES;
use std::{fs::File, os::unix::fs::FileExt};

pub(super) struct FixtureReader {
    source: Source,
    count: usize,
    bytes: usize,
}

enum Source {
    File(File),
    Pattern(Vec<u8>),
}

impl Mode<'_> {
    pub(super) fn picture_bytes(self) -> usize {
        if matches!(self, Self::Rows(_)) {
            rows::BYTES
        } else {
            BYTES
        }
    }
    pub(super) fn bank_count(self) -> usize {
        match self {
            Self::Clips(_) | Self::PairedClips(_) => 8,
            Self::Rows(_) => rows::FRAMES,
            Self::Shared => 2,
            Self::Independent | Self::Hq => 1,
        }
    }

    pub(super) fn fixture_reader(self, id: usize) -> Result<FixtureReader> {
        ensure!(id < CAMERAS, "invalid fixture camera");
        let count = self.bank_count();
        let bytes = self.picture_bytes();
        let source = if let Self::Clips(dir) | Self::PairedClips(dir) | Self::Rows(dir) = self {
            let label = char::from(b'A' + u8::try_from(id)?);
            let extension = if matches!(self, Self::Rows(_)) {
                "rows"
            } else {
                "v210"
            };
            let path = dir.join(format!("{label}.{extension}"));
            let file = File::open(&path)
                .with_context(|| format!("open motion fixture {}", path.display()))?;
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.len() == (count * bytes) as u64,
                "expected {count} pictures of {bytes} bytes on {label}"
            );
            Source::File(file)
        } else {
            Source::Pattern(Camera::pattern(id))
        };
        Ok(FixtureReader {
            source,
            count,
            bytes,
        })
    }
}

impl FixtureReader {
    fn read(&self, bank: usize, offset: usize, dst: &mut [u8]) -> Result<()> {
        ensure!(
            bank < self.count && offset <= self.bytes && dst.len() <= self.bytes - offset,
            "fixture range outside picture"
        );
        match &self.source {
            Source::File(file) => file.read_exact_at(dst, (bank * self.bytes + offset) as u64)?,
            Source::Pattern(frame) => dst.copy_from_slice(&frame[offset..offset + dst.len()]),
        }
        Ok(())
    }

    pub(super) fn picture(&self, bank: usize, dst: &mut [u8]) -> Result<()> {
        ensure!(dst.len() == self.bytes, "wrong fixture destination size");
        self.read(bank, 0, dst)
    }

    pub(super) fn edges(&self) -> Result<Vec<[Vec<u8>; 2]>> {
        (0..self.count)
            .map(|bank| {
                let mut pair = std::array::from_fn(|_| vec![0; ROW_BYTES]);
                self.read(bank, 0, &mut pair[0])?;
                self.read(bank, self.bytes - ROW_BYTES, &mut pair[1])?;
                Ok(pair)
            })
            .collect()
    }
}

#[test]
fn row_fixtures_seek_the_last_line_of_each_compact_picture() {
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    let path = dir.path().join("A.rows");
    let file = File::create(&path).unwrap();
    let mode = Mode::Rows(dir.path());
    let len = (rows::FRAMES * rows::BYTES) as u64;
    file.set_len(len + 1).unwrap();
    assert!(mode.fixture_reader(0).is_err());
    file.set_len(len).unwrap();
    file.write_all_at(&[13, 17], rows::BYTES as u64 - 1)
        .unwrap();
    file.write_all_at(&[42], len - 1).unwrap();
    let reader = mode.fixture_reader(0).unwrap();
    let edges = reader.edges().unwrap();
    assert_eq!(edges.len(), 50);
    assert_eq!(edges[0][1][ROW_BYTES - 1], 13);
    assert_eq!(edges[1][0][0], 17);
    assert_eq!(edges[49][1][ROW_BYTES - 1], 42);
    let mut picture = vec![0; rows::BYTES];
    reader.picture(49, &mut picture).unwrap();
    assert_eq!(picture[rows::BYTES - 1], 42);
    assert!(reader.picture(50, &mut picture).is_err());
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
