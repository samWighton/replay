use super::*;
use std::{cell::Cell, net::Shutdown};

const EDIT: &[u8] = b"@100 before 55 clear-current preview 53";

impl Remote {
    // A single byte proves the remote bridge started its reply. Cut the
    // socket before a receipt can be decoded, without racing the write.
    pub(crate) fn lose_roll_reply(&self, command: &str) -> Result<()> {
        ensure!(command.contains(" play-cue 2 --") && !command.contains('\n'));
        let link = self
            .control
            .lock()
            .unwrap()
            .take()
            .context("no Preview link")?;
        let mut tx = Transaction {
            stream: &link.stream,
            end: Instant::now() + EXCHANGE,
            now: &Instant::now,
        };
        tx.write_all(format!("{command}\n").as_bytes())?;
        tx.read_exact(&mut [0; 1])?;
        link.stream.shutdown(Shutdown::Both)?;
        Ok(())
    }

    pub(crate) fn interrupt_pictures(&self) -> Result<()> {
        let channel = self.pictures.lock().unwrap();
        channel
            .as_ref()
            .context("pictures not connected")?
            .stream
            .shutdown(Shutdown::Both)?;
        Ok(())
    }
}

fn reply(report: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    Packet {
        report: report.to_vec(),
        ..Packet::default()
    }
    .write(&mut bytes)
    .unwrap();
    bytes
}

// Preload replies and half-close: no thread, child process or wall clock.
fn script(bytes: &[u8]) -> (Link<()>, UnixStream) {
    let (stream, mut peer) = UnixStream::pair().unwrap();
    peer.write_all(bytes).unwrap();
    peer.shutdown(Shutdown::Write).unwrap();
    peer.set_nonblocking(true).unwrap();
    (Link { stream, _child: () }, peer)
}

fn sent(mut peer: UnixStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    // Closing with unread reply bytes can reset the peer instead of giving
    // EOF. A leaked client socket would give WouldBlock in either case.
    if let Err(error) = peer.read_to_end(&mut bytes) {
        assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    }
    bytes
}

fn assert_timeout(result: Result<Vec<Packet>>) {
    let error = result.err().expect("expected deadline failure");
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::TimedOut
    );
}

#[test]
fn lost_or_truncated_edit_is_sent_once_and_only_a_new_probe_reconnects() {
    let receipt = reply(br#"{"at":33,"removed":1}"#);
    let start = Instant::now();
    for cut in [0, 3, receipt.len() - 1] {
        let (link, peer) = script(&receipt[..cut]);
        let channel = Mutex::new(Some(link));
        let result = Remote::batch(
            &channel,
            "preview",
            &[EDIT],
            || panic!("must not reconnect to resend an edit"),
            &|| start,
        );
        let error = result.err().expect("truncated reply");
        let detail = format!("{error:#}");
        assert!(detail.contains("existing preview SSH link"));
        assert!(detail.contains("SSH bridge reply"));
        assert!(!detail.contains("clear-current"));
        assert!(channel.try_lock().unwrap().is_none());
        assert_eq!(sent(peer), [EDIT, b"\n"].concat());

        let report = include_bytes!("../../monitor-example.json");
        let (link, peer) = script(&reply(report));
        let packets =
            Remote::batch(&channel, "preview", &[b"monitor"], || Ok(link), &|| start).unwrap();
        assert_eq!(packets[0].report, report);
        assert!(channel.try_lock().unwrap().is_some());
        drop(channel);
        assert_eq!(sent(peer), b"monitor\n");
    }
}

#[test]
fn expired_open_never_sends_the_edit() {
    let start = Instant::now();
    let clock = Cell::new(start);
    let (link, peer) = script(&[]);
    let channel = Mutex::new(None);
    assert_timeout(Remote::batch(
        &channel,
        "preview",
        &[EDIT],
        || {
            clock.set(start + CONNECT);
            Ok(link)
        },
        &|| clock.get(),
    ));
    assert!(channel.try_lock().unwrap().is_none());
    assert!(sent(peer).is_empty());
}

#[test]
fn incremental_progress_does_not_renew_the_deadline() {
    let clock = Cell::new(Instant::now());
    let (link, peer) = script(&reply(b"accepted"));
    let channel = Mutex::new(Some(link));
    // Each operation is fast enough in isolation. The full reply isn't.
    assert_timeout(Remote::batch(
        &channel,
        "preview",
        &[EDIT],
        || unreachable!(),
        &|| {
            let now = clock.get();
            clock.set(now + EXCHANGE / 4);
            now
        },
    ));
    assert!(channel.try_lock().unwrap().is_none());
    assert_eq!(sent(peer), [EDIT, b"\n"].concat());
}

#[test]
fn four_review_replies_share_one_budget() {
    let lines: &[&[u8]] = &[b"a", b"b", b"c", b"d"];
    for step in [Duration::ZERO, EXCHANGE / 12] {
        let clock = Cell::new(Instant::now());
        let (link, peer) = script(&reply(b"pair").repeat(4));
        let channel = Mutex::new(Some(link));
        let result = Remote::batch(&channel, "review", lines, || unreachable!(), &|| {
            let now = clock.get();
            clock.set(now + step);
            now
        });
        if step.is_zero() {
            assert_eq!(result.unwrap().len(), 4);
        } else {
            assert_timeout(result);
            assert!(channel.try_lock().unwrap().is_none());
        }
        drop(channel);
        assert_eq!(sent(peer), b"a\nb\nc\nd\n");
    }
}
