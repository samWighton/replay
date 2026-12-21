//! Project proxy events onto a single, read-only `replay common` snapshot.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
};

#[derive(Deserialize)]
struct Coverage {
    epoch: u64,
    next: u64,
    flows: [String; 2],
    ranges: Vec<[u64; 2]>,
    resume: Option<u64>,
}

#[derive(Deserialize)]
struct Cue {
    index: u64,
    kind: String,
    id: String,
}

struct Loop {
    first: u64,
    frames: u64,
    before: u64,
    after: u64,
}

impl Loop {
    fn project(&self, page: &Coverage, cues: &[Cue], mut out: impl Write) -> Result<()> {
        ensure!(
            page.flows == [super::A, super::B],
            "expected practice Flows A/B"
        );
        ensure!(
            self.frames > 0 && self.after > 0,
            "loop and post-roll must be positive"
        );
        ensure!(
            cues.iter().all(|c| c.index < self.frames),
            "cue outside loop"
        );
        let mut previous = 0;
        let mut total = 0;
        for &[start, end] in &page.ranges {
            ensure!(
                previous <= start && start < end && end <= page.next,
                "invalid coverage"
            );
            previous = end;
            total += end - start;
            ensure!(
                total <= (replay_engine::residency::MAX_FRAMES / 2) as u64,
                "coverage exceeds dual recording capacity"
            );
        }
        let mut emitted = 0;
        for &[start, end] in &page.ranges {
            for tick in start..end {
                if tick - start < self.before || end - tick < self.after {
                    continue;
                }
                let grain = page.epoch.checked_add(tick).context("Grain overflow")?;
                let Some(offset) = grain.checked_sub(self.first) else {
                    continue;
                };
                let frame = offset % self.frames;
                // A highlight must not splice the end of one play onto its start.
                if frame < self.before || self.frames - frame < self.after {
                    continue;
                }
                let first = cues.partition_point(|cue| cue.index < frame);
                for cue in cues[first..].iter().take_while(|cue| cue.index == frame) {
                    emitted += 1;
                    ensure!(emitted <= 4096, "too many matching events");
                    writeln!(
                        out,
                        "{}",
                        json!({
                            "epoch":page.epoch, "next":page.next, "tick":tick,
                            "start":tick-self.before, "end":tick+self.after,
                            "index":frame, "cycle":offset/self.frames, "kind":cue.kind, "id":cue.id
                        })
                    )?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn run(args: &[OsString]) -> Result<()> {
    let [path, first, frames, before, after] = args else {
        anyhow::bail!(
            "usage: replay common SESSION | practice cues CUES.jsonl FIRST LOOP_FRAMES BEFORE AFTER"
        );
    };
    let number =
        |arg: &OsString| -> Result<u64> { Ok(arg.to_str().context("expected a number")?.parse()?) };
    let mapping = Loop {
        first: number(first)?,
        frames: number(frames)?,
        before: number(before)?,
        after: number(after)?,
    };
    let mut cues: Vec<Cue> = Vec::new();
    let mut input = BufReader::new(File::open(path)?);
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = input.by_ref().take(4097).read_line(&mut line)?;
        if bytes == 0 {
            break;
        }
        ensure!(
            bytes <= 4096 && cues.len() < 4096,
            "cue sheet exceeds limits"
        );
        cues.push(serde_json::from_str(&line)?);
    }
    cues.sort_by_key(|c| c.index);
    let page: Coverage = serde_json::from_reader(io::stdin().lock().take(8193))?;
    if let Some(resume) = page.resume {
        eprintln!("partial coverage: request the next common page from {resume}");
    }
    mapping.project(&page, &cues, io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_repeated_events_without_crossing_gaps_or_loop_seams() -> Result<()> {
        let mapping = Loop {
            first: 100,
            frames: 10,
            before: 2,
            after: 3,
        };
        let page = Coverage {
            epoch: 97,
            next: 33,
            flows: [super::super::A.into(), super::super::B.into()],
            ranges: vec![[0, 9], [10, 33]],
            resume: None,
        };
        let cues = [0, 4, 9].map(|index| Cue {
            index,
            id: "1".into(),
            kind: "shot".into(),
        });
        let mut out = Vec::new();
        mapping.project(&page, &cues, &mut out)?;
        let rows: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .collect::<Result<_, _>>()?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["start"], 15);
        assert_eq!(rows[0]["end"], 20);
        assert_eq!(rows[1]["tick"], 27);
        assert_eq!(rows[1]["cycle"], 2);
        Ok(())
    }
}
