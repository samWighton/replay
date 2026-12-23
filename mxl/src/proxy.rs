//! A reduced-resolution v210 Flow derived from one production Flow.
//! The Grain index is always the parent's source index, never conversion time.
use super::{Endpoint, FlowId, check, definition_for, replay_publish, replay_read};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub const PROXY_BYTES: usize = 896 * 180;
pub(super) const OFFSET: &str = "replay:publication-offset-ticks";

/// Local timing contract, not an MXL clock adjustment. Untagged writers
/// publish against the original source boundary.
pub fn publication_offset(def: &serde_json::Value) -> Result<u64> {
    let Some(tag) = def["tags"].get(OFFSET) else {
        return Ok(0);
    };
    let Some([value]) = tag.as_array().map(Vec::as_slice) else {
        anyhow::bail!("invalid publication offset")
    };
    let Some(text) = value.as_str() else {
        anyhow::bail!("invalid publication offset")
    };
    let offset = text.parse::<u64>()?;
    ensure!(offset.to_string() == text, "invalid publication offset");
    Ok(offset)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProxyPair {
    source: FlowId,
    production: FlowId,
    proxy: FlowId,
}

impl ProxyPair {
    pub fn new(source: &str, production: &str, proxy: &str) -> Result<Self> {
        ensure!(
            source != production && production != proxy && source != proxy,
            "expected distinct Source and Flow IDs"
        );
        Ok(Self {
            source: FlowId::parse(source)?,
            production: FlowId::parse(production)?,
            proxy: FlowId::parse(proxy)?,
        })
    }

    /// Publish the full-size partner with the same Source identity.
    pub fn production_writer(self, domain: &Path) -> Result<super::Writer> {
        self.delayed_writer(domain, 0)
    }

    /// Publish at source boundary + offset, retaining the source index.
    pub fn delayed_writer(self, domain: &Path, offset: u64) -> Result<super::Writer> {
        let flow = self.production.text();
        let mut def = super::video_definition(flow);
        def["source_id"] = json!(self.source.text());
        if offset != 0 {
            def["tags"][OFFSET] = json!([offset.to_string()]);
        }
        let ep = Endpoint::open(domain, flow, Some(def))?;
        let actual = ep.definition(flow, 1920, 1080)?;
        ensure!(
            actual["source_id"] == self.source.text() && publication_offset(&actual)? == offset,
            "unexpected production Source"
        );
        Ok(super::Writer(ep))
    }

    fn check(self, ep: &Endpoint) -> Result<()> {
        let def = ep.definition(self.proxy.text(), 320, 180)?;
        ensure!(
            def["source_id"] == self.source.text()
                && def["parents"] == json!([self.production.text()])
                && publication_offset(&def)? == 0,
            "unexpected proxy Source, production parent or publication offset"
        );
        Ok(())
    }
}

pub struct ProxyWriter(Endpoint);
pub struct ProxyReader(Endpoint);

impl ProxyWriter {
    pub fn new(domain: &Path, pair: ProxyPair) -> Result<Self> {
        let flow = pair.proxy.text();
        let mut def = definition_for(flow, 320, 180);
        def["source_id"] = json!(pair.source.text());
        def["parents"] = json!([pair.production.text()]);
        def["description"] = json!("Replay camera proxy");
        let ep = Endpoint::open_video(domain, flow, Some(def), true)?;
        pair.check(&ep)?;
        Ok(Self(ep))
    }

    pub fn publish(&mut self, index: u64, frame: &[u8]) -> Result<()> {
        ensure!(
            index <= super::MAX_CLOCK_INDEX && frame.len() == PROXY_BYTES,
            "invalid proxy Grain"
        );
        // SAFETY: the bridge checks payload size and copies the slice synchronously.
        check(unsafe { replay_publish(&mut self.0, index, frame.as_ptr(), frame.len()) })
    }
}

/// What the exact-index copy observed. A pending read can return before
/// the caller's cutoff. None of these statuses establishes permanent loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxySample {
    Complete,
    Empty,
    Pending,
    /// Producer marked the Grain invalid.
    Rejected,
    Expired,
    WrongIndex,
    BadLayout,
    Incomplete,
    PostCopy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyObservation {
    pub status: ProxySample,
    pub rechecked_slices: bool,
}

impl ProxyReader {
    pub fn new(domain: &Path, pair: ProxyPair) -> Result<Self> {
        let ep = Endpoint::open_video(domain, pair.proxy.text(), None, true)?;
        pair.check(&ep)?;
        Ok(Self(ep))
    }

    /// False means no exact complete picture. Discard the buffer in that case.
    pub fn try_read(&mut self, index: u64, frame: &mut [u8]) -> Result<bool> {
        self.read_for(index, frame, Duration::ZERO)
    }

    /// Compare an exact, complete proxy Grain, including row padding.
    /// Nonblocking. Missing, recycled or unequal pictures fail the check.
    pub fn verify(&mut self, index: u64, expected: &[u8]) -> Result<()> {
        ensure!(
            index <= super::MAX_CLOCK_INDEX && expected.len() == PROXY_BYTES,
            "invalid proxy comparison"
        );
        self.0.compare(index, expected)
    }

    /// Give a pending proxy at most one period of wait budget. Zero
    /// samples immediately. A timeout does not imply permanent loss.
    /// The copy, validation and scheduling overhead are additional.
    pub fn read_for(&mut self, index: u64, frame: &mut [u8], budget: Duration) -> Result<bool> {
        Ok(self.sample_for(index, frame, budget)? == ProxySample::Complete)
    }

    /// As `read_for`, with the final bridge status from the same call.
    /// Only `Complete` makes the supplied frame usable.
    pub fn sample_for(
        &mut self,
        index: u64,
        frame: &mut [u8],
        budget: Duration,
    ) -> Result<ProxySample> {
        Ok(self.observe_for(index, frame, budget)?.status)
    }

    /// As `sample_for`, retaining whether an incomplete header needed
    /// a second check. Only the final, fully validated copy is usable.
    pub fn observe_for(
        &mut self,
        index: u64,
        frame: &mut [u8],
        budget: Duration,
    ) -> Result<ProxyObservation> {
        ensure!(
            index <= super::MAX_CLOCK_INDEX
                && frame.len() == PROXY_BYTES
                && budget <= Duration::from_millis(20),
            "invalid proxy read"
        );
        monitor_copy(&mut self.0, index, frame, budget)
    }
}

impl super::Reader {
    /// Bounded confidence monitor on a full-resolution Flow. The budget
    /// covers waiting for the exact Grain; validation and copy time are
    /// additional. Only Complete makes the destination usable.
    pub fn observe_monitor_for(
        &mut self,
        index: u64,
        frame: &mut [u8],
        budget: Duration,
    ) -> Result<ProxyObservation> {
        ensure!(
            index <= super::MAX_CLOCK_INDEX
                && frame.len() == super::BYTES
                && budget <= Duration::from_millis(20),
            "invalid confidence monitor read"
        );
        monitor_copy(&mut self.0, index, frame, budget)
    }
}

fn monitor_copy(
    ep: &mut Endpoint,
    index: u64,
    frame: &mut [u8],
    budget: Duration,
) -> Result<ProxyObservation> {
    observe(budget, |remaining| {
        // SAFETY: the bridge checks payload size and never retains the slice.
        let rc = unsafe {
            replay_read(
                ep,
                index,
                frame.as_mut_ptr(),
                frame.len(),
                remaining.as_nanos().try_into()?,
            )
        };
        Ok(rc)
    })
}

fn observe(
    budget: Duration,
    mut read: impl FnMut(Duration) -> Result<i32>,
) -> Result<ProxyObservation> {
    let mut remaining = budget;
    let start = (!budget.is_zero()).then(Instant::now);
    let mut rechecked_slices = false;
    let status = loop {
        let rc = read(remaining)?;
        match (rc, start) {
            // Empty rings have no SDK head to wait on.
            (-4, Some(start)) if !remaining.is_zero() => {
                std::thread::sleep(
                    budget
                        .saturating_sub(start.elapsed())
                        .min(Duration::from_micros(250)),
                );
                remaining = budget.saturating_sub(start.elapsed());
            }
            // The blocking SDK call can report success while its
            // returned header still has partial slices. No bytes
            // were copied. Check the same index once without waiting
            // only if the original wait budget is still open.
            (-9, Some(start)) if !remaining.is_zero() && start.elapsed() < budget => {
                rechecked_slices = true;
                remaining = Duration::ZERO;
            }
            (-5, _) => break ProxySample::Pending,
            (-4, _) => break ProxySample::Empty,
            (-3, _) => break ProxySample::Rejected,
            (-6, _) => break ProxySample::Expired,
            (-7, _) => break ProxySample::WrongIndex,
            (-8, _) => break ProxySample::BadLayout,
            (-9, _) => break ProxySample::Incomplete,
            (-10, _) => break ProxySample::PostCopy,
            _ => {
                check(rc)?;
                break ProxySample::Complete;
            }
        }
    };
    Ok(ProxyObservation {
        status,
        rechecked_slices,
    })
}

#[test]
fn partial_header_gets_only_one_immediate_check_within_a_wait() {
    let budget = Duration::from_millis(20);
    for (second, expected) in [
        (0, ProxySample::Complete),
        (-9, ProxySample::Incomplete),
        (-10, ProxySample::PostCopy),
        (-4, ProxySample::Empty),
    ] {
        let mut calls = [(budget, -9), (Duration::ZERO, second)].into_iter();
        let got = observe(budget, |wait| {
            let (expected, rc) = calls.next().unwrap();
            assert_eq!(wait, expected);
            Ok(rc)
        })
        .unwrap();
        assert_eq!(
            got,
            ProxyObservation {
                status: expected,
                rechecked_slices: true
            }
        );
    }
    for code in [-10, -9, -8, -7, -6, -5, -3, 0] {
        let mut once = Some(code);
        let got = observe(if code == -9 { Duration::ZERO } else { budget }, |_| {
            Ok(once.take().unwrap())
        })
        .unwrap();
        assert!(!got.rechecked_slices);
    }
}

#[test]
fn malformed_offset_never_defaults_to_immediate() {
    assert_eq!(publication_offset(&json!({})).unwrap(), 0);
    for invalid in [
        json!(null),
        json!("50"),
        json!([50]),
        json!(["50", "51"]),
        json!(["-1"]),
        json!(["05"]),
    ] {
        let mut def = json!({"tags":{}});
        def["tags"][OFFSET] = invalid;
        assert!(publication_offset(&def).is_err());
    }
}

#[test]
fn proxy_is_exact_and_cannot_attach_as_production() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let domain = dir.path();
    let source = "cc76b3ee-494d-4e7c-bc22-60d3e8340767";
    let parent = "d19254bc-8944-4205-867c-631003e6b9bf";
    let proxy = "bb931197-bb97-4a1d-b95f-a1e854cca081";
    let pair = ProxyPair::new(source, parent, proxy)?;
    let _hq = pair.production_writer(domain)?;
    let hq_reader = super::Reader::new(domain, parent)?;
    assert_eq!(hq_reader.definition()["source_id"], source);
    assert!(ProxyReader::new(domain, ProxyPair::new(source, proxy, parent)?).is_err());
    let mut writer = ProxyWriter::new(domain, pair)?;
    assert!(super::Reader::new(domain, proxy).is_err());
    assert!(ProxyReader::new(domain, ProxyPair::new(parent, source, proxy)?).is_err());
    let mut reader = ProxyReader::new(domain, pair)?;
    let t = super::now();
    let mut output = vec![0; PROXY_BYTES];
    let input = vec![71; PROXY_BYTES];
    assert!(reader.verify(t, &input).is_err());
    assert_eq!(
        reader.sample_for(t, &mut output, Duration::ZERO)?,
        ProxySample::Pending
    );
    assert!(writer.publish(t, &input[1..]).is_err());
    writer.publish(t, &input)?;
    reader.verify(t, &input)?;
    assert!(reader.verify(t, &input[1..]).is_err());
    assert!(reader.verify(super::MAX_CLOCK_INDEX + 1, &input).is_err());
    for i in [0, PROXY_BYTES / 2, PROXY_BYTES - 1] {
        output.copy_from_slice(&input);
        output[i] ^= 1;
        assert!(reader.verify(t, &output).is_err());
    }
    assert!(reader.try_read(t, &mut output)?);
    assert_eq!(input, output);
    assert!(
        reader
            .read_for(t, &mut output, Duration::from_millis(21))
            .is_err()
    );
    assert_eq!(
        reader.sample_for(t + 1, &mut output, Duration::from_millis(1))?,
        ProxySample::Pending
    );
    writer.publish(t + 2, &input)?;
    assert!(reader.verify(t + 1, &input).is_err());
    assert_eq!(
        reader.sample_for(t + 1, &mut output, Duration::ZERO)?,
        ProxySample::Rejected
    );
    writer.publish(t + 10, &input)?;
    assert!(reader.verify(t, &input).is_err());
    reader.verify(t + 10, &input)?;
    assert_eq!(
        reader.sample_for(t, &mut output, Duration::ZERO)?,
        ProxySample::Expired
    );
    use std::os::unix::fs::FileExt;
    let slot = domain.join(format!("{proxy}.mxl-flow/grains/data.{}", t % 10));
    let file = std::fs::OpenOptions::new().write(true).open(slot)?;
    file.write_all_at(&t.to_ne_bytes(), 8)?;
    assert!(reader.verify(t + 10, &input).is_err());
    assert_eq!(
        reader.sample_for(t + 10, &mut output, Duration::ZERO)?,
        ProxySample::WrongIndex
    );
    Ok(())
}
