//! A stalled monitor may lose offers. HQ owns the input clock and never
//! waits for an encoding worker or reuses bytes still on loan.
use super::{CAMERAS, Source};
use anyhow::{Result, ensure};
use std::sync::{
    Arc,
    mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
};

type Frame = Arc<Vec<u8>>;
pub(super) struct Offer {
    index: u64,
    first: usize,
    width: usize,
    // Only clone the Arc for angles this worker actually consumes.
    frames: [Option<Frame>; CAMERAS],
}
impl Offer {
    pub fn new(index: u64, first: usize, frames: &[Frame]) -> Self {
        Self {
            index,
            first,
            width: frames.len(),
            frames: std::array::from_fn(|i| frames.get(i).cloned()),
        }
    }
    pub fn frame(&self, i: usize) -> &[u8] {
        self.frames[i].as_deref().expect("missing offered camera")
    }
}
pub(super) struct Inbox {
    pub slip: Option<Slip>,
    rx: Receiver<Offer>,
    next: Option<Offer>,
}
pub(super) type Split = Vec<SyncSender<Offer>>;

pub(super) fn channels(count: usize) -> (Split, Vec<super::proxies::Feed>) {
    (0..count)
        .map(|_| {
            let (tx, rx) = sync_channel(1);
            (
                tx,
                super::proxies::Feed::Shared(Inbox {
                    rx,
                    next: None,
                    slip: None,
                }),
            )
        })
        .unzip()
}

#[derive(Clone, Copy, PartialEq, serde::Serialize)]
pub(crate) struct Slip {
    pub camera: usize,
    pub source: usize,
    pub ticks: u64,
}
impl Slip {
    pub fn parse(value: &str, count: usize) -> Result<Self> {
        let mut parts = value.split(':');
        let camera = parts.next().unwrap_or("").as_bytes();
        ensure!(matches!(camera, [b'A'..=b'H']), "expected camera A–H");
        let source = parts.next().unwrap_or("").parse()?;
        let ticks = parts.next().unwrap_or("").parse()?;
        ensure!(
            parts.next().is_none() && source < count && (1..=25).contains(&ticks),
            "expected --proxy-slip CAMERA:SOURCE:TICKS with 1–25 ticks"
        );
        Ok(Self {
            camera: usize::from(camera[0] - b'A'),
            source,
            ticks,
        })
    }
}

impl Inbox {
    // A future offer proves the current one was omitted. Closing the
    // sender resolves trailing gaps even when no further picture arrives.
    pub fn receive(&mut self, index: u64, first: usize, width: usize) -> Result<Option<Offer>> {
        if self.next.is_none() {
            self.next = self.rx.recv().ok();
        }
        let Some(next) = &self.next else {
            return Ok(None);
        };
        ensure!(
            next.first == first && next.width == width && next.index >= index,
            "wrong proxy handoff at {index}"
        );
        Ok(if next.index == index {
            self.next.take()
        } else {
            None
        })
    }
}

#[test]
fn injected_pause_must_be_bounded_and_address_an_existing_camera_turn() {
    for invalid in [
        "H:100:2", "I:1:2", "AB:1:2", "G:2:26", "G:2:0", "A:0:1:2", "A::1",
    ] {
        assert!(Slip::parse(invalid, 100).is_err());
    }
    let s = Slip::parse("H:99:25", 100).unwrap();
    assert_eq!((s.camera, s.source, s.ticks), (7, 99, 25));
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(super) struct Loss {
    pub full: u8,
    pub borrowed: u8,
    pub expired: u8,
}
impl Loss {
    pub fn mask(self) -> u8 {
        self.full | self.borrowed | self.expired
    }
    pub fn merge(&mut self, other: Self) {
        self.full |= other.full;
        self.borrowed |= other.borrowed;
        self.expired |= other.expired;
    }
}

pub(super) fn sparse(losses: &[Loss]) -> Vec<(usize, &Loss)> {
    losses
        .iter()
        .enumerate()
        .filter(|(_, l)| l.mask() != 0)
        .collect()
}
pub(super) fn mask(first: usize, width: usize) -> u8 {
    (first..first + width).fold(0, |m, id| m | (1 << id))
}

pub(super) fn send(
    split: &Split,
    index: u64,
    first: usize,
    source: &Source,
    leased: u8,
) -> Result<Loss> {
    let mut loss = Loss::default();
    if split.is_empty() {
        return Ok(loss);
    }
    let width = source.len() / split.len();
    for (i, (tx, frames)) in split.iter().zip(source.chunks_exact(width)).enumerate() {
        let camera = first + i * width;
        let group = mask(camera, width);
        if leased & group != 0 {
            loss.borrowed |= group;
            continue;
        }
        match tx.try_send(Offer::new(index, camera, frames)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => loss.full |= group,
            Err(TrySendError::Disconnected(_)) => {
                anyhow::bail!("proxy worker disconnected at {index}")
            }
        }
    }
    Ok(loss)
}

#[test]
fn pressure_and_leases_do_not_cross_angle_boundaries() {
    let mut bank = vec![Arc::new(vec![4]), Arc::new(vec![5])];
    let (tx, mut feeds) = channels(2);
    let [
        super::proxies::Feed::Shared(a),
        super::proxies::Feed::Shared(b),
    ] = feeds.as_mut_slice()
    else {
        panic!()
    };
    assert_eq!(send(&tx, 100, 4, &bank, 0).unwrap().mask(), 0);
    let first = b.receive(100, 5, 1).unwrap().unwrap();
    assert_eq!(first.frame(0).as_ptr(), bank[1].as_ptr());
    drop(first);
    assert!(Arc::get_mut(&mut bank[1]).is_some());
    assert!(Arc::get_mut(&mut bank[0]).is_none());
    assert_eq!(send(&tx, 101, 4, &bank, 0).unwrap().full, 16);
    assert!(b.receive(101, 5, 1).unwrap().is_some());
    let held = a.receive(100, 4, 1).unwrap().unwrap();
    assert_eq!(send(&tx, 102, 4, &bank, 16).unwrap().borrowed, 16);
    assert!(b.receive(102, 5, 1).unwrap().is_some());
    drop(held);
    assert_eq!(send(&tx, 103, 4, &bank, 0).unwrap().mask(), 0);
    drop(tx);
    for i in [101, 102] {
        assert!(a.receive(i, 4, 1).unwrap().is_none());
    }
    assert!(a.receive(103, 4, 1).unwrap().is_some());
    assert!(a.receive(104, 4, 1).unwrap().is_none());
    assert!(b.receive(104, 5, 1).is_err());
}
