//! One queued proxy input per worker. A newer Grain can replace an
//! expired offer until the worker takes ownership. An in-progress
//! render is never touched. The HQ publisher only tries the lock.
use super::Offer;
use anyhow::{Result, ensure};
use std::sync::{
    Arc, Mutex, TryLockError,
    mpsc::{self, Receiver, SyncSender},
};

type Slot = Arc<Mutex<Option<Offer>>>;

pub(in crate::mxl) struct Writer {
    slot: Slot,
    wake: SyncSender<()>,
}
pub(super) struct Reader {
    slot: Slot,
    ready: Receiver<()>,
}

pub(super) fn channel() -> (Writer, Reader) {
    let slot = Arc::new(Mutex::new(None));
    let (wake, ready) = mpsc::sync_channel(1);
    (
        Writer {
            slot: slot.clone(),
            wake,
        },
        Reader { slot, ready },
    )
}

pub(super) enum Status {
    Accepted,
    Expired(u64),
    Busy,
}

impl Writer {
    pub(super) fn send(&self, offer: Offer) -> Result<Status> {
        ensure!(
            Arc::strong_count(&self.slot) > 1,
            "proxy worker disconnected"
        );
        let mut slot = match self.slot.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Ok(Status::Busy),
            Err(TryLockError::Poisoned(_)) => anyhow::bail!("proxy handoff poisoned"),
        };
        if let Some(previous) = slot.as_ref() {
            ensure!(previous.index < offer.index, "proxy handoff out of order");
        }
        if let Some(old) = slot.replace(offer) {
            // The existing wake token is either queued or in the hands
            // of a reader which has yet to take the slot.
            return Ok(Status::Expired(old.index));
        }
        drop(slot);
        self.wake
            .try_send(())
            .map_err(|_| anyhow::anyhow!("proxy wake failed"))?;
        Ok(Status::Accepted)
    }
}

impl Reader {
    pub fn receive(&self) -> Option<Offer> {
        self.ready.recv().ok()?;
        Some(self.slot.lock().unwrap().take().expect("empty proxy wake"))
    }
}

#[test]
fn replacement_releases_only_the_queued_offer_and_keeps_the_last_on_close() {
    let (tx, rx) = channel();
    let frames = [Arc::new(vec![1]), Arc::new(vec![2]), Arc::new(vec![3])];
    let input = |i: usize| Offer::new(i as u64, 0, &frames[i..=i]);
    assert!(matches!(tx.send(input(0)), Ok(Status::Accepted)));
    let active = rx.receive().unwrap();
    assert!(matches!(tx.send(input(1)), Ok(Status::Accepted)));
    assert!(matches!(tx.send(input(2)), Ok(Status::Expired(1))));
    assert_eq!(Arc::strong_count(&frames[1]), 1);
    assert_eq!(active.frame(0), [1]);
    drop(tx);
    assert_eq!(rx.receive().unwrap().frame(0), [3]);
    assert!(rx.receive().is_none());
}

#[test]
fn receiver_lock_never_blocks_the_publisher() {
    let (tx, rx) = channel();
    let locked = rx.slot.lock().unwrap();
    assert!(matches!(tx.send(Offer::new(1, 0, &[])), Ok(Status::Busy)));
    drop(locked);
    drop(rx);
    assert!(tx.send(Offer::new(2, 0, &[])).is_err());
}

#[test]
fn every_offer_is_consumed_replaced_or_refused_exactly_once() {
    const COUNT: usize = 20_000;
    let (tx, rx) = channel();
    let consumer = std::thread::spawn(move || {
        let mut received = Vec::new();
        while let Some(offer) = rx.receive() {
            received.push(usize::try_from(offer.index).unwrap());
        }
        received
    });
    let mut seen = [false; COUNT];
    for i in 0..COUNT {
        let lost = match tx.send(Offer::new(i as u64, 0, &[])).unwrap() {
            Status::Accepted => continue,
            Status::Busy => i,
            Status::Expired(index) => usize::try_from(index).unwrap(),
        };
        assert!(!std::mem::replace(&mut seen[lost], true));
    }
    drop(tx);
    let received = consumer.join().unwrap();
    assert!(!received.is_empty() && received.windows(2).all(|p| p[0] < p[1]));
    for i in received {
        assert!(!std::mem::replace(&mut seen[i], true));
    }
    assert!(seen.into_iter().all(|v| v));
}
