//! One read-only monitor sample and the exact output pictures it reports.
use crate::control;
use anyhow::{Context, Result, ensure};
use replay_mxl::{BYTES, MAX_CLOCK_INDEX, Reader};
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};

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

fn capture(
    domain: &Path,
    report: &str,
    check_epoch: impl FnOnce() -> Result<u64>,
    mut out: impl Write,
) -> Result<()> {
    let data: Value = serde_json::from_str(report).context("invalid monitor response")?;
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
    let mut pictures = vec![0; count * BYTES];
    for ((bus, flow), frame) in [
        ("programme_output", control::PROGRAM),
        ("preview_output", control::PREVIEW),
    ]
    .into_iter()
    .zip(pictures.as_chunks_mut::<BYTES>().0)
    {
        ensure!(
            data[bus]["latest"]["tick"].as_u64() == Some(tick),
            "inconsistent {bus} publication"
        );
        let mut reader = Reader::new(domain, flow)?;
        ensure!(
            reader.try_read(index, frame)?,
            "{bus} Grain {index} unavailable"
        );
    }
    // Do not emit even a header until both copies and the session guard pass.
    ensure!(check_epoch()? == epoch, "session changed during snapshot");
    writeln!(out, "REPLAY-V210-1")?;
    serde_json::to_writer(&mut out, &data)?;
    out.write_all(b"\n")?;
    out.write_all(&pictures)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_mxl::Writer;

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
