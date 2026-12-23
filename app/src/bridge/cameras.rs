//! Read-only camera confidence path. Sample before the capture delay, not
//! the delayed buses. No storage read, subscription or edit capability.
use super::{Encoder, control};
use anyhow::{Context, Result, ensure};
use replay_mxl::{BYTES, FlowId, PROXY_BYTES, ProxyPair, ProxyReader, Reader};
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
    #[serde(default)]
    input_sources: [Option<String>; 2],
    capture_lag: u64,
    #[serde(default)]
    publication_offset: u64,
    delay: usize,
}

impl Clock {
    fn read(session: &Path) -> Result<Self> {
        Ok(serde_json::from_str(&control::send(session, "status")?)?)
    }

    fn lookback(&self, current: bool) -> u64 {
        // Internal writers have already published at next-1. External
        // producers get one full period, independent of HQ ingest slack.
        u64::from(self.capture_lag != 0 && !current)
    }

    fn index(&self, current: bool) -> Result<u64> {
        self.next
            .checked_sub(1)
            .and_then(|t| t.checked_sub(self.lookback(current)))
            .and_then(|source| self.epoch.checked_add(source))
            .filter(|n| *n <= replay_mxl::MAX_CLOCK_INDEX)
            .context("no camera tick yet")
    }
}

struct Attachment {
    epoch: u64,
    request: String,
    flows: [Option<String>; 2],
    sources: [Option<String>; 2],
    readers: Vec<Input>,
    proxies: Option<[String; 2]>,
}

enum Input {
    Production(Reader),
    Proxy(ProxyReader),
}

fn parse_request(request: &str, clock: &Clock) -> Result<(String, Option<[String; 2]>)> {
    let Some(args) = request
        .strip_prefix("cameras-proxy ")
        .or_else(|| request.strip_prefix("cameras-current "))
        .or_else(|| request.strip_prefix("cameras-current-wait "))
    else {
        ensure!(
            request == "cameras" || request.starts_with("cameras /dev/shm/"),
            "expected read-only camera request"
        );
        return Ok((request.into(), None));
    };
    let mut fields = args.splitn(3, ' ');
    let a = fields.next().context("missing A")?;
    let b = fields.next().context("missing B")?;
    let path = fields.next().context("missing proxy domain")?;
    ensure!(
        clock.cameras == 2 && clock.capture_lag > 0 && path.starts_with("/dev/shm/") && a != b,
        "expected two external proxy Flows"
    );
    for id in [a, b] {
        FlowId::parse(id)?;
        ensure!(
            !clock.input_flows.iter().flatten().any(|f| f == id)
                && ![control::SOURCE, control::SOURCE_B].contains(&id),
            "proxy identity collision"
        );
    }
    Ok((format!("cameras {path}"), Some([a.into(), b.into()])))
}

impl Attachment {
    fn open(session: &Path, request: &str, clock: &Clock) -> Result<Self> {
        let (path, proxies) = parse_request(request, clock)?;
        let domain = domain(session, &path, clock.capture_lag)?;
        let mut readers = Vec::new();
        for (i, flow) in clock.input_flows.iter().take(clock.cameras).enumerate() {
            let id = FlowId::parse(flow.as_deref().context("missing input Flow")?)?;
            readers.push(if let Some(p) = &proxies {
                let source = clock.input_sources[i]
                    .as_deref()
                    .context("production Flow has no Source for pairing")?;
                ensure!(
                    !p.iter().any(|f| f == source)
                        && !clock.input_flows.iter().flatten().any(|f| f == source),
                    "production Source collides with a Flow"
                );
                let pair = ProxyPair::new(source, id.text(), &p[i])?;
                Input::Proxy(ProxyReader::new(&domain, pair)?)
            } else {
                let reader = Reader::new(&domain, id.text())?;
                ensure!(
                    reader.source_id()?.as_ref().map(FlowId::text)
                        == clock.input_sources[i].as_deref()
                        && replay_mxl::publication_offset(reader.definition())?
                            == clock.publication_offset,
                    "production Source or timing differs from recorder"
                );
                Input::Production(reader)
            });
        }
        let check = Clock::read(session)?;
        ensure!(
            check.epoch == clock.epoch
                && check.input_flows == clock.input_flows
                && check.input_sources == clock.input_sources,
            "session changed during camera attach"
        );
        Ok(Self {
            epoch: clock.epoch,
            request: request.to_owned(),
            flows: clock.input_flows.clone(),
            sources: clock.input_sources.clone(),
            readers,
            proxies,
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
        let clock = Clock::read(session)?;
        ensure!(
            matches!(clock.cameras, 1 | 2)
                && clock.input_flows[0].is_some()
                && clock.input_flows[1].is_some() == (clock.cameras == 2)
                && clock.input_flows[0] != clock.input_flows[1],
            "invalid camera configuration"
        );
        // Only dedicated, zero-offset proxy readers can opt out of
        // the extra external tick. Never retry on an older index.
        let wait = request.starts_with("cameras-current-wait ");
        let current = wait || request.starts_with("cameras-current ");
        let index = clock.index(current)?;
        if self
            .attachment
            .as_ref()
            .is_none_or(|a| a.epoch != clock.epoch)
        {
            self.attachment = None;
            let a = Attachment::open(session, request, &clock)?;
            let bytes = if a.proxies.is_some() {
                PROXY_BYTES
            } else {
                BYTES
            };
            self.frames = (0..clock.cameras).map(|_| vec![0; bytes]).collect();
            self.attachment = Some(a);
        }
        let a = self.attachment.as_mut().unwrap();
        ensure!(
            a.request == request
                && a.flows == clock.input_flows
                && a.sources == clock.input_sources,
            "camera identity changed"
        );
        let mut present = [false; 2];
        for (i, r) in a.readers.iter_mut().enumerate() {
            present[i] = match r {
                Input::Production(r) => r.try_read(index, &mut self.frames[i])?,
                Input::Proxy(r) if wait => {
                    // Each reader gets only what remains of the same
                    // source-relative budget, including recorder service.
                    let left = 12_000u64.saturating_sub(replay_mxl::publication_offset_us(index)?);
                    r.read_for(
                        index,
                        &mut self.frames[i],
                        std::time::Duration::from_micros(left),
                    )?
                }
                Input::Proxy(r) => r.try_read(index, &mut self.frames[i])?,
            };
        }
        let images = self.encoder.images(&mut self.frames, present)?;
        let service = start.elapsed().as_micros();
        let boundary = replay_mxl::publication_offset_us(index)?;
        let report = serde_json::to_vec(&serde_json::json!({
            "schema":"replay-cameras-1","epoch":clock.epoch,"grain":index,
            "sources":&[control::SOURCE,control::SOURCE_B][..clock.cameras],
            "input_sources":&clock.input_sources[..clock.cameras],
            "flows":&clock.input_flows[..clock.cameras],
            "proxy_flows":a.proxies,
            "publication_offset":clock.publication_offset,
            "delay":clock.delay,"capture_lag":clock.capture_lag,"lookback":clock.lookback(current),"current":current,
            "next":clock.next,"wait_until_us":if wait{12_000}else{0},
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
        input_sources: [None, None],
        capture_lag: 3,
        publication_offset: 0,
        delay: 1500,
    };
    assert_eq!(clock.index(false).unwrap(), 102);
    assert_eq!(clock.index(true).unwrap(), 103);
    clock.capture_lag = 1;
    assert_eq!(clock.index(false).unwrap(), 102);
    clock.next = 1;
    assert!(clock.index(false).is_err());
    assert_eq!(clock.index(true).unwrap(), 100);
    clock.next = 3;
    assert_eq!(clock.index(false).unwrap(), 101);
    clock.capture_lag = 0;
    assert_eq!(clock.index(false).unwrap(), 102);
    assert!(domain(Path::new("/dev/shm/example"), "cameras", 1).is_err());
    assert!(domain(Path::new("/dev/shm/example"), "pictures", 0).is_err());
}
