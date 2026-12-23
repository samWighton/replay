//! Export observed local recording availability, never infer loss from
//! missing telemetry or an outstanding write at shutdown.
use super::{Segment, inspect, snapshot};
use anyhow::{Context, Result, bail, ensure};
use std::path::Path;

const LENGTH: usize = 200;
type Trace = [[Option<u16>; 2]; LENGTH];

#[derive(Clone, Copy)]
enum State {
    Unknown,
    Writing(u64),
    Complete(Option<u16>),
}

fn window(segments: &[Segment; 2], first: u64) -> Result<Trace> {
    let end = first
        .checked_add(LENGTH as u64)
        .context("arrival window overflow")?;
    let mut states = [[State::Unknown; 2]; LENGTH];
    inspect(segments, |row| {
        let Some(source) = row.source.filter(|n| (first..end).contains(n)) else {
            return Ok(());
        };
        ensure!(
            row.kind != "drained_write",
            "source {source} completed after the recorder clock stopped"
        );
        if !matches!(
            row.kind,
            "write" | "recorded" | "write_error" | "input_gap" | "capture_gap" | "disk_gap"
        ) {
            return Ok(());
        }
        let camera = row.camera.context("missing camera")?;
        let state = states[usize::try_from(source - first)?]
            .get_mut(camera)
            .context("invalid camera")?;
        let tick = row.tick.context("missing recorder tick")?;
        ensure!(tick > source, "capture before source at {source}");
        *state = match (*state, row.kind) {
            (State::Unknown, "write") => State::Writing(tick),
            (State::Unknown, "input_gap" | "capture_gap" | "disk_gap") => State::Complete(None),
            (State::Writing(at), "recorded") if tick >= at => {
                State::Complete(Some(u16::try_from(tick - source)?))
            }
            _ => bail!("inconsistent capture or write failure at camera {camera} source {source}"),
        };
        Ok(())
    })?;
    let mut trace = [[None; 2]; LENGTH];
    for (i, pair) in states.into_iter().enumerate() {
        for (camera, state) in pair.into_iter().enumerate() {
            let State::Complete(value) = state else {
                bail!(
                    "incomplete capture evidence at camera {camera} source {}",
                    first + i as u64
                );
            };
            trace[i][camera] = value;
        }
    }
    Ok(trace)
}

pub fn arrivals(path: &Path, first: u64) -> Result<()> {
    let segments = snapshot(path, crate::control::expected_epoch()?)?;
    let trace = window(&segments, first)?;
    println!("{}", serde_json::to_string(&trace[..])?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn observed_gaps_differ_from_unknown_or_pending_captures() -> Result<()> {
        assert_eq!(LENGTH, replay_pipeline::rehearsal::FRAMES);
        let mut segments = std::array::from_fn(|_| Segment {
            bytes: Vec::new(),
            first: None,
            last: None,
            partial_tail: false,
        });
        let mut seq = 0;
        let mut emit = |segment: &mut Segment,
                        camera: usize,
                        source: u64,
                        tick: u64,
                        kind: &str| {
            writeln!(segment.bytes, r#"{{"epoch":1,"seq":{seq},"dropped":0,"camera":{camera},"source":{source},"tick":{tick},"kind":"{kind}","due":0}}"#).unwrap();
            seq += 1;
        };
        for source in 50..250 {
            emit(&mut segments[0], 0, source, source + 1, "write");
            emit(&mut segments[0], 1, source, source + 1, "capture_gap");
            if source != 248 {
                emit(&mut segments[0], 0, source, source + 1, "recorded");
            }
        }
        assert!(window(&segments, 50).is_err());
        emit(&mut segments[1], 0, 248, 251, "drained_write");
        assert!(window(&segments, 50).is_err());
        let input = &super::super::summarize(&segments)?.inputs[0];
        assert_eq!((input.recorded, input.drained_writes), (200, 1));
        segments[1].bytes.clear();
        emit(&mut segments[1], 0, 248, 251, "recorded");
        let trace = window(&segments, 50)?;
        assert_eq!(trace[198], [Some(3), None]);
        assert_eq!(trace[199], [Some(1), None]);
        assert!(window(&segments, 49).is_err());
        emit(&mut segments[1], 0, 248, 251, "recorded");
        assert!(window(&segments, 50).is_err());
        Ok(())
    }
}
