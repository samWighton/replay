//! One writer per storage root. Saved recordings consume capacity, but only
//! the switcher's private rolling directory is eligible for reclamation.
use crate::BYTES;
use anyhow::{Context, Result, ensure};
use replay_media::{
    session::FPS,
    switch::{DELAY, read_block, write_block},
};
use rustix::fs::fstatvfs;
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};

const GB: u64 = 1_000_000_000;
const LIMIT: u64 = 20 * GB;
const FREE: u64 = 20 * GB;
const HIGH: u64 = 19 * GB;
const LOW: u64 = 17 * GB;
const CHUNK: u64 = 25;
const KEEP: u64 = 15 * FPS as u64 / CHUNK;
const MAX_GROUPS: u64 = 30 * 60 * FPS as u64 / CHUNK;
const _: () = assert!(KEEP * CHUNK > DELAY);
const ROLLING: &str = ".replay-rolling-v1";
const TRACKS: [&str; 4] = ["A/archive", "A/proxy", "B/archive", "B/proxy"];

fn usage(dir: &Path, block: u64) -> io::Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let bytes = if meta.is_dir() {
            usage(&entry.path(), block)?
        } else {
            charge(meta.len(), block)
        };
        total = total.saturating_add(bytes);
    }
    Ok(total)
}

fn charge(len: u64, block: u64) -> u64 {
    len.div_ceil(block).saturating_mul(block)
}

// Never follow symlinks or recursively delete a user-supplied storage root.
// A crash can leave a partly written group, so sweep individual owned files.
fn clean(dir: &Path) -> io::Result<()> {
    if !dir.try_exists()? {
        return Ok(());
    }
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("expected a real rolling directory"));
    }
    for cam in ["A", "B"] {
        let folder = dir.join(cam);
        if !folder.try_exists()? {
            continue;
        }
        if !folder.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("expected a real camera directory"));
        }
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let owned = name
                .strip_prefix("archive-")
                .or_else(|| name.strip_prefix("proxy-"))
                .and_then(|s| s.strip_suffix(".bin"))
                .is_some_and(|s| s.len() >= 8 && s.bytes().all(|b| b.is_ascii_digit()));
            if owned && entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
        fs::remove_dir(folder)?;
    }
    fs::remove_dir(dir)
}

pub struct Budget {
    root: File,
    block: u64,
    used: u64,
    limit: u64,
    reserve: u64,
}
impl Budget {
    pub fn open(path: &Path) -> Result<Self> {
        fs::create_dir_all(path)?;
        let root = File::open(path)?;
        root.try_lock()
            .context("storage root is already in use or cannot be locked")?;
        clean(&path.join(ROLLING)).context("clean abandoned rolling chunks")?;
        let block = fstatvfs(&root)?.f_frsize.max(1);
        let used = usage(path, block)?;
        Ok(Self {
            root,
            block,
            used,
            limit: LIMIT,
            reserve: FREE,
        })
    }
    fn fits(&self, bytes: u64) -> io::Result<bool> {
        let fs = fstatvfs(&self.root)?;
        let available = fs.f_bavail.saturating_mul(fs.f_frsize);
        Ok(self.used.saturating_add(bytes) <= self.limit
            && available >= self.reserve.saturating_add(bytes))
    }

    /// Saved objects are not rolling. Charge the entire temporary file before
    /// writing it, and credit the old manifest only after atomic replacement.
    pub fn put(&mut self, path: &Path, body: &[u8]) -> io::Result<()> {
        let bytes = charge(body.len() as u64, self.block);
        if !self.fits(bytes)? {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "recording limit or filesystem reserve reached",
            ));
        }
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(body)?;
        if path.ends_with("manifest") {
            let old = match fs::metadata(path) {
                Ok(m) => charge(m.len(), self.block),
                Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
                Err(e) => return Err(e),
            };
            temp.persist(path)?;
            self.used = self.used.saturating_sub(old);
        } else {
            temp.persist_noclobber(path)?;
        }
        self.used += bytes;
        Ok(())
    }
}

pub struct Encoded {
    pub archive: Vec<u8>,
    pub proxy: Vec<u8>,
}

pub struct RollingStore {
    budget: Budget,
    dir: PathBuf,
    pending: [Vec<u8>; 4],
    // Completed groups, in time order. A group contains both renditions of
    // both cameras, so deleting one can never split a retained time interval.
    groups: VecDeque<(u64, u64)>,
    readers: Option<[BufReader<File>; 2]>,
    draining: bool,
}

impl RollingStore {
    pub fn open(root: &Path) -> Result<Self> {
        Self::start(root, Budget::open(root)?)
    }
    fn start(root: &Path, budget: Budget) -> Result<Self> {
        ensure!(
            budget.fits(1)?,
            "no rolling capacity: 20 GB limit or 20 GB free-space reserve reached"
        );
        let dir = root.join(ROLLING);
        fs::create_dir(&dir)?;
        fs::create_dir(dir.join("A"))?;
        fs::create_dir(dir.join("B"))?;
        Ok(Self {
            budget,
            dir,
            pending: Default::default(),
            groups: VecDeque::new(),
            readers: None,
            draining: false,
        })
    }
    fn path(&self, index: u64, track: usize) -> PathBuf {
        self.dir.join(format!("{}-{index:08}.bin", TRACKS[track]))
    }
    fn evict(&mut self, index: u64) -> io::Result<bool> {
        let Some(&(old, bytes)) = self.groups.front() else {
            return Ok(false);
        };
        // Include the incoming completed group in the 15-second window.
        if index - old < KEEP {
            return Ok(false);
        }
        for track in 0..4 {
            fs::remove_file(self.path(old, track))?;
        }
        self.groups.pop_front();
        self.budget.used -= bytes;
        Ok(true)
    }
    fn commit(&mut self, index: u64) -> Result<()> {
        let bytes = self
            .pending
            .iter()
            .map(|v| charge(v.len() as u64, self.budget.block))
            .sum::<u64>();
        while self
            .groups
            .front()
            .is_some_and(|&(old, _)| index - old >= MAX_GROUPS)
        {
            self.evict(index)?;
        }
        // Spread soft-limit cleanup over frames rather than unlinking ~2 GB
        // in one playout tick. Hard limits always take precedence.
        if self.budget.used + bytes >= HIGH {
            self.draining = true;
        }
        while !self.budget.fits(bytes)? {
            ensure!(
                self.evict(index)?,
                "capture stopped: 20 GB storage cap or 20 GB filesystem reserve would be breached; no unprotected chunks remain"
            );
        }
        for track in 0..4 {
            let mut file = File::create_new(self.path(index, track))?;
            file.write_all(&self.pending[track])?;
            self.pending[track].clear();
        }
        self.groups.push_back((index, bytes));
        self.budget.used += bytes;
        Ok(())
    }
    pub fn append(&mut self, n: u64, pair: &[Encoded; 2]) -> Result<()> {
        if self.draining {
            if self.budget.used <= LOW {
                self.draining = false;
            } else if let Some(&(last, _)) = self.groups.back() {
                self.evict(last)?;
            }
        }
        for (files, frame) in self.pending.as_chunks_mut::<2>().0.iter_mut().zip(pair) {
            write_block(&mut files[0], &frame.archive)?;
            write_block(&mut files[1], &frame.proxy)?;
        }
        if (n + 1).is_multiple_of(CHUNK) {
            self.commit(n / CHUNK)?;
        }
        Ok(())
    }
    pub fn archives(&mut self, n: u64) -> Result<[Vec<u8>; 2]> {
        if n.is_multiple_of(CHUNK) {
            let open = |track| File::open(self.path(n / CHUNK, track)).map(BufReader::new);
            self.readers = Some([open(0)?, open(2)?]);
        }
        let [a, b] = self
            .readers
            .as_mut()
            .context("archive reader not initialized")?;
        Ok([read_block(a, BYTES * 2)?, read_block(b, BYTES * 2)?])
    }
}
impl Drop for RollingStore {
    fn drop(&mut self) {
        self.readers = None;
        if let Err(e) = clean(&self.dir) {
            eprintln!("rolling cleanup: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(root: &Path) -> Result<RollingStore> {
        let mut budget = Budget::open(root)?;
        // Test on small tmpfs volumes without relying on the host's free space.
        budget.reserve = 0;
        RollingStore::start(root, budget)
    }
    fn frames(store: &mut RollingStore, range: std::ops::Range<u64>) -> Result<()> {
        for n in range {
            let pair = [1, 2].map(|cam| Encoded {
                archive: vec![cam, n as u8],
                proxy: vec![cam],
            });
            store.append(n, &pair)?;
        }
        Ok(())
    }
    #[test]
    fn rotating_budget_preserves_program_and_cleans_only_owned_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let saved = root.path().join("saved");
        fs::write(&saved, b"keep")?;
        let mut s = store(root.path())?;
        let group_bytes = 4 * s.budget.block;
        s.budget.limit = s.budget.used + KEEP * group_bytes;
        frames(&mut s, 0..(KEEP + 4) * CHUNK)?;
        assert_eq!(s.groups.len() as u64, KEEP);
        assert_eq!(s.groups.front().unwrap().0, 4);
        for i in 0..4 {
            assert!(!s.path(3, i).exists());
            assert!(s.path(4, i).exists());
        }
        assert_eq!(usage(root.path(), s.budget.block)?, s.budget.limit);
        let program = (KEEP + 4) * CHUNK - DELAY;
        assert_eq!(
            s.archives(program)?,
            [vec![1, program as u8], vec![2, program as u8]]
        );
        // Even if all older data has been evicted, never sacrifice program.
        s.budget.limit -= 1;
        assert!(frames(&mut s, (KEEP + 4) * CHUNK..(KEEP + 5) * CHUNK).is_err());
        assert!(s.path(5, 0).exists());
        assert!(!s.path(KEEP + 4, 0).exists());
        drop(s);
        assert!(!root.path().join(ROLLING).exists());
        assert_eq!(fs::read(saved)?, b"keep");
        Ok(())
    }

    #[test]
    fn watermarks_drain_in_steps_and_time_expires_independently() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut s = store(root.path())?;
        frames(&mut s, 0..(KEEP + 3) * CHUNK)?;
        let group_bytes = 4 * s.budget.block;
        s.budget.used = HIGH - group_bytes;
        frames(&mut s, (KEEP + 3) * CHUNK..(KEEP + 4) * CHUNK + 1)?;
        assert_eq!(s.budget.used, HIGH - group_bytes);
        assert_eq!(s.groups.front().unwrap().0, 1);
        s.budget.used = LOW;
        frames(&mut s, (KEEP + 4) * CHUNK + 1..(KEEP + 5) * CHUNK)?;
        assert_eq!(s.groups.front().unwrap().0, 1);
        // Jump the source clock instead of creating 30 minutes of data.
        frames(&mut s, (MAX_GROUPS + 1) * CHUNK..(MAX_GROUPS + 2) * CHUNK)?;
        assert_eq!(s.groups.front().unwrap().0, 2);
        Ok(())
    }

    #[test]
    fn reserve_failure_does_not_create_a_partial_group() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut s = store(root.path())?;
        frames(&mut s, 0..(KEEP + 2) * CHUNK)?;
        s.budget.reserve = u64::MAX;
        assert!(frames(&mut s, (KEEP + 2) * CHUNK..(KEEP + 3) * CHUNK).is_err());
        assert_eq!(s.groups.front().unwrap().0, 3);
        assert!(!s.path(KEEP + 2, 0).exists());
        Ok(())
    }

    #[test]
    fn abandoned_chunks_are_reclaimed_after_acquiring_the_lock() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut s = store(root.path())?;
        frames(&mut s, 0..CHUNK)?;
        assert!(Budget::open(root.path()).is_err());
        assert!(s.path(0, 0).exists());
        drop(s);
        let stale = root.path().join(ROLLING).join("B");
        fs::create_dir_all(&stale)?;
        fs::write(stale.join("proxy-00000003.bin"), b"partial")?;
        let budget = Budget::open(root.path())?;
        assert_eq!(budget.used, 0);
        assert!(!stale.exists());
        Ok(())
    }

    #[test]
    fn saved_uploads_account_for_existing_files_and_replacements() -> Result<()> {
        let root = tempfile::tempdir()?;
        let manifest = root.path().join("manifest");
        fs::write(root.path().join("previous"), b"keep")?;
        let mut budget = Budget::open(root.path())?;
        budget.reserve = 0;
        budget.limit = budget.block * 3;
        budget.put(&manifest, b"first")?;
        budget.put(&manifest, b"second")?;
        budget.put(&root.path().join("1"), b"last")?;
        assert_eq!(
            budget.put(&manifest, b"rejected").unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        assert_eq!(fs::read(&manifest)?, b"second");
        assert_eq!(budget.used, usage(root.path(), budget.block)?);
        Ok(())
    }
}
