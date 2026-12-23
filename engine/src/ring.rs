use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd};
use std::ptr::NonNull;
use std::slice;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use io_uring::{IoUring, opcode, squeue, types};

#[derive(Clone, Copy)]
struct Transfer {
    offset: u64,
    done: usize,
    submissions: u8,
    write: bool,
}

// Low 16 bits select a registered buffer; the remaining bits identify one
// particular SQE (including each continuation of a short transfer).
const GENERATION: u64 = 1 << u16::BITS;
const SLOT_MASK: u64 = GENERATION - 1;
const MAX_SUBMISSIONS: u8 = 16;
const MAX_POOL_BYTES: usize = 256 * 1024 * 1024;
const POOL_ALIGN: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignmentSource {
    Buffered,
    Statx,
    Conservative,
}

#[derive(Clone, Copy)]
pub struct Alignment {
    pub source: AlignmentSource,
    pub memory: usize,
    pub offset: usize,
}

impl Alignment {
    fn direct(file: &File) -> anyhow::Result<Self> {
        use rustix::fs::{AtFlags, StatxFlags, statx};
        let mask = StatxFlags::DIOALIGN;
        let stats =
            statx(file, "", AtFlags::EMPTY_PATH, mask).context("query direct I/O alignment")?;
        if stats.stx_mask & mask.bits() == 0 {
            // Older kernels and some filesystems do not report DIOALIGN.
            return Ok(Self {
                source: AlignmentSource::Conservative,
                memory: POOL_ALIGN,
                offset: POOL_ALIGN,
            });
        }
        let memory = stats.stx_dio_mem_align as usize;
        let offset = stats.stx_dio_offset_align as usize;
        ensure!(
            memory > 0 && offset > 0,
            "file reports no direct I/O support"
        );
        Ok(Self {
            source: AlignmentSource::Statx,
            memory,
            offset,
        })
    }

    fn validate(self, bytes: usize) -> anyhow::Result<()> {
        ensure!(
            POOL_ALIGN.is_multiple_of(self.memory),
            "fixed pool cannot meet {}-byte direct I/O memory alignment",
            self.memory
        );
        ensure!(
            bytes.is_multiple_of(self.offset),
            "frame size must be a multiple of {} bytes for direct I/O",
            self.offset
        );
        Ok(())
    }

    fn accepts(self, op: Transfer) -> bool {
        op.offset.is_multiple_of(self.offset as u64)
            && op.done.is_multiple_of(self.memory)
            && op.done.is_multiple_of(self.offset)
    }
}

#[derive(Clone, Copy, Default)]
struct Slot {
    tag: u64,
    transfer: Option<Transfer>,
}

impl Slot {
    fn next_tag(&self, index: u16) -> u64 {
        assert!(self.transfer.is_none());
        (self.tag & !SLOT_MASK)
            .checked_add(GENERATION)
            .expect("I/O generation exhausted")
            | u64::from(index)
    }
    fn finish(&mut self, tag: u64) -> Transfer {
        assert_eq!(self.tag, tag, "stale completion for reused slot");
        self.transfer.take().expect("completion for idle slot")
    }
}

/// One queued or submitted transfer per slot. The caller handles file wrap
/// and, for O_DIRECT, supplies aligned lengths and offsets.
pub struct Ring {
    ring: IoUring,
    file: File,
    write_limit: u64,
    alignment: Alignment,
    active: Vec<Slot>,
    pool: NonNull<u8>,
    layout: Layout,
    stride: usize,
    bytes: usize,
}

impl Ring {
    /// Cached constraints used for initial submissions and continuations.
    pub fn alignment(&self) -> Alignment {
        self.alignment
    }

    /// Validate the fixed pool without opening a ring or allocating buffers.
    pub fn pool_bytes(slots: usize, bytes: usize) -> anyhow::Result<usize> {
        Ok(Self::pool_layout(slots, bytes)?.1.size())
    }

    fn pool_layout(slots: usize, bytes: usize) -> anyhow::Result<(usize, Layout)> {
        ensure!((1..=32768).contains(&slots), "invalid io_uring depth");
        ensure!((1..=1 << 30).contains(&bytes), "invalid fixed buffer size");
        let stride = bytes.next_multiple_of(POOL_ALIGN);
        let layout = Layout::from_size_align(
            stride.checked_mul(slots).context("buffer pool overflow")?,
            POOL_ALIGN,
        )?;
        ensure!(
            layout.size() <= MAX_POOL_BYTES,
            "registered buffer pool exceeds 256 MiB"
        );
        Ok((stride, layout))
    }

    pub fn new(file: File, slots: usize, bytes: usize) -> anyhow::Result<Self> {
        let (stride, layout) = Self::pool_layout(slots, bytes)?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "recording ring requires a regular file");
        // Linux can ignore positional write offsets on an append descriptor.
        let flags = rustix::fs::fcntl_getfl(&file)?;
        ensure!(
            !flags.contains(rustix::fs::OFlags::APPEND),
            "append mode cannot enforce recording bounds"
        );
        let alignment = if flags.contains(rustix::fs::OFlags::DIRECT) {
            Alignment::direct(&file)?
        } else {
            Alignment {
                source: AlignmentSource::Buffered,
                memory: 1,
                offset: 1,
            }
        };
        alignment.validate(bytes)?;
        let write_limit = metadata.len();
        let ring = IoUring::new(slots.try_into()?).context("create io_uring")?;
        let active = vec![Slot::default(); slots];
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
            write_limit,
            alignment,
            active,
            pool,
            layout,
            stride,
            bytes,
        })
    }

    fn idle_ptr(&self, slot: usize) -> *mut u8 {
        assert!(
            self.active[slot].transfer.is_none(),
            "buffer owned by io_uring"
        );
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

    /// Original file offset and direction, including while a short transfer
    /// is being continued. Ownership ends at terminal CQE processing.
    pub fn transfer(&self, slot: usize) -> Option<(u64, bool)> {
        self.active[slot].transfer.map(|op| (op.offset, op.write))
    }

    pub fn start(&mut self, slot: usize, offset: u64, write: bool) -> io::Result<()> {
        if slot >= self.active.len() || offset > i64::MAX as u64 - self.bytes as u64 {
            return Err(ErrorKind::InvalidInput.into());
        }
        if write && offset + self.bytes as u64 > self.write_limit {
            return Err(ErrorKind::InvalidInput.into());
        }
        if self.active[slot].transfer.is_some() {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.queue(
            slot,
            Transfer {
                offset,
                done: 0,
                submissions: 0,
                write,
            },
        )
    }

    fn queue(&mut self, slot: usize, mut op: Transfer) -> io::Result<()> {
        assert!(!op.write || op.offset + self.bytes as u64 <= self.write_limit);
        if !self.alignment.accepts(op) {
            return Err(ErrorKind::InvalidInput.into());
        }
        if op.submissions >= MAX_SUBMISSIONS {
            return Err(io::Error::other("short I/O retry budget exhausted"));
        }
        op.submissions += 1;
        assert!(op.done < self.bytes);
        let ptr = self.idle_ptr(slot).wrapping_add(op.done);
        let len = u32::try_from(self.bytes - op.done).expect("validated buffer size");
        let fixed = u16::try_from(slot).expect("validated registration depth");
        let tag = self.active[slot].next_tag(fixed);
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
        .user_data(tag);
        // SAFETY: file and registered range live through completion. No access
        // to this slot until its single CQE, including after submit errors.
        unsafe { self.ring.submission().push(&entry) }.map_err(|_| ErrorKind::WouldBlock)?;
        self.active[slot] = Slot {
            tag,
            transfer: Some(op),
        };
        Ok(())
    }

    /// One submit without waiting, then at most one CQE per slot. A submit
    /// error leaves all accepted slots owned by the ring; poll again or drop.
    pub fn poll(&mut self, complete: &mut impl FnMut(usize, io::Result<()>)) -> io::Result<()> {
        self.flush()?;
        for _ in 0..self.active.len() {
            let Some(cqe) = self.ring.completion().next() else {
                break;
            };
            let tag = cqe.user_data();
            let slot = usize::try_from(tag & SLOT_MASK).expect("16-bit slot");
            let mut op = self.active[slot].finish(tag);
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

    fn flush(&mut self) -> io::Result<()> {
        // This ring has neither DEFER_TASKRUN nor IOPOLL. One outstanding
        // SQE per buffer bounds completion count below the CQ capacity.
        if !self.ring.submission().is_empty() {
            self.ring.submit()?;
        }
        Ok(())
    }

    /// Submit newly prepared reads and continuations before sleeping. The
    /// caller rechecks the media clock and drains both sources on every wake.
    pub fn wait(&mut self, control: &impl AsFd, timeout: Duration) -> io::Result<()> {
        self.wait_for(Some(control.as_fd()), timeout)
    }

    /// During shutdown control datagrams must not keep waking the drain loop.
    pub fn wait_io(&mut self, timeout: Duration) -> io::Result<()> {
        self.wait_for(None, timeout)
    }

    fn wait_for(
        &mut self,
        control: Option<std::os::fd::BorrowedFd<'_>>,
        timeout: Duration,
    ) -> io::Result<()> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let start = Instant::now();
        self.flush()?;
        let timeout = timeout.saturating_sub(start.elapsed());
        if !self.ring.submission().is_empty() || timeout.is_zero() {
            return Ok(());
        }
        let storage = PollFd::new(&self.ring, PollFlags::IN);
        let limit = Timespec::try_from(timeout).map_err(|_| ErrorKind::InvalidInput)?;
        let wait = |fds: &mut [PollFd<'_>]| -> io::Result<()> {
            match poll(fds, Some(&limit)) {
                Err(rustix::io::Errno::INTR) => return Ok(()),
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
            if fds.iter().any(|fd| {
                fd.revents()
                    .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
            }) {
                return Err(io::Error::other(
                    "storage or control descriptor unavailable",
                ));
            }
            Ok(())
        };
        match control {
            Some(fd) => wait(&mut [storage, PollFd::new(&fd, PollFlags::IN)]),
            None => wait(&mut [storage]),
        }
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
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn stale_completion_cannot_release_the_current_owner() {
        let first = Slot::default().next_tag(7);
        let mut slot = Slot {
            tag: first,
            transfer: None,
        };
        slot.tag = slot.next_tag(7);
        slot.transfer = Some(Transfer {
            offset: 0,
            done: 0,
            submissions: 1,
            write: false,
        });
        let stale = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| slot.finish(first)));
        assert!(stale.is_err());
        assert!(slot.transfer.is_some());
        slot.finish(slot.tag);
        assert!(slot.transfer.is_none());
    }

    #[test]
    fn retry_exhaustion_does_not_queue_or_own_the_slot() -> anyhow::Result<()> {
        let mut ring = Ring::new(tempfile(4096)?, 1, 4096)?;
        let op = Transfer {
            offset: 0,
            done: 2048,
            submissions: MAX_SUBMISSIONS,
            write: false,
        };
        assert!(ring.queue(0, op).is_err());
        assert!(ring.ring.submission().is_empty());
        ring.start(0, 0, false)?;
        assert_eq!(drain(&mut ring)?.len(), 1);
        Ok(())
    }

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
        while ring.active.iter().any(|s| s.transfer.is_some()) {
            assert!(Instant::now() < deadline, "io_uring completion timeout");
            ring.wait_io(Duration::from_secs(2))?;
            ring.poll(&mut |slot, result| results.push((slot, result)))?;
        }
        Ok(results)
    }

    #[test]
    fn control_wakes_idle_ring_without_consuming_command() -> anyhow::Result<()> {
        let mut ring = Ring::new(tempfile(4096)?, 1, 4096)?;
        let (control, peer) = UnixDatagram::pair()?;
        control.set_nonblocking(true)?;
        peer.send(b"stop")?;
        let start = Instant::now();
        ring.wait(&control, Duration::from_secs(2))?;
        assert!(start.elapsed() < Duration::from_secs(1));
        let mut bytes = [0; 4];
        assert_eq!(control.recv(&mut bytes)?, 4);
        assert_eq!(&bytes, b"stop");
        Ok(())
    }

    #[test]
    fn direct_alignment_rejects_incompatible_frames_offsets_and_short_retries() -> anyhow::Result<()>
    {
        let mut ring = Ring::new(tempfile(16384)?, 1, 8192)?;
        // Model a device with different buffer and file offset constraints.
        let alignment = Alignment {
            source: AlignmentSource::Statx,
            memory: 4096,
            offset: 512,
        };
        assert!(alignment.validate(8191).is_err());
        assert!(
            Alignment {
                memory: 8192,
                ..alignment
            }
            .validate(8192)
            .is_err()
        );
        alignment.validate(ring.bytes)?;
        ring.alignment = alignment;
        for write in [false, true] {
            assert_eq!(
                ring.start(0, 1, write).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            let short = Transfer {
                offset: 512,
                done: 512,
                submissions: 1,
                write,
            };
            assert_eq!(
                ring.queue(0, short).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert!(ring.ring.submission().is_empty());
            assert!(ring.transfer(0).is_none());
            ring.queue(
                0,
                Transfer {
                    done: 4096,
                    ..short
                },
            )?;
            drain(&mut ring)?.pop().unwrap().1?;
        }
        Ok(())
    }

    #[test]
    fn direct_ring_reports_constraints_from_the_recording_inode() -> anyhow::Result<()> {
        use rustix::fs::{AtFlags, StatxFlags, statx};
        let file = File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_TMPFILE | libc::O_DIRECT)
            .open(std::env::temp_dir())?;
        file.set_len(8192)?;
        let mask = StatxFlags::DIOALIGN;
        let info = statx(&file, "", AtFlags::EMPTY_PATH, mask)?;
        let mut ring = Ring::new(file, 1, 4096)?;
        let a = ring.alignment();
        if info.stx_mask & mask.bits() != 0 {
            assert_eq!(a.source, AlignmentSource::Statx);
            assert_eq!(a.memory, info.stx_dio_mem_align as usize);
            assert_eq!(a.offset, info.stx_dio_offset_align as usize);
        } else {
            assert_eq!(a.source, AlignmentSource::Conservative);
            assert_eq!((a.memory, a.offset), (4096, 4096));
        }
        assert!((ring.buffer(0).as_ptr() as usize).is_multiple_of(a.memory));
        if a.offset > 1 {
            assert_eq!(
                ring.start(0, 1, false).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert!(ring.ring.submission().is_empty());
        }
        Ok(())
    }

    #[test]
    fn invalid_writes_never_reach_the_submission_queue() -> anyhow::Result<()> {
        let file = tempfile(8192)?;
        let mut ring = Ring::new(file.try_clone()?, 1, 4096)?;
        for offset in [4097, 8192, u64::MAX] {
            assert_eq!(
                ring.start(0, offset, true).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert!(ring.ring.submission().is_empty());
        }
        ring.start(0, 4096, true)?;
        drain(&mut ring)?.pop().unwrap().1?;
        assert_eq!(file.metadata()?.len(), 8192);
        Ok(())
    }

    #[test]
    fn pool_budget_counts_padding_for_every_registered_slot() {
        assert_eq!(Ring::pool_bytes(3, 4097).unwrap(), 3 * 8192);
        assert_eq!(Ring::pool_bytes(32768, 8192).unwrap(), MAX_POOL_BYTES);
        assert!(Ring::pool_bytes(32768, 8193).is_err());
        assert!(Ring::pool_bytes(0, 4096).is_err());
        assert!(Ring::pool_bytes(1, usize::MAX).is_err());
    }

    #[test]
    fn rejects_append_descriptors_and_oversized_pools_before_registration() -> anyhow::Result<()> {
        let file = tempfile(4096)?;
        assert!(Ring::new(file.try_clone()?, 2, MAX_POOL_BYTES / 2 + 1).is_err());
        rustix::fs::fcntl_setfl(&file, rustix::fs::OFlags::APPEND)?;
        assert!(Ring::new(file, 1, 4096).is_err());
        Ok(())
    }

    #[test]
    fn fixed_slots_round_trip() -> anyhow::Result<()> {
        let mut ring = Ring::new(tempfile(8192)?, 2, 4096)?;
        for slot in 0..2 {
            ring.buffer_mut(slot).fill(u8::try_from(slot)? + 1);
            ring.start(slot, slot as u64 * 4096, true)?;
            assert_eq!(ring.transfer(slot), Some((slot as u64 * 4096, true)));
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
                assert_eq!(ring.transfer(slot), None);
                if write {
                    ring.start(slot, (1 - slot) as u64 * 4096, false)?;
                    assert_eq!(ring.transfer(slot), Some(((1 - slot) as u64 * 4096, false)));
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
