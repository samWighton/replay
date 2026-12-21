use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::ptr::NonNull;
use std::slice;

use anyhow::{Context, ensure};
use io_uring::{IoUring, opcode, squeue, types};

#[derive(Clone, Copy)]
struct Transfer {
    offset: u64,
    done: usize,
    write: bool,
}

/// One queued or submitted transfer per slot. The caller handles file wrap
/// and, for O_DIRECT, supplies aligned lengths and offsets.
pub struct Ring {
    ring: IoUring,
    file: File,
    active: Vec<Option<Transfer>>,
    pool: NonNull<u8>,
    layout: Layout,
    stride: usize,
    bytes: usize,
}

impl Ring {
    pub fn new(file: File, slots: usize, bytes: usize) -> anyhow::Result<Self> {
        ensure!((1..=32768).contains(&slots), "invalid io_uring depth");
        ensure!((1..=1 << 30).contains(&bytes), "invalid fixed buffer size");
        let stride = bytes.next_multiple_of(4096);
        let layout = Layout::from_size_align(
            stride.checked_mul(slots).context("buffer pool overflow")?,
            4096,
        )?;
        let ring = IoUring::new(slots.try_into()?).context("create io_uring")?;
        let active = vec![None; slots];
        let mut buffers = Vec::with_capacity(slots);
        // SAFETY: nonempty layout; zero initialization permits reading idle slots.
        let pool = NonNull::new(unsafe { alloc_zeroed(layout) }).context("allocate buffer pool")?;
        for i in 0..slots {
            buffers.push(libc::iovec {
                iov_base: pool.as_ptr().wrapping_add(i * stride).cast(),
                iov_len: bytes,
            });
        }
        // SAFETY: disjoint ranges within the stable allocation, retained until
        // successful unregistration. The kernel copies the iovec descriptors.
        if let Err(e) = unsafe { ring.submitter().register_buffers(&buffers) } {
            // SAFETY: registration failed and there are no requests.
            unsafe { dealloc(pool.as_ptr(), layout) };
            return Err(e).context("register fixed buffers (check RLIMIT_MEMLOCK)");
        }
        Ok(Self {
            ring,
            file,
            active,
            pool,
            layout,
            stride,
            bytes,
        })
    }

    fn idle_ptr(&self, slot: usize) -> *mut u8 {
        assert!(self.active[slot].is_none(), "buffer owned by io_uring");
        self.pool.as_ptr().wrapping_add(slot * self.stride)
    }

    pub fn buffer(&self, slot: usize) -> &[u8] {
        // SAFETY: idle_ptr checks bounds and ownership; start needs &mut self.
        unsafe { slice::from_raw_parts(self.idle_ptr(slot), self.bytes) }
    }

    pub fn buffer_mut(&mut self, slot: usize) -> &mut [u8] {
        // SAFETY: as above, with exclusive access for the slice lifetime.
        unsafe { slice::from_raw_parts_mut(self.idle_ptr(slot), self.bytes) }
    }

    pub fn start(&mut self, slot: usize, offset: u64, write: bool) -> io::Result<()> {
        if slot >= self.active.len() || offset > i64::MAX as u64 - self.bytes as u64 {
            return Err(ErrorKind::InvalidInput.into());
        }
        if self.active[slot].is_some() {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.queue(
            slot,
            Transfer {
                offset,
                done: 0,
                write,
            },
        )
    }

    fn queue(&mut self, slot: usize, op: Transfer) -> io::Result<()> {
        let ptr = self.idle_ptr(slot).wrapping_add(op.done);
        let len = u32::try_from(self.bytes - op.done).expect("validated buffer size");
        let fixed = u16::try_from(slot).expect("validated registration depth");
        let fd = types::Fd(self.file.as_raw_fd());
        let offset = op.offset + op.done as u64;
        let entry = if op.write {
            opcode::WriteFixed::new(fd, ptr, len, fixed)
                .offset(offset)
                .build()
        } else {
            opcode::ReadFixed::new(fd, ptr, len, fixed)
                .offset(offset)
                .build()
        }
        .flags(squeue::Flags::ASYNC)
        .user_data(slot as u64);
        // SAFETY: file and registered range live through completion. No access
        // to this slot until its single CQE, including after submit errors.
        unsafe { self.ring.submission().push(&entry) }.map_err(|_| ErrorKind::WouldBlock)?;
        self.active[slot] = Some(op);
        Ok(())
    }

    /// One submit without waiting, then at most one CQE per slot. A submit
    /// error leaves all accepted slots owned by the ring; poll again or drop.
    pub fn poll(&mut self, complete: &mut impl FnMut(usize, io::Result<()>)) -> io::Result<()> {
        self.ring.submit()?;
        for _ in 0..self.active.len() {
            let Some(cqe) = self.ring.completion().next() else {
                break;
            };
            let slot = usize::try_from(cqe.user_data()).expect("invalid completion ID");
            let mut op = self.active[slot].take().expect("completion for idle slot");
            let result = match cqe.result() {
                n if n < 0 => Err(io::Error::from_raw_os_error(-n)),
                0 if op.write => Err(ErrorKind::WriteZero.into()),
                0 => Err(ErrorKind::UnexpectedEof.into()),
                n => {
                    op.done += usize::try_from(n).expect("positive transfer length");
                    assert!(op.done <= self.bytes);
                    if op.done < self.bytes {
                        match self.queue(slot, op) {
                            Ok(()) => continue,
                            Err(e) => Err(e),
                        }
                    } else {
                        Ok(())
                    }
                }
            };
            complete(slot, result);
        }
        Ok(())
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        // Closing the fd alone can defer teardown. Unregister synchronously
        // waits for users of the fixed buffers; pending SQEs cannot be submitted
        // behind our back (no SQPOLL). On failure leak rather than risk reuse.
        if self.ring.submitter().unregister_buffers().is_ok() {
            // SAFETY: no kernel or caller references remain.
            unsafe { dealloc(self.pool.as_ptr(), self.layout) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    use std::time::{Duration, Instant};

    fn tempfile(len: u64) -> io::Result<File> {
        let file = File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_TMPFILE)
            .open(std::env::temp_dir())?;
        file.set_len(len)?;
        Ok(file)
    }

    fn drain(ring: &mut Ring) -> io::Result<Vec<(usize, io::Result<()>)>> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut results = Vec::new();
        while ring.active.iter().any(Option::is_some) {
            assert!(Instant::now() < deadline, "io_uring completion timeout");
            ring.poll(&mut |slot, result| results.push((slot, result)))?;
            std::thread::yield_now();
        }
        Ok(results)
    }

    #[test]
    fn fixed_slots_round_trip() -> anyhow::Result<()> {
        let mut ring = Ring::new(tempfile(8192)?, 2, 4096)?;
        for slot in 0..2 {
            ring.buffer_mut(slot).fill(u8::try_from(slot)? + 1);
            ring.start(slot, slot as u64 * 4096, true)?;
        }
        assert_eq!(
            ring.start(0, 0, false).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        for write in [true, false] {
            let mut results = drain(&mut ring)?;
            results.sort_by_key(|r| r.0);
            assert_eq!(results.len(), 2);
            for (expected, (slot, result)) in results.into_iter().enumerate() {
                result?;
                assert_eq!(slot, expected);
                if write {
                    ring.start(slot, (1 - slot) as u64 * 4096, false)?;
                } else {
                    assert_eq!(ring.buffer(slot), &[2 - u8::try_from(slot)?; 4096]);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn short_read_then_eof_reports_one_failure() -> anyhow::Result<()> {
        let file = tempfile(3)?;
        file.write_all_at(b"abc", 0)?;
        let mut ring = Ring::new(file, 1, 4096)?;
        ring.start(0, 0, false)?;
        let mut results = drain(&mut ring)?;
        assert_eq!(results.len(), 1);
        let (slot, result) = results.pop().unwrap();
        assert_eq!(result.unwrap_err().kind(), ErrorKind::UnexpectedEof);
        assert_eq!(&ring.buffer(slot)[..3], b"abc");
        Ok(())
    }
}
