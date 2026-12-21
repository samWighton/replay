use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result, ensure};

/// Keep alive until all ring handles and outstanding I/O have been released.
pub struct Store {
    ring: File,
    space: Space,
    // Drop the directory lock after closing our ring handle.
    _directory: File,
}

/// Last successful filesystem reserve check and session low-water mark.
#[derive(Clone, Copy, Debug)]
pub struct Space {
    pub btrfs_nocow: bool,
    pub recording_bytes: u64,
    pub reserve_bytes: u64,
    pub available_bytes: u64,
    pub minimum_available_bytes: u64,
}

impl Space {
    fn observe(&mut self, available: u64) -> io::Result<()> {
        require_space(available, self.reserve_bytes)?;
        self.available_bytes = available;
        self.minimum_available_bytes = self.minimum_available_bytes.min(available);
        Ok(())
    }
}

impl Store {
    /// Snapshot the same ordinary-user space budget enforced by recording.
    /// No lock, directory creation or temporary allocation is required.
    pub fn available_bytes(root: &Path) -> Result<u64> {
        Ok(available_space(&open_directory(root)?)?)
    }

    /// `capacity` and `reserve` are byte counts for one recording filesystem.
    pub fn open(
        root: &Path,
        frames: usize,
        bytes_per_frame: usize,
        capacity: u64,
        reserve: u64,
    ) -> Result<Self> {
        let bytes = frames
            .checked_mul(bytes_per_frame)
            .and_then(|n| i64::try_from(n).ok())
            .context("ring size exceeds Linux file offsets")?;
        ensure!(bytes > 0, "empty recording ring");
        let allocation = u64::try_from(bytes)?;
        ensure!(allocation <= capacity, "ring exceeds recording capacity");
        ensure!(reserve > 0, "a positive free-space reserve is required");
        let required = reserve
            .checked_add(allocation)
            .context("ring plus reserve overflows byte count")?;

        fs::create_dir_all(root)?;
        let directory = open_directory(root)?;
        directory
            .try_lock()
            .with_context(|| format!("lock recording directory {}", root.display()))?;

        // Anchor creation to the locked inode. O_EXCL prevents linking this
        // anonymous inode into the namespace, even during preallocation.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                c".".as_ptr(),
                libc::O_TMPFILE | libc::O_EXCL | libc::O_RDWR | libc::O_CLOEXEC | libc::O_DIRECT,
                0o600 as libc::mode_t,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error()).context("create anonymous recording ring");
        }
        // SAFETY: openat returned a new owned descriptor.
        let ring = unsafe { File::from_raw_fd(fd) };
        let btrfs = disable_btrfs_cow(&ring).context("configure recording file")?;
        require_space(available_space(&ring)?, required)
            .context("insufficient space for ring plus reserve")?;
        // Require real filesystem preallocation, never a sparse set_len fallback.
        if unsafe { libc::fallocate64(fd, 0, 0, bytes) } != 0 {
            return Err(io::Error::last_os_error()).context("preallocate recording ring");
        }
        let metadata = ring.metadata()?;
        ensure!(
            metadata.len() == allocation,
            "unexpected recording file length"
        );
        ensure!(metadata.nlink() == 0, "recording file is not anonymous");
        if btrfs {
            ensure!(
                inode_flags(&ring)? & FS_NOCOW_FL != 0,
                "Btrfs recording file did not retain NOCOW after preallocation"
            );
        }
        let mut store = Self {
            ring,
            space: Space {
                btrfs_nocow: btrfs,
                recording_bytes: allocation,
                reserve_bytes: reserve,
                available_bytes: 0,
                minimum_available_bytes: u64::MAX,
            },
            _directory: directory,
        };
        // Account for block rounding, metadata and concurrent allocations.
        store
            .check_reserve()
            .context("reserve after preallocation")?;
        Ok(store)
    }

    /// Clones share a cursor. Use positional I/O within the configured ring.
    pub fn file(&self) -> Result<File> {
        Ok(self.ring.try_clone()?)
    }

    pub fn check_reserve(&mut self) -> io::Result<()> {
        self.space.observe(available_space(&self.ring)?)
    }

    pub fn space(&self) -> Space {
        self.space
    }
}

fn open_directory(root: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)
        .with_context(|| format!("open recording directory {}", root.display()))
}

/// Ordinary-user bytes on the writable filesystem containing this descriptor.
pub fn available_space(file: &File) -> io::Result<u64> {
    // SAFETY: zero is valid for these integer fields; fstatvfs fills the struct.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatvfs(file.as_raw_fd(), &mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    checked_available(&stats)
}

fn checked_available(stats: &libc::statvfs) -> io::Result<u64> {
    if stats.f_flag & libc::ST_RDONLY != 0 {
        return Err(io::Error::from_raw_os_error(libc::EROFS));
    }
    // Do not mistake a wrapped negative block count for ample headroom.
    // Only ordinary-user blocks can contribute to the recording reserve.
    if stats.f_frsize == 0 || stats.f_bavail > stats.f_blocks {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    stats
        .f_bavail
        .checked_mul(stats.f_frsize)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
}

fn require_space(available: u64, required: u64) -> io::Result<()> {
    if available < required {
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    Ok(())
}

const FS_NOCOW_FL: libc::c_int = 0x0080_0000;

fn inode_flags(file: &File) -> io::Result<libc::c_int> {
    let mut flags: libc::c_int = 0;
    // SAFETY: FS_IOC_GETFLAGS writes a single int into the supplied storage.
    if unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

fn disable_btrfs_cow(file: &File) -> io::Result<bool> {
    let fd = file.as_raw_fd();
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if stats.f_type != libc::BTRFS_SUPER_MAGIC {
        return Ok(false);
    }
    let mut flags = inode_flags(file)?;
    if flags & FS_NOCOW_FL == 0 {
        // Set NOCOW before any extents exist, preserving other flags.
        flags |= FS_NOCOW_FL;
        // SAFETY: FS_IOC_SETFLAGS reads one int from the supplied pointer.
        if unsafe { libc::ioctl(fd, libc::FS_IOC_SETFLAGS, &flags) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_checks_reject_read_only_and_impossible_reports() {
        // SAFETY: integer-only statvfs; model an ordinary-user block reserve.
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        stats.f_blocks = 100;
        stats.f_bfree = 80;
        stats.f_bavail = 60;
        stats.f_frsize = 4096;
        assert_eq!(checked_available(&stats).unwrap(), 60 * 4096);
        stats.f_flag = libc::ST_RDONLY;
        assert_eq!(
            checked_available(&stats).unwrap_err().raw_os_error(),
            Some(libc::EROFS)
        );
        stats.f_flag = 0;
        stats.f_bavail = u64::MAX;
        stats.f_frsize = 1;
        assert!(checked_available(&stats).is_err());
        stats.f_blocks = u64::MAX;
        stats.f_frsize = 4096;
        assert!(checked_available(&stats).is_err());
        stats.f_frsize = 0;
        assert!(checked_available(&stats).is_err());
    }

    #[test]
    fn rejects_invalid_budgets_before_opening() {
        let root = Path::new(".");
        assert!(Store::open(root, 0, 1, 1, 1).is_err());
        assert!(Store::open(root, usize::MAX, 2, u64::MAX, 1).is_err());
        assert!(Store::open(root, 2, 4096, 8191, 1).is_err());
        assert!(Store::open(root, 1, 4096, 4096, 0).is_err());
    }

    #[test]
    fn anonymous_ring_is_exclusive_and_reopens() -> Result<()> {
        let root = std::env::temp_dir().join(format!("replay-store-{}", std::process::id()));
        fs::create_dir(&root)?;
        let open = || Store::open(&root, 2, 4096, 8192, 4096);
        let mut store = open()?;
        let metadata = store.file()?.metadata()?;
        assert_eq!(metadata.len(), 8192);
        assert_eq!(metadata.nlink(), 0);
        assert!(open().is_err());
        let first = store.space();
        let fs_type = rustix::fs::fstatfs(&store.file()?)?.f_type;
        assert_eq!(first.btrfs_nocow, fs_type == libc::BTRFS_SUPER_MAGIC);
        if first.btrfs_nocow {
            assert_ne!(inode_flags(&store.file()?)? & FS_NOCOW_FL, 0);
        }
        assert_eq!(first.recording_bytes, 8192);
        assert_eq!(first.reserve_bytes, 4096);
        assert!(first.available_bytes >= first.reserve_bytes);
        assert_eq!(first.minimum_available_bytes, first.available_bytes);
        store.check_reserve()?;
        let mut sample = store.space();
        sample.observe(4096)?;
        sample.observe(8192)?;
        assert_eq!(sample.minimum_available_bytes, 4096);
        assert_eq!(
            sample.observe(4095).unwrap_err().raw_os_error(),
            Some(libc::ENOSPC)
        );
        assert_eq!(sample.available_bytes, 8192);
        drop(store);
        drop(open()?);
        fs::remove_dir(root)?;
        Ok(())
    }
}
