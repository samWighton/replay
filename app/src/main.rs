mod control;
mod driver;
mod metrics;
use replay_app::fixture;
mod telemetry;

use anyhow::{Context, Result, bail, ensure};
use replay_mxl::{BYTES, Reader, now};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

const USAGE: &str = "usage:
  replay run /dev/shm/SESSION RECORDING_ROOT [--dual [--delay TICKS]]
  replay cut /dev/shm/SESSION programme|preview SOURCE_UUID AT
  replay uncut /dev/shm/SESSION programme|preview SOURCE_UUID AT
  replay move-cut /dev/shm/SESSION programme|preview SOURCE_UUID OLD_AT NEW_AT
  replay take /dev/shm/SESSION
  replay routes /dev/shm/SESSION programme|preview
  replay status|metrics|stop /dev/shm/SESSION
  replay available /dev/shm/SESSION SOURCE_UUID [FROM]
  replay hold|release /dev/shm/SESSION SOURCE_UUID START END UNTIL
  replay mark /dev/shm/SESSION FRAMES TTL
  replay holds /dev/shm/SESSION SOURCE_UUID
  replay instant /dev/shm/SESSION programme|preview SOURCE_UUID FRAMES [--half|--quarter]
  replay play|preview /dev/shm/SESSION SOURCE_UUID START END AT [--half|--quarter]
  replay sequence /dev/shm/SESSION programme|preview AT SOURCE_UUID START END normal|half|quarter [...]
  replay promote /dev/shm/SESSION PREVIEW_START PREVIEW_END PROGRAMME_AT
  replay roll /dev/shm/SESSION programme|preview OLD_CUT NEW_CUT
  replay timeline /dev/shm/SESSION programme|preview
  replay cancel /dev/shm/SESSION programme|preview SOURCE_UUID AT
  replay trim /dev/shm/SESSION programme|preview SOURCE_UUID AT UNTIL
  replay replace /dev/shm/SESSION programme|preview OLD_SOURCE NEW_SOURCE START END AT [--half|--quarter]
  replay verify /dev/shm/SESSION FIRST LIMIT [START END AT [MISSING_SOURCE_TICK] [--half|--quarter]] [--camera-b] [--preview]
Times are 50 Hz ticks from the session epoch. Endpoints are exclusive.";

fn verify(session: &Path, args: &[String]) -> Result<()> {
    let (args, flow) = match args {
        [rest @ .., flag] if flag == "--preview" => (rest, control::PREVIEW),
        _ => (args, control::PROGRAM),
    };
    let (args, marker) = match args {
        [rest @ .., flag] if flag == "--camera-b" => (rest, control::B_MARK),
        _ => (args, 0),
    };
    let (args, repeat) = match args {
        [rest @ .., flag] if flag == "--half" && rest.len() >= 5 => (rest, 2u64),
        [rest @ .., flag] if flag == "--quarter" && rest.len() >= 5 => (rest, 4u64),
        _ => (args, 1),
    };
    ensure!(matches!(args.len(), 2 | 5 | 6), "{USAGE}");
    let ticks = args
        .iter()
        .map(|v| v.parse::<u64>())
        .collect::<Result<Vec<_>, _>>()?;
    let (first, limit) = (ticks[0], ticks[1]);
    let status: control::Status = serde_json::from_str(&control::send(session, "status")?)?;
    ensure!(
        first < limit && limit <= status.next + 4_320_000,
        "invalid verification range"
    );
    if ticks.len() > 2 {
        ensure!(
            ticks[2] < ticks[3] && (ticks[3] - ticks[2]) <= (u64::MAX - ticks[4]) / repeat,
            "invalid clip"
        );
        ensure!(
            ticks[3].checked_add(status.epoch).is_some(),
            "source timestamp overflow"
        );
    }
    let mut reader = Reader::new(&session.join("domain"), flow)?;
    let mut frame = vec![0; BYTES];
    let mut played = 0;
    let mut late = 0;
    let deadline =
        Instant::now() + Duration::from_millis((limit.saturating_sub(status.next) + 150) * 20);
    for tick in first..limit {
        let index = status.epoch + tick;
        while now() < index {
            ensure!(Instant::now() < deadline, "production clock stalled");
            thread::sleep(Duration::from_millis(1));
        }
        reader
            .read(index, &mut frame, 250)
            .with_context(|| format!("read programme tick {tick}"))?;
        if now() > index + 1 {
            late += 1
        }
        // Independently map the expected positions, without the engine's Clip code.
        let expected = if ticks.len() > 2
            && tick >= ticks[4]
            && (tick - ticks[4]) / repeat < ticks[3] - ticks[2]
        {
            let source = ticks[2] + (tick - ticks[4]) / repeat;
            (ticks.get(5) != Some(&source)).then_some((status.epoch + source) ^ marker)
        } else {
            None
        };
        fixture::verify(&frame, expected).with_context(|| format!("programme tick {tick}"))?;
        played += u64::from(expected.is_some());
    }
    println!(
        "verified={} picture={played} black={} reader_lag_over_one_tick={late}",
        limit - first,
        limit - first - played
    );
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [op, path, rest @ ..] = args.as_slice() else {
        bail!("{USAGE}")
    };
    let session = Path::new(path);
    match (op.as_str(), rest) {
        ("run", [root]) => driver::run(session, Path::new(root), false, 0),
        ("run", [root, flag]) if flag == "--dual" => driver::run(session, Path::new(root), true, 0),
        ("run", [root, dual, delay, ticks]) if dual == "--dual" && delay == "--delay" => {
            let ticks = ticks.parse()?;
            ensure!(ticks >= 2, "delay must be at least two ticks");
            driver::run(session, Path::new(root), true, ticks)
        }
        ("verify", args) => verify(session, args),
        ("status" | "metrics" | "stop", []) => {
            println!("{}", control::send(session, op)?);
            Ok(())
        }
        ("timeline" | "holds", [key]) => {
            let result = control::send(session, &format!("{op} {key}"))?;
            ensure!(result.starts_with('['), "{result}");
            println!("{result}");
            Ok(())
        }
        ("available", [_] | [_, _])
        | ("routes", [_])
        | ("mark", [_, _])
        | ("instant", [_, _, _] | [_, _, _, _]) => {
            let result = control::send(session, &format!("{op} {}", rest.join(" ")))?;
            ensure!(result.starts_with('{'), "{result}");
            println!("{result}");
            Ok(())
        }
        ("take", [])
        | ("sequence", [_, _, _, _, _, _, ..])
        | ("move-cut" | "hold" | "release" | "trim", [_, _, _, _])
        | ("roll" | "cancel" | "cut" | "uncut" | "promote", [_, _, _])
        | ("play" | "preview", [_, _, _, _] | [_, _, _, _, _])
        | ("replace", [_, _, _, _, _, _] | [_, _, _, _, _, _, _])
            if !matches!(rest.len(), 5 | 7)
                || rest
                    .last()
                    .is_some_and(|opt| matches!(opt.as_str(), "--half" | "--quarter")) =>
        {
            let result = control::send(session, &format!("{op} {}", rest.join(" ")))?;
            ensure!(result == "accepted", "schedule rejected: {result}");
            println!("{result}");
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}
