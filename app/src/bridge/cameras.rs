//! Read-only camera confidence path. Sample before the capture delay, not
//! the delayed buses. No storage read, subscription or edit capability.
use super::{Encoder, control};
use anyhow::{Context, Result, ensure};
use replay_mxl::{BYTES, FlowId, Reader};
use replay_processing::proxy::Packet;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(serde::Deserialize)]
struct Clock {
    epoch: u64,
    next: u64,
    cameras: usize,
    input_flows: [Option<String>; 2],
    capture_lag: u64,
    delay: usize,
}

impl Clock {
    fn read(session: &Path) -> Result<Self> {
        Ok(serde_json::from_str(&control::send(session, "status")?)?)
    }

    fn lookback(&self) -> u64 {
        // Internal writers have already published at next-1. External
        // producers get one full period, independent of HQ ingest slack.
        u64::from(self.capture_lag != 0)
    }

    fn index(&self) -> Result<u64> {
        self.next
            .checked_sub(1)
            .and_then(|t| t.checked_sub(self.lookback()))
            .and_then(|source| self.epoch.checked_add(source))
            .filter(|n| *n <= replay_mxl::MAX_CLOCK_INDEX)
            .context("no camera tick yet")
    }
}

struct Attachment {
    epoch: u64,
    request: String,
    flows: [Option<String>; 2],
    readers: Vec<Reader>,
}

impl Attachment {
    fn open(session: &Path, request: &str, clock: &Clock) -> Result<Self> {
        let domain = domain(session, request, clock.capture_lag)?;
        let mut readers = Vec::new();
        for flow in clock.input_flows.iter().take(clock.cameras) {
            let id = FlowId::parse(flow.as_deref().context("missing input Flow")?)?;
            readers.push(Reader::new(&domain, id.text())?);
        }
        let check = Clock::read(session)?;
        ensure!(
            check.epoch == clock.epoch && check.input_flows == clock.input_flows,
            "session changed during camera attach"
        );
        Ok(Self {
            epoch: clock.epoch,
            request: request.to_owned(),
            flows: clock.input_flows.clone(),
            readers,
        })
    }
}

fn domain(session: &Path, request: &str, lag: u64) -> Result<PathBuf> {
    if lag == 0 {
        ensure!(
            request == "cameras",
            "internal cameras require the session domain"
        );
        return Ok(session.join("domain"));
    }
    let path = request
        .strip_prefix("cameras ")
        .context("external cameras require their MXL input domain")?;
    let domain = replay_app::shm::external_domain(Path::new(path))?;
    let session = session.canonicalize()?;
    ensure!(
        !domain.starts_with(&session) && !session.starts_with(&domain),
        "expected separate MXL input domain"
    );
    Ok(domain)
}

pub(super) struct Cameras {
    encoder: Encoder,
    attachment: Option<Attachment>,
    frames: Vec<Vec<u8>>,
}

impl Cameras {
    pub fn new(encoder: Encoder) -> Self {
        Self {
            encoder,
            attachment: None,
            frames: vec![],
        }
    }

    pub fn sample(&mut self, session: &Path, request: &str) -> Result<Packet> {
        let start = Instant::now();
        ensure!(
            request == "cameras" || request.starts_with("cameras /dev/shm/"),
            "expected read-only camera request"
        );
        let clock = Clock::read(session)?;
        ensure!(
            matches!(clock.cameras, 1 | 2)
                && clock.input_flows[0].is_some()
                && clock.input_flows[1].is_some() == (clock.cameras == 2)
                && clock.input_flows[0] != clock.input_flows[1],
            "invalid camera configuration"
        );
        let index = clock.index()?;
        if self
            .attachment
            .as_ref()
            .is_none_or(|a| a.epoch != clock.epoch)
        {
            self.attachment = None;
            self.frames.resize_with(clock.cameras, || vec![0; BYTES]);
            self.attachment = Some(Attachment::open(session, request, &clock)?);
        }
        let a = self.attachment.as_mut().unwrap();
        ensure!(
            a.request == request && a.flows == clock.input_flows,
            "camera identity changed"
        );
        let mut present = [false; 2];
        for (i, r) in a.readers.iter_mut().enumerate() {
            present[i] = r.try_read(index, &mut self.frames[i])?;
        }
        let images = self.encoder.images(&mut self.frames, present)?;
        let service = start.elapsed().as_micros();
        let boundary = replay_mxl::publication_offset_us(index)?;
        let report = serde_json::to_vec(&serde_json::json!({
            "schema":"replay-cameras-1","epoch":clock.epoch,"grain":index,
            "sources":&[control::SOURCE,control::SOURCE_B][..clock.cameras],
            "flows":&clock.input_flows[..clock.cameras],
            "delay":clock.delay,"capture_lag":clock.capture_lag,"lookback":clock.lookback(),
            "next":clock.next,
            "timing":{"service_us":service,"boundary_us":boundary}
        }))?;
        Ok(Packet { report, images })
    }
}

#[test]
fn camera_boundary_is_independent_of_feed_delay_and_extra_recording_lag() {
    let mut clock = Clock {
        epoch: 100,
        next: 4,
        cameras: 1,
        input_flows: [None, None],
        capture_lag: 3,
        delay: 1500,
    };
    assert_eq!(clock.index().unwrap(), 102);
    clock.capture_lag = 1;
    assert_eq!(clock.index().unwrap(), 102);
    clock.next = 1;
    assert!(clock.index().is_err());
    clock.next = 3;
    assert_eq!(clock.index().unwrap(), 101);
    clock.capture_lag = 0;
    assert_eq!(clock.index().unwrap(), 102);
    assert!(domain(Path::new("/dev/shm/example"), "cameras", 1).is_err());
    assert!(domain(Path::new("/dev/shm/example"), "pictures", 0).is_err());
}
