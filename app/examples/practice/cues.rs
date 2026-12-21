//! Project proxy events onto read-only Replay coverage or clock snapshots.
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
struct Clock {
    epoch: u64,
    next: u64,
    input_flows: [String; 2],
    capture_lag: u64,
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
    fn validate(&self, flows: &[String; 2], cues: &[Cue]) -> Result<()> {
        ensure!(
            *flows == [super::A, super::B],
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
        Ok(())
    }

    // Rotate the sorted sheet once at the next source tick, even when
    // the producer started many loops before this session.
    fn upcoming(&self, clock: &Clock, cues: &[Cue], mut out: impl Write) -> Result<()> {
        self.validate(&clock.input_flows, cues)?;
        let now = clock
            .epoch
            .checked_add(clock.next)
            .context("clock overflow")?;
        let elapsed = now.saturating_sub(self.first);
        let phase = elapsed % self.frames;
        let split = cues.partition_point(|cue| cue.index < phase);
        for cue in cues[split..].iter().chain(&cues[..split]) {
            if cue.index < self.before || self.frames - cue.index < self.after {
                continue;
            }
            let cycle = elapsed / self.frames + u64::from(cue.index < phase);
            let grain = cycle
                .checked_mul(self.frames)
                .and_then(|n| self.first.checked_add(n))
                .and_then(|n| n.checked_add(cue.index))
                .context("event outside clock")?;
            let tick = grain - clock.epoch;
            let Some(start) = tick.checked_sub(self.before) else {
                continue;
            };
            let ready = grain
                .checked_add(self.after)
                .and_then(|n| n.checked_add(clock.capture_lag))
                .filter(|&n| n <= replay_mxl::MAX_CLOCK_INDEX)
                .context("capture outside clock")?;
            writeln!(
                out,
                "{}",
                json!({
                    "epoch": clock.epoch, "next": clock.next, "tick": tick,
                    "in_ticks": tick - clock.next, "check_from": ready - clock.epoch,
                    "start": start, "end": tick + self.after, "cycle": cycle,
                    "index": cue.index, "kind": cue.kind, "id": cue.id
                })
            )?;
        }
        Ok(())
    }

    fn project(&self, page: &Coverage, cues: &[Cue], mut out: impl Write) -> Result<()> {
        self.validate(&page.flows, cues)?;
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

pub(super) fn run(args: &[OsString], upcoming: bool) -> Result<()> {
    let [path, first, frames, before, after] = args else {
        anyhow::bail!(
            "usage: practice cues|upcoming CUES.jsonl FIRST LOOP_FRAMES BEFORE AFTER (pipe common or status respectively)"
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
    let input = io::stdin().lock().take(8193);
    if upcoming {
        return mapping.upcoming(&serde_json::from_reader(input)?, &cues, io::stdout().lock());
    }
    let page: Coverage = serde_json::from_reader(input)?;
    if let Some(resume) = page.resume {
        eprintln!("partial coverage: request the next common page from {resume}");
    }
    mapping.project(&page, &cues, io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upcoming_rotates_at_next_and_accounts_for_lag_and_seams() -> Result<()> {
        let mapping = Loop {
            first: 100,
            frames: 10,
            before: 2,
            after: 3,
        };
        let mut clock = Clock {
            epoch: 121,
            next: 5,
            capture_lag: 3,
            input_flows: [super::super::A.into(), super::super::B.into()],
        };
        let cues = [0, 2, 6, 7, 9].map(|index| Cue {
            index,
            id: index.to_string(),
            kind: "pass".into(),
        });
        let mut out = Vec::new();
        mapping.upcoming(&clock, &cues, &mut out)?;
        let rows: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .collect::<Result<_, _>>()?;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["in_ticks"], 0);
        assert_eq!(rows[0]["check_from"], 11);
        assert_eq!(rows[1]["tick"], 6);
        assert_eq!(rows[2]["cycle"], 3);
        assert_eq!(rows[2]["start"], 9);
        assert_eq!(rows[2]["end"], 14);
        clock.epoch = replay_mxl::MAX_CLOCK_INDEX - 5;
        assert!(mapping.upcoming(&clock, &cues, io::sink()).is_err());
        clock.epoch = 121;
        clock.input_flows.swap(0, 1);
        assert!(mapping.upcoming(&clock, &cues, io::sink()).is_err());
        Ok(())
    }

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
