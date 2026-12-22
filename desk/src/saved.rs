//! Saved monitor JSON, optionally followed by one exact v210 frame per bus.
use crate::{Snapshot, compare, decode};
use anyhow::{Context, Result, ensure};
use replay_processing::v210::FRAME_BYTES;
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
};

const MAGIC: &[u8] = b"REPLAY-V210-1\n";
const MAX_JSON: u64 = 65536;

fn load(reader: impl Read) -> Result<Snapshot> {
    read_snapshot(reader, |output, inputs, frame| {
        let mode = output
            .published_input()
            .and_then(|(i, _)| inputs.get(i)?.as_ref()?.grade.as_ref()?.mode());
        output.still = Some(compare::Still::with_clipping(frame, mode.as_ref())?);
        Ok(())
    })
}

fn read_snapshot(
    reader: impl Read,
    mut visit: impl FnMut(&mut crate::output::Report, &[Option<crate::Input>; 2], &[u8]) -> Result<()>,
) -> Result<Snapshot> {
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_JSON + 1)
        .read_until(b'\n', &mut bytes)?;
    if bytes != MAGIC {
        reader
            .take((MAX_JSON + 1).saturating_sub(bytes.len() as u64))
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_JSON, "snapshot exceeds 64 KiB");
        return decode(&bytes);
    }
    bytes.clear();
    reader
        .by_ref()
        .take(MAX_JSON + 1)
        .read_until(b'\n', &mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_JSON && bytes.ends_with(b"\n"),
        "invalid snapshot header"
    );
    let mut s = decode(&bytes)?;
    ensure!(
        s.inspection.tick > 0
            && s.programme_output.is_some()
            && s.preview_output.is_some() == s.inputs[1].is_some(),
        "missing bus publication"
    );
    let mut frame = vec![0; FRAME_BYTES];
    for output in [&mut s.programme_output, &mut s.preview_output]
        .into_iter()
        .flatten()
    {
        reader
            .read_exact(&mut frame)
            .context("truncated bus picture")?;
        visit(output, &s.inputs, &frame)?;
    }
    ensure!(
        reader.fill_buf()?.is_empty(),
        "unexpected trailing snapshot data"
    );
    Ok(s)
}

pub fn pictures(path: &Path) -> Result<(Snapshot, [Vec<u8>; 2])> {
    let reader: Box<dyn Read> = if path == Path::new("-") {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(path)?)
    };
    let mut frames = Vec::with_capacity(2);
    let s = read_snapshot(reader, |_, _, frame| {
        frames.push(frame.to_vec());
        Ok(())
    })?;
    Ok((
        s,
        frames
            .try_into()
            .ok()
            .context("expected a two-bus picture snapshot")?,
    ))
}

pub fn open(path: &Path) -> Result<Snapshot> {
    if path == Path::new("-") {
        load(std::io::stdin().lock())
    } else {
        load(std::fs::File::open(path)?)
    }
}

pub fn export(path: &Path, panel: compare::Panel) -> Result<()> {
    let snapshot = open(path)?;
    if let Some((line, _)) = crate::verify::alignment(&snapshot) {
        eprintln!("{line}");
    }
    let a = snapshot
        .programme_output
        .as_ref()
        .and_then(|r| r.still.as_ref())
        .context("snapshot contains no pictures")?;
    let b = snapshot
        .preview_output
        .as_ref()
        .and_then(|r| r.still.as_ref());
    for (bus, still) in [("programme", Some(a)), ("preview", b)] {
        if let Some((mode, n)) = still.and_then(|s| s.declared) {
            eprintln!("{bus}: {n} component samples outside declared {mode}");
        }
    }
    compare::png(a, b, panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_is_checked_only_on_the_published_camera_not_substituted_black() -> Result<()> {
        let mut report: serde_json::Value =
            serde_json::from_str(include_str!("../monitor-example.json"))?;
        report["programme_output"]["latest"]["camera"] = 1.into();
        let mut data = MAGIC.to_vec();
        serde_json::to_writer(&mut data, &report)?;
        data.push(b'\n');
        data.resize(data.len() + 2 * FRAME_BYTES, 0);
        let s = load(&data[..])?;
        let check = |r: Option<crate::output::Report>| r.unwrap().still.unwrap().declared;
        assert_eq!(check(s.programme_output), Some(("sdiClip", 4_147_200)));
        assert_eq!(check(s.preview_output), None);
        Ok(())
    }

    #[test]
    fn require_exact_number_of_whole_bus_pictures() -> Result<()> {
        let json = include_bytes!("../monitor-example.json");
        assert!(load(&json[..])?.programme_output.unwrap().still.is_none());
        let mut data = MAGIC.to_vec();
        let report: serde_json::Value = serde_json::from_slice(json)?;
        serde_json::to_writer(&mut data, &report)?;
        data.push(b'\n');
        data.resize(data.len() + 2 * FRAME_BYTES, 0);
        assert!(load(&data[..data.len() - 1]).is_err());
        let saved = load(data.as_slice())?;
        assert!(saved.programme_output.unwrap().still.is_some());
        assert!(saved.preview_output.unwrap().still.is_some());
        data.push(0);
        assert!(load(data.as_slice()).is_err());
        Ok(())
    }
}
