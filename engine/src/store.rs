use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};

/// Keep alive until all ring handles and outstanding I/O have been released.
pub struct Store {
    ring: File,
    reserve: u64,
    // Drop the directory lock after closing our ring handle.
    _directory: File,
}

impl Store {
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

        fs::create_dir_all(root)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)
            .with_context(|| format!("open recording directory {}", root.display()))?;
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
        disable_btrfs_cow(&ring).context("configure recording file")?;
        let required = reserve
            .checked_add(allocation)
            .context("ring plus reserve overflows byte count")?;
        require_space(&ring, required).context("insufficient space for ring plus reserve")?;
        // Require real filesystem preallocation, never a sparse set_len fallback.
        if unsafe { libc::fallocate64(fd, 0, 0, bytes) } != 0 {
            return Err(io::Error::last_os_error()).context("preallocate recording ring");
        }
        ensure!(
            ring.metadata()?.len() == allocation,
            "unexpected recording file length"
        );
        let store = Self {
            ring,
            reserve,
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

    pub fn check_reserve(&self) -> io::Result<()> {
        require_space(&self.ring, self.reserve)
    }
}

fn require_space(file: &File, required: u64) -> io::Result<()> {
    // SAFETY: zero is valid for these integer fields; fstatvfs fills the struct.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatvfs(file.as_raw_fd(), &mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // Use blocks available to ordinary users, excluding filesystem reserves.
    let available = u128::from(stats.f_bavail) * u128::from(stats.f_frsize);
    if available < u128::from(required) {
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    Ok(())
}

fn disable_btrfs_cow(file: &File) -> io::Result<()> {
    let fd = file.as_raw_fd();
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut stats) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if stats.f_type == libc::BTRFS_SUPER_MAGIC {
        // linux/fs.h: these ioctls take an int pointer. Set NOCOW only on
        // our empty inode, before any extents exist, preserving other flags.
        const FS_NOCOW_FL: libc::c_int = 0x0080_0000;
        let mut flags: libc::c_int = 0;
        if unsafe { libc::ioctl(fd, libc::FS_IOC_GETFLAGS, &mut flags) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if flags & FS_NOCOW_FL == 0 {
            flags |= FS_NOCOW_FL;
            if unsafe { libc::ioctl(fd, libc::FS_IOC_SETFLAGS, &flags) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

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
        let store = open()?;
        let metadata = store.file()?.metadata()?;
        assert_eq!(metadata.len(), 8192);
        assert_eq!(metadata.nlink(), 0);
        assert!(open().is_err());
        assert_eq!(
            require_space(&store.ring, u64::MAX)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENOSPC)
        );
        drop(store);
        drop(open()?);
        fs::remove_dir(root)?;
        Ok(())
    }
}
