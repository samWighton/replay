//! A stalled monitor may lose offers. HQ owns the input clock and never
//! waits for an encoding worker or reuses bytes still on loan.
use super::{CAMERAS, Source};
#[path = "latest.rs"]
mod latest;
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
    rx: Input,
    next: Option<Offer>,
}
enum Input {
    Queue(Receiver<Offer>),
    Latest(latest::Reader),
}
pub(super) enum Output {
    Queue(SyncSender<Offer>),
    Latest(latest::Writer),
}
pub(super) type Split = Vec<Output>;

pub(super) fn channels(count: usize, latest: bool) -> (Split, Vec<super::proxies::Feed>) {
    (0..count)
        .map(|_| {
            let (tx, rx) = if latest {
                let (tx, rx) = latest::channel();
                (Output::Latest(tx), Input::Latest(rx))
            } else {
                let (tx, rx) = sync_channel(1);
                (Output::Queue(tx), Input::Queue(rx))
            };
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_us: Option<u64>,
}
impl Slip {
    pub fn parse(value: &str, count: usize) -> Result<Self> {
        let mut parts = value.split(':');
        let camera = parts.next().unwrap_or("").as_bytes();
        ensure!(matches!(camera, [b'A'..=b'H']), "expected camera A–H");
        let source = parts.next().unwrap_or("").parse()?;
        let value = parts.next().unwrap_or("");
        let (ticks, start_us) = if let Some(us) = value.strip_suffix("us") {
            let us = us.parse()?;
            ensure!(
                (1..20_000).contains(&us),
                "expected a render start of 1–19999 us"
            );
            (0, Some(us))
        } else {
            let ticks = value.parse()?;
            ensure!((1..=25).contains(&ticks), "expected 1–25 ticks");
            (ticks, None)
        };
        ensure!(
            parts.next().is_none() && source < count,
            "expected --proxy-slip CAMERA:SOURCE:TICKS or CAMERA:SOURCE:STARTus"
        );
        Ok(Self {
            camera: usize::from(camera[0] - b'A'),
            source,
            ticks,
            start_us,
        })
    }
}

impl Inbox {
    // A future offer proves the current one was omitted. Closing the
    // sender resolves trailing gaps even when no further picture arrives.
    pub fn receive(&mut self, index: u64, first: usize, width: usize) -> Result<Option<Offer>> {
        if self.next.is_none() {
            self.next = match &self.rx {
                Input::Queue(rx) => rx.recv().ok(),
                Input::Latest(rx) => rx.receive(),
            };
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
        "E:0:0us",
        "E:0:20000us",
        "E:0:us",
        "E:0:1us:2",
        "H:100:2",
        "I:1:2",
        "AB:1:2",
        "G:2:26",
        "G:2:0",
        "A:0:1:2",
        "A::1",
    ] {
        assert!(Slip::parse(invalid, 100).is_err());
    }
    let s = Slip::parse("H:99:25", 100).unwrap();
    assert_eq!((s.camera, s.source, s.ticks), (7, 99, 25));
    assert_eq!(s.start_us, None);
    let delay = Slip::parse("E:0:12000us", 100).unwrap();
    assert_eq!(
        (delay.camera, delay.source, delay.ticks, delay.start_us),
        (4, 0, 0, Some(12000))
    );
}

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(super) struct Loss {
    pub superseded: u8,
    pub busy: u8,
    pub full: u8,
    pub borrowed: u8,
    pub expired: u8,
}
impl Loss {
    pub fn mask(self) -> u8 {
        self.full | self.borrowed | self.expired | self.superseded | self.busy
    }
    pub fn merge(&mut self, other: Self) {
        self.superseded |= other.superseded;
        self.busy |= other.busy;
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
    previous: &mut [Loss],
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
        let offer = Offer::new(index, camera, frames);
        match tx {
            Output::Latest(sender) => match sender.send(offer)? {
                latest::Status::Accepted => {}
                latest::Status::Busy => loss.busy |= group,
                latest::Status::Expired(old) => {
                    let age = usize::try_from(index - old)?;
                    let tick = previous
                        .len()
                        .checked_sub(age)
                        .ok_or_else(|| anyhow::anyhow!("proxy before epoch"))?;
                    previous[tick].superseded |= group;
                }
            },
            Output::Queue(tx) => match tx.try_send(offer) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => loss.full |= group,
                Err(TrySendError::Disconnected(_)) => {
                    anyhow::bail!("proxy worker disconnected at {index}")
                }
            },
        }
    }
    Ok(loss)
}

#[test]
fn pressure_and_leases_do_not_cross_angle_boundaries() {
    let mut bank = vec![Arc::new(vec![4]), Arc::new(vec![5])];
    let (tx, mut feeds) = channels(2, false);
    let [
        super::proxies::Feed::Shared(a),
        super::proxies::Feed::Shared(b),
    ] = feeds.as_mut_slice()
    else {
        panic!()
    };
    assert_eq!(send(&tx, 100, 4, &bank, 0, &mut []).unwrap().mask(), 0);
    let first = b.receive(100, 5, 1).unwrap().unwrap();
    assert_eq!(first.frame(0).as_ptr(), bank[1].as_ptr());
    drop(first);
    assert!(Arc::get_mut(&mut bank[1]).is_some());
    assert!(Arc::get_mut(&mut bank[0]).is_none());
    assert_eq!(send(&tx, 101, 4, &bank, 0, &mut []).unwrap().full, 16);
    assert!(b.receive(101, 5, 1).unwrap().is_some());
    let held = a.receive(100, 4, 1).unwrap().unwrap();
    assert_eq!(send(&tx, 102, 4, &bank, 16, &mut []).unwrap().borrowed, 16);
    assert!(b.receive(102, 5, 1).unwrap().is_some());
    drop(held);
    assert_eq!(send(&tx, 103, 4, &bank, 0, &mut []).unwrap().mask(), 0);
    drop(tx);
    for i in [101, 102] {
        assert!(a.receive(i, 4, 1).unwrap().is_none());
    }
    assert!(a.receive(103, 4, 1).unwrap().is_some());
    assert!(a.receive(104, 4, 1).unwrap().is_none());
    assert!(b.receive(104, 5, 1).is_err());
}

#[test]
fn newer_proxy_attributes_displacement_to_the_exact_prior_tick() {
    let (tx, mut feeds) = channels(1, true);
    let super::proxies::Feed::Shared(inbox) = &mut feeds[0] else {
        panic!()
    };
    let mut losses = [Loss::default(); 4];
    for i in 0..4 {
        let bank = vec![Arc::new(vec![u8::try_from(i).unwrap()])];
        losses[i] = send(
            &tx,
            700 + i as u64,
            5,
            &bank,
            if i == 1 { 32 } else { 0 },
            &mut losses[..i],
        )
        .unwrap();
    }
    assert_eq!(losses[0].superseded, 32);
    assert_eq!(losses[1].borrowed, 32);
    assert_eq!(losses[2].superseded, 32);
    assert_eq!(losses[3].mask(), 0);
    drop(tx);
    for i in 700..703 {
        assert!(inbox.receive(i, 5, 1).unwrap().is_none());
    }
    assert_eq!(inbox.receive(703, 5, 1).unwrap().unwrap().frame(0), [3]);
    assert!(inbox.receive(704, 5, 1).unwrap().is_none());
}
