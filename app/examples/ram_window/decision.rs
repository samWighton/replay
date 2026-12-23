//! One optional, local decision on a preflighted edit. The controller
//! owns the listening path. The timed capture path never touches it.
use super::Proposal;
use anyhow::{Result, ensure};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{os::unix::net::UnixDatagram, path::Path, time::Duration};

pub(super) struct Controller {
    socket: UnixDatagram,
    _directory: tempfile::TempDir,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reply {
    Take,
    Keep,
    Timeout,
    Invalid,
    Unavailable,
}

impl Controller {
    pub fn open(path: &Path, proposal: Proposal) -> Result<Self> {
        ensure!(proposal.notice > 0, "external recut needs positive notice");
        ensure!(
            path.is_absolute(),
            "expected absolute local controller path"
        );
        let directory = tempfile::Builder::new()
            .prefix("replay-decision-")
            .tempdir()?;
        let socket = UnixDatagram::bind(directory.path().join("reply"))?;
        socket.set_nonblocking(true)?;
        socket.connect(path)?;
        Ok(Self {
            socket,
            _directory: directory,
        })
    }

    pub fn ask(
        &self,
        proposal: Proposal,
        tick: u64,
        held: u8,
        comparison: Option<(&super::super::samples::Comparison, u64)>,
    ) -> Reply {
        let dispatch = tick + proposal.notice;
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let mono = t.tv_sec.cast_unsigned() * 1_000_000 + t.tv_nsec.cast_unsigned() / 1000;
        let Ok(remaining) = replay_mxl::until(dispatch) else {
            return Reply::Unavailable;
        };
        let mut request = serde_json::json!({
            "held":held,
            "deadline_mono_us":u128::from(mono)+remaining.as_micros(),
            "entry":proposal.entry,
            "outputs":proposal.outputs,
            "dispatch_grain":dispatch,
            "first_change":proposal.first_change,
            "previous":proposal.previous.edit(),
            "previous_second":proposal.previous.second_cut(),
            "requested":proposal.replacement.edit(),
            "requested_second":proposal.replacement.second_cut(),
        });
        if let Some((pair, output)) = comparison {
            request["comparison"] = pair.packet(output);
        }
        if self.socket.send(request.to_string().as_bytes()).is_err() {
            return Reply::Unavailable;
        }
        match replay_mxl::until(dispatch) {
            Ok(remaining) => self.receive(dispatch, remaining),
            Err(_) => Reply::Unavailable,
        }
    }

    pub fn confirm(&self, dispatch: u64, outcome: &str) {
        // Loss of an acknowledgement must never reopen admission.
        let _ = self.socket.send(format!("{outcome} {dispatch}").as_bytes());
    }

    pub fn feedback(&self, packet: &serde_json::Value) {
        let _ = self.socket.send(packet.to_string().as_bytes());
    }

    fn receive(&self, dispatch: u64, remaining: Duration) -> Reply {
        if remaining.is_zero() {
            return Reply::Timeout;
        }
        // Keep both directions nonblocking. A socket receive timeout
        // can overshoot by several video frames on a long decision.
        let Ok(timeout) = Timespec::try_from(remaining) else {
            return Reply::Unavailable;
        };
        let mut fds = [PollFd::new(&self.socket, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Reply::Timeout,
            Ok(_) if fds[0].revents().contains(PollFlags::IN) => {}
            _ => return Reply::Unavailable,
        }
        // Longer than any canonical reply, so a truncated datagram
        // cannot turn a malformed message into a valid decision.
        let mut bytes = [0; 32];
        match self.socket.recv(&mut bytes) {
            Ok(n) if &bytes[..n] == format!("take {dispatch}").as_bytes() => Reply::Take,
            Ok(n) if &bytes[..n] == format!("keep {dispatch}").as_bytes() => Reply::Keep,
            Ok(_) => Reply::Invalid,
            Err(_) => Reply::Unavailable,
        }
    }
}

#[test]
fn only_one_exact_datagram_for_this_dispatch_can_take_the_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("operator");
    let peer = UnixDatagram::bind(&path).unwrap();
    let mut proposal = super::example();
    proposal.notice = 0;
    assert!(Controller::open(&path, proposal).is_err());
    proposal.notice = 25;
    for (message, expected) in [
        ("take 500", Reply::Take),
        ("keep 500", Reply::Keep),
        ("take 499", Reply::Invalid),
        ("take 0500", Reply::Invalid),
        ("take 500\n", Reply::Invalid),
        ("take 500                          ", Reply::Invalid),
        ("", Reply::Invalid),
    ] {
        let c = Controller::open(&path, proposal).unwrap();
        let reply = c.socket.local_addr().unwrap();
        peer.send_to_addr(message.as_bytes(), &reply).unwrap();
        peer.send_to_addr(b"take 500", &reply).unwrap();
        assert_eq!(c.receive(500, Duration::from_millis(50)), expected);
        drop(c);
        assert!(!reply.as_pathname().unwrap().exists());
    }
    let c = Controller::open(&path, proposal).unwrap();
    assert_eq!(c.receive(500, Duration::ZERO), Reply::Timeout);
    assert_eq!(c.receive(500, Duration::from_millis(2)), Reply::Timeout);
    assert!(path.exists());
}
