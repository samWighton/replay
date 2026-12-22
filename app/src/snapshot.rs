//! One read-only monitor sample and the exact output pictures it reports.
use crate::control;
use anyhow::{Context, Result, ensure};
use replay_mxl::{BYTES, MAX_CLOCK_INDEX, Reader};
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Read, Write},
    path::Path,
};

const MAGIC: &[u8] = b"REPLAY-V210-1\n";
const MAX_HEADER: usize = 65536;
pub(super) const BUSES: [(&str, &str); 2] = [
    ("programme_output", control::PROGRAM),
    ("preview_output", control::PREVIEW),
];

pub(super) struct Header {
    pub data: Value,
    pub epoch: u64,
    pub index: u64,
    pub count: usize,
}

pub fn export(session: &Path) -> Result<()> {
    ensure!(
        !io::stdout().is_terminal(),
        "redirect binary snapshot to a file"
    );
    let report = control::send(session, "monitor")?;
    capture(
        &session.join("domain"),
        &report,
        || {
            let status: Value = serde_json::from_str(&control::send(session, "status")?)?;
            status["epoch"].as_u64().context("missing session epoch")
        },
        io::stdout().lock(),
    )
}

pub(super) fn header(report: &[u8]) -> Result<Header> {
    ensure!(report.len() < MAX_HEADER, "oversized snapshot header");
    let data: Value = serde_json::from_slice(report).context("invalid monitor response")?;
    let inspection = &data["inspection"];
    let epoch = inspection["epoch"].as_u64().context("missing epoch")?;
    let tick = inspection["tick"]
        .as_u64()
        .and_then(|n| n.checked_sub(1))
        .context("no published picture yet")?;
    let index = epoch
        .checked_add(tick)
        .filter(|n| *n <= MAX_CLOCK_INDEX)
        .context("invalid output Grain")?;
    let inputs = data["inputs"].as_array().context("missing inputs")?;
    ensure!(inputs.len() == 2 && inputs[0].is_object(), "invalid inputs");
    let count = 1 + usize::from(!inputs[1].is_null());
    ensure!(
        data["preview_output"].is_object() == (count == 2),
        "inconsistent preview configuration"
    );
    for (bus, _) in &BUSES[..count] {
        let output = &data[*bus];
        let latest = &output["latest"];
        ensure!(
            latest["tick"].as_u64() == Some(tick),
            "inconsistent {bus} publication"
        );
        let picture = match latest["kind"].as_str() {
            Some("black") => continue,
            Some("present") => latest,
            Some("miss") => {
                let miss = &output["last_miss"];
                ensure!(
                    miss["tick"].as_u64() == Some(tick) && miss["reason"].is_string(),
                    "inconsistent {bus} miss"
                );
                miss
            }
            _ => anyhow::bail!("invalid {bus} publication kind"),
        };
        ensure!(
            picture["source"].as_u64().is_some_and(|n| n <= tick)
                && picture["camera"].as_u64().is_some_and(|c| c < count as u64),
            "invalid {bus} source"
        );
    }
    Ok(Header {
        data,
        epoch,
        index,
        count,
    })
}

impl Header {
    fn receipt(&self, bus: &str, which: usize) -> Value {
        let (key, flow) = BUSES[which];
        let output = &self.data[key];
        let publication = &output["latest"];
        let mut result = serde_json::json!({
            "bus":bus,"flow":flow,"grain":self.index,"epoch":self.epoch,
            "publication":publication,
        });
        let picture = match publication["kind"].as_str() {
            Some("miss") => {
                result["miss"] = output["last_miss"].clone();
                &output["last_miss"]
            }
            Some("present") => publication,
            _ => return result,
        };
        let camera = picture["camera"].as_u64().expect("validated camera");
        let input = &self.data["inputs"][usize::try_from(camera).expect("two inputs")];
        let source = picture["source"].as_u64().expect("validated source tick");
        result["requested_input"] = serde_json::json!({
            "source":input["source"],"flow":input["flow"],"grain":self.epoch+source,
            "grade":input["grade"],
        });
        result
    }
}

fn capture(
    domain: &Path,
    report: &str,
    check_epoch: impl FnOnce() -> Result<u64>,
    mut out: impl Write,
) -> Result<()> {
    let Header {
        data,
        epoch,
        index,
        count,
    } = header(report.as_bytes())?;
    let mut pictures = vec![0; count * BYTES];
    for ((bus, flow), frame) in BUSES.into_iter().zip(pictures.as_chunks_mut::<BYTES>().0) {
        let mut reader = Reader::new(domain, flow)?;
        ensure!(
            reader.try_read(index, frame)?,
            "{bus} Grain {index} unavailable"
        );
    }
    // Do not emit even a header until both copies and the session guard pass.
    ensure!(check_epoch()? == epoch, "session changed during snapshot");
    out.write_all(MAGIC)?;
    serde_json::to_writer(&mut out, &data)?;
    out.write_all(b"\n")?;
    out.write_all(&pictures)?;
    out.flush()?;
    Ok(())
}

pub(super) fn unpack(bytes: &[u8], expected: Option<u64>) -> Result<(Header, &[u8])> {
    let body = bytes
        .strip_prefix(MAGIC)
        .context("expected REPLAY-V210-1 snapshot")?;
    let end = body
        .iter()
        .position(|&b| b == b'\n')
        .context("missing snapshot header")?;
    let h = header(&body[..end])?;
    ensure!(
        expected.is_none_or(|epoch| epoch == h.epoch),
        "snapshot epoch mismatch"
    );
    let frames = &body[end + 1..];
    ensure!(
        frames.len() == h.count * BYTES,
        "incorrect snapshot payload size"
    );
    Ok((h, frames))
}

pub fn picture(path: &Path, bus: &str) -> Result<()> {
    let which = match bus {
        "programme" => 0,
        "preview" => 1,
        _ => anyhow::bail!("expected programme or preview"),
    };
    ensure!(
        !io::stdout().is_terminal(),
        "redirect binary picture to a file"
    );
    let mut bytes = Vec::new();
    let limit = MAGIC.len() + MAX_HEADER + 2 * BYTES;
    std::fs::File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    let (h, frames) = unpack(&bytes, control::expected_epoch()?)?;
    ensure!(which < h.count, "no preview in single-bus snapshot");
    let receipt = h.receipt(bus, which);
    let mut out = io::stdout().lock();
    out.write_all(&frames[which * BYTES..(which + 1) * BYTES])?;
    out.flush()?;
    eprintln!("{receipt}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_mxl::Writer;

    #[test]
    fn receipts_link_a_miss_to_the_requested_graded_grain_not_the_next_insert() -> Result<()> {
        let h = header(include_bytes!("../../desk/monitor-example.json"))?;
        let preview = h.receipt("preview", 1);
        assert_eq!(preview["grain"], 109);
        assert_eq!(preview["requested_input"]["grain"], 103);
        assert_eq!(preview["requested_input"]["flow"], control::CAMERA_B);
        assert_eq!(
            preview["requested_input"]["grade"]["parent"],
            control::CAMERA
        );
        assert_eq!(preview["miss"]["reason"], "read_pending");
        let programme = h.receipt("programme", 0);
        assert_eq!(programme["requested_input"]["flow"], control::CAMERA);
        assert!(programme.get("miss").is_none());
        Ok(())
    }

    #[test]
    fn exact_pair_or_no_bytes_even_across_restart_and_slot_reuse() -> Result<()> {
        let dir = tempfile::tempdir_in("/dev/shm")?;
        let path = dir.path();
        std::fs::write(
            path.join("options.json"),
            r#"{"urn:x-mxl:option:history_duration/v1.0":40000000}"#,
        )?;
        let mut programme = Writer::new(path, control::PROGRAM)?;
        let mut preview = Writer::new(path, control::PREVIEW)?;
        let mut a = vec![0; BYTES];
        let mut b = vec![0; BYTES];
        replay_app::fixture::generate(&mut a, 103);
        replay_app::fixture::black(&mut b);
        let report = include_str!("../../desk/monitor-example.json");
        let mut bytes = Vec::new();
        programme.publish(109, &a)?;
        let mut single: Value = serde_json::from_str(report)?;
        single["inputs"][1] = Value::Null;
        single["preview_output"] = Value::Null;
        capture(path, &single.to_string(), || Ok(100), &mut bytes)?;
        ensure!(
            bytes.splitn(3, |b| *b == b'\n').nth(2) == Some(a.as_slice()),
            "unexpected single-bus output"
        );
        bytes.clear();
        preview.publish(108, &b)?;
        assert!(capture(path, report, || Ok(100), &mut bytes).is_err());
        assert!(bytes.is_empty());
        preview.publish(109, &b)?;
        assert!(capture(path, report, || Ok(101), &mut bytes).is_err());
        assert!(bytes.is_empty());
        capture(path, report, || Ok(100), &mut bytes)?;
        assert!(unpack(&bytes, Some(101)).is_err());
        assert!(unpack(&bytes[..bytes.len() - 1], None).is_err());
        let (metadata, payload) = unpack(&bytes, Some(100))?;
        assert_eq!((metadata.index, metadata.count), (109, 2));
        ensure!(
            payload[..BYTES] == a && payload[BYTES..] == b,
            "incorrect snapshot readback"
        );
        let mut parts = bytes.splitn(3, |b| *b == b'\n');
        assert_eq!(parts.next().unwrap(), b"REPLAY-V210-1");
        assert_eq!(
            serde_json::from_slice::<Value>(parts.next().unwrap())?,
            serde_json::from_str::<Value>(report)?
        );
        let frames = parts.next().unwrap();
        ensure!(
            frames[..BYTES] == a && frames[BYTES..] == b,
            "mismatched bus pictures"
        );
        bytes.clear();
        programme.publish(111, &b)?;
        assert!(capture(path, report, || Ok(100), &mut bytes).is_err());
        assert!(bytes.is_empty());
        Ok(())
    }
}
