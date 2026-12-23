//! One local trigger can bring a preflighted mark forward. The sampler
//! and capture owners agree on a release turn without waiting for IPC.
use super::{Phase, Start};
use anyhow::{Result, ensure};
use replay_mxl::{publication_offset_us, until};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    os::unix::net::UnixDatagram,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Duration,
};

const FIXED: usize = 1 << 16;

pub(super) fn join(worker: std::thread::ScopedJoinHandle<'_, Result<Receipt>>) -> Result<Receipt> {
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("mark command worker panicked"))?
}

pub(super) struct Signal {
    pub pictures: Option<super::samples::Endpoints>,
    // One update per capture owner per camera. The high byte records
    // answers, including rejections; the low byte records actual holds.
    holds: AtomicUsize,
    // Before commitment: greatest age reached by any participant.
    // Afterwards: FIXED plus the immutable selection age.
    state: AtomicUsize,
    last: usize,
    lag: usize,
    fallback: usize,
}

impl Signal {
    pub fn recorded(&self, camera: usize, held: bool) {
        self.holds
            .fetch_or((256 + usize::from(held)) << camera, Ordering::Release);
    }

    fn held(&self) -> Option<u8> {
        let word = self.holds.load(Ordering::Acquire);
        (word >> 8 == 255).then_some(word.to_le_bytes()[0])
    }

    fn select(&self, age: usize) -> bool {
        if age < 2 || age >= self.fallback {
            return false;
        }
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |seen| {
                (seen < age).then_some(FIXED + age)
            })
            .is_ok()
    }

    fn due(&self, tick: usize, last: usize) -> bool {
        let age = tick.saturating_sub(last);
        if age < 2 || age > self.fallback {
            return false;
        }
        // A command cannot choose this turn once even one shard has
        // passed its check. A descheduled shard sees the same choice.
        let previous = self.state.fetch_max(age, Ordering::AcqRel);
        if previous >= FIXED {
            previous - FIXED == age
        } else {
            age == self.fallback
        }
    }
    pub fn capture(&self, tick: usize) -> bool {
        self.due(tick, self.last)
    }
    #[cfg(any(feature = "bridge", test))]
    pub fn sample(&self, tick: usize) -> bool {
        self.due(tick, self.last + self.lag)
    }
}

pub(super) struct Command {
    socket: UnixDatagram,
    _dir: tempfile::TempDir,
    pub signal: Arc<Signal>,
    length: usize,
}

#[derive(serde::Serialize)]
pub(super) struct Receipt {
    pub observed_hold: Option<(u64, u8)>,
    last_grain: u64,
    fallback_after: usize,
    request_us: u64,
    finish_us: u64,
    pub after: usize,
    pub outcome: &'static str,
}

impl Command {
    pub fn open(phase: Phase<'_>, lag: u64) -> Result<Option<Self>> {
        let Some(path) = std::env::var_os("REPLAY_WINDOW_MARK_SOCKET") else {
            return Ok(None);
        };
        ensure!(
            Path::new(&path).is_absolute(),
            "expected absolute mark controller path"
        );
        ensure!(
            phase.proxy_history.is_some() && phase.rolling_loans && phase.mark_after >= 3,
            "mark command needs rolling proxies, rolling loans and at least three ticks of mark allowance"
        );
        let dir = tempfile::Builder::new().prefix("replay-mark-").tempdir()?;
        let socket = UnixDatagram::bind(dir.path().join("reply"))?;
        socket.set_nonblocking(true)?;
        socket.connect(path)?;
        let signal = Arc::new(Signal {
            holds: AtomicUsize::new(0),
            pictures: (std::env::var_os("REPLAY_WINDOW_DECISION_PROXIES").as_deref()
                == Some("1".as_ref()))
            .then(|| super::samples::Endpoints::new(phase)),
            state: AtomicUsize::new(0),
            last: phase.mark().end - 1,
            lag: usize::try_from(lag)?,
            fallback: phase.mark_after,
        });
        Ok(Some(Self {
            socket,
            _dir: dir,
            signal,
            length: phase.mark_len(),
        }))
    }
    fn offer(&self, last_grain: u64, deadline: u64) -> Result<String> {
        let s = &self.signal;
        let clock = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let mono = clock.tv_sec.cast_unsigned() * 1_000_000 + clock.tv_nsec.cast_unsigned() / 1000;
        let mut request = serde_json::json!({
            "last_grain":last_grain,
            "length":self.length,
            "deadline_grain":deadline,
            "deadline_mono_us":u128::from(mono)+until(deadline)?.as_micros(),
            "fallback_after":s.fallback,
            "lag":s.lag,
            "hold_receipt":true
        });
        if let Some(pictures) = &s.pictures {
            request["endpoints"] = pictures.packet();
        }
        let request = request.to_string();
        ensure!(
            request.len() < 128 * 1024,
            "mark request exceeds controller budget"
        );
        Ok(request)
    }

    fn observe(&self, last: u64, after: usize, cancel: &Receiver<()>) -> Result<Option<(u64, u8)>> {
        // Observe once, after the mark turn's capture budget. An owner
        // that hasn't answered is not evidence of a missing camera.
        let release = last + self.signal.lag as u64 + after as u64;
        ensure!(
            matches!(
                cancel.recv_timeout(until(release + 1)?),
                Err(RecvTimeoutError::Timeout)
            ),
            "mark observation cancelled"
        );
        let Some(mask) = self.signal.held() else {
            return Ok(None);
        };
        let elapsed = publication_offset_us(release)?;
        if elapsed < 20_000 {
            return Ok(None);
        }
        let _ = self
            .socket
            .send(format!("held {last} {after} {mask}").as_bytes());
        Ok(Some((elapsed, mask)))
    }

    pub fn listen(self, go: Start, cancel: Receiver<()>) -> Result<Receipt> {
        let epoch = go.ready()?;
        let s = &self.signal;
        let last_grain = epoch + s.last as u64;
        // Begin one turn after the last original's scheduled capture.
        let start = last_grain + s.lag as u64 + 1;
        let deadline = start + (s.fallback - 2) as u64;
        ensure!(
            matches!(
                cancel.recv_timeout(until(start)?),
                Err(RecvTimeoutError::Timeout)
            ),
            "mark cancelled"
        );
        let request = self.offer(last_grain, deadline)?;
        let request_us = publication_offset_us(start)?;
        let response = if self.socket.send(request.as_bytes()).is_ok() {
            receive(&self.socket, last_grain, until(deadline)?)
        } else {
            Err("unavailable")
        };
        let finish_us = publication_offset_us(start)?;
        ensure!(finish_us >= request_us, "mark clock moved backwards");
        let mut after = s.fallback;
        let outcome = match response {
            Err(reason) => reason,
            Ok(()) => {
                let target = 2 + usize::try_from(finish_us / 20_000)?;
                if s.select(target) {
                    after = target;
                    "scheduled"
                } else {
                    "late"
                }
            }
        };
        let _ = self
            .socket
            .send(format!("{outcome} {last_grain} {after}").as_bytes());
        Ok(Receipt {
            observed_hold: self.observe(last_grain, after, &cancel)?,
            last_grain,
            fallback_after: s.fallback,
            request_us,
            finish_us,
            after,
            outcome,
        })
    }
}

fn receive(socket: &UnixDatagram, last: u64, wait: Duration) -> Result<(), &'static str> {
    if wait.is_zero() {
        return Err("timeout");
    }
    let timeout = Timespec::try_from(wait).map_err(|_| "unavailable")?;
    let mut fds = [PollFd::new(socket, PollFlags::IN)];
    match poll(&mut fds, Some(&timeout)) {
        Ok(0) => return Err("timeout"),
        Ok(_) if fds[0].revents().contains(PollFlags::IN) => {}
        _ => return Err("unavailable"),
    }
    let mut bytes = [0; 32];
    let n = socket.recv(&mut bytes).map_err(|_| "unavailable")?;
    if bytes[..n] == *format!("mark {last}").as_bytes() {
        Ok(())
    } else {
        Err("invalid")
    }
}

#[test]
fn all_shards_freeze_one_turn_before_or_after_a_racing_command() {
    for first in 1..=39 {
        let s = Signal {
            holds: AtomicUsize::new(0),
            pictures: None,
            state: AtomicUsize::new(0),
            last: 124,
            lag: 2,
            fallback: 39,
        };
        for i in 1..=first {
            assert_eq!(s.sample(126 + i), i == 39);
        }
        let chosen = if first < 19 { 19 } else { 39 };
        assert_eq!(s.select(19), chosen == 19);
        assert!(!s.select(19));
        for i in 1..=42 {
            assert_eq!(s.capture(124 + i), i == chosen);
            if i > first {
                assert_eq!(s.sample(126 + i), i == chosen);
            }
        }
        assert!(!s.select(32));
        for camera in 0..8 {
            assert_eq!(s.held(), None);
            s.recorded(camera, camera != first % 8);
        }
        assert_eq!(s.held(), Some(255 ^ (1 << (first % 8))));
    }
}

#[test]
fn exact_mark_reply_is_bound_to_the_last_original() {
    for (message, expected) in [
        ("mark 123", Ok(())),
        ("mark 122", Err("invalid")),
        ("mark 123\n", Err("invalid")),
        ("mark 123                             ", Err("invalid")),
    ] {
        let (a, b) = UnixDatagram::pair().unwrap();
        a.send(message.as_bytes()).unwrap();
        assert_eq!(receive(&b, 123, Duration::from_millis(20)), expected);
    }
}
