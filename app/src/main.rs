#[cfg(feature = "bridge")]
mod bridge;
mod control;
mod driver;
mod events;
mod metrics;
mod snapshot;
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
  replay doctor /dev/shm/SESSION RECORDING_ROOT [--dual [--delay TICKS]] [--input DOMAIN FLOW_A [FLOW_B] [--offset TICKS] [--lag TICKS]]
  replay plan RECORDING_ROOT [--dual [--delay TICKS]] [--offset TICKS] [--lag TICKS]
  replay inputs DOMAIN FLOW_A [FLOW_B] [--offset TICKS] [--lag TICKS] [--proxies PA PB [--current-wait]] [--sample FRAMES]
  replay events /dev/shm/SESSION [--summary | --cue ID | --arrivals FIRST]
  replay run /dev/shm/SESSION RECORDING_ROOT [--dual [--delay TICKS]] [--input DOMAIN FLOW_A [FLOW_B] [--offset TICKS] [--lag TICKS]]
  replay cut /dev/shm/SESSION programme|preview SOURCE_UUID AT
  replay return-cut /dev/shm/SESSION programme|preview ALTERNATE_SOURCE_UUID EXPECTED_RETURN
  replay uncut /dev/shm/SESSION programme|preview SOURCE_UUID AT
  replay move-cut /dev/shm/SESSION programme|preview SOURCE_UUID OLD_AT NEW_AT
  replay take /dev/shm/SESSION [AT]
  replay untake /dev/shm/SESSION PROGRAMME_SOURCE PREVIEW_SOURCE AT
  replay move-take /dev/shm/SESSION PROGRAMME_SOURCE PREVIEW_SOURCE OLD_AT NEW_AT
  replay routes /dev/shm/SESSION [programme|preview]
  replay status|metrics|stop /dev/shm/SESSION
  replay inspect /dev/shm/SESSION [AT]
  replay monitor /dev/shm/SESSION
  replay bridge SESSION pictures|cameras|preview  (build with --features bridge)
  replay bridge FILE.rpl still
  replay bridge DIRECTORY review
  replay snapshot /dev/shm/SESSION > picture.rpl
  replay picture FILE.rpl programme|preview > frame.v210
  replay available /dev/shm/SESSION SOURCE_UUID [FROM]
  replay common /dev/shm/SESSION [FROM]
  replay hold|release /dev/shm/SESSION SOURCE_UUID START END UNTIL
  replay mark /dev/shm/SESSION FRAMES TTL
  replay mark-feed /dev/shm/SESSION FRAMES TTL
  replay mark-range /dev/shm/SESSION START END UNTIL
  replay trim-mark /dev/shm/SESSION START END UNTIL NEW_START NEW_END
  replay marks /dev/shm/SESSION
  replay renew /dev/shm/SESSION START END UNTIL NEW_UNTIL
  replay unmark /dev/shm/SESSION START END UNTIL
  replay holds /dev/shm/SESSION SOURCE_UUID
  replay instant /dev/shm/SESSION programme|preview SOURCE_UUID FRAMES [--half|--quarter]
  replay instant-feed /dev/shm/SESSION programme|preview SOURCE_UUID FRAMES [--half|--quarter]
  replay double-feed /dev/shm/SESSION programme|preview FIRST_UUID SECOND_UUID FRAMES [--half|--quarter]
  replay freeze-feed /dev/shm/SESSION programme|preview SOURCE_UUID DURATION
  replay recall /dev/shm/SESSION programme|preview SOURCE_UUID START END UNTIL [--half|--quarter]
  REPLAY_EXPECT_EPOCH=EPOCH replay cue-preview /dev/shm/SESSION before TICK SOURCE_UUID START END UNTIL TICKS [IN EXCLUSIVE_OUT]
  REPLAY_EXPECT_EPOCH=EPOCH replay play-cue /dev/shm/SESSION before TICK ID --half|--quarter
  REPLAY_EXPECT_EPOCH=EPOCH replay cancel-cue /dev/shm/SESSION before TICK ID
    Cue commands require next < TICK <= next + 25. Park for 4 to 1500 ticks, capped by UNTIL.
  replay play|preview /dev/shm/SESSION SOURCE_UUID START END AT [--half|--quarter]
  replay sequence /dev/shm/SESSION programme|preview AT SOURCE_UUID START END normal|half|quarter|freeze:TICKS [...]
  replay promote /dev/shm/SESSION PREVIEW_START PREVIEW_END PROGRAMME_AT
  replay promote-range /dev/shm/SESSION PREVIEW_START PREVIEW_END PROGRAMME_AT
  replay roll /dev/shm/SESSION programme|preview OLD_CUT NEW_CUT
  replay timeline /dev/shm/SESSION programme|preview
  replay cancel /dev/shm/SESSION programme|preview SOURCE_UUID AT
  replay clear /dev/shm/SESSION programme|preview
  replay clear-current /dev/shm/SESSION programme|preview EXPECTED_RETURN
  replay trim /dev/shm/SESSION programme|preview SOURCE_UUID AT UNTIL
  replay angle /dev/shm/SESSION programme|preview SOURCE_UUID AT CUT|next
  replay speed /dev/shm/SESSION programme|preview SOURCE_UUID AT CUT|next normal|half|quarter
  replay pause /dev/shm/SESSION programme|preview SOURCE_UUID AT CUT|next DURATION
  replay resume /dev/shm/SESSION programme|preview SOURCE_UUID FREEZE_AT OLD_RESUME NEW_RESUME|next
  replay extend-pause /dev/shm/SESSION programme|preview SOURCE_UUID FREEZE_AT OLD_RESUME NEW_RESUME
  replay freeze /dev/shm/SESSION programme|preview SOURCE_UUID SOURCE_TICK AT DURATION
  replay replace /dev/shm/SESSION programme|preview OLD_SOURCE NEW_SOURCE START END AT [--half|--quarter]
  replay verify /dev/shm/SESSION FIRST LIMIT [START END AT [MISSING_SOURCE_TICK] [--half|--quarter|--freeze TICKS]] [--camera-b] [--preview]
Times are 50 Hz ticks from the session epoch. Endpoints are exclusive.";

fn check_range(status: &control::Status, first: u64, limit: u64) -> Result<()> {
    const DAY: u64 = 50 * 60 * 60 * 24;
    ensure!(
        first < limit && limit - first <= DAY && limit.saturating_sub(status.next) <= DAY,
        "invalid verification range"
    );
    ensure!(
        status
            .epoch
            .checked_add(limit - 1)
            .is_some_and(|n| n <= replay_mxl::MAX_CLOCK_INDEX),
        "output timestamp overflow"
    );
    Ok(())
}

fn verify_args(args: &[String]) -> Result<(Vec<u64>, &'static str, u64, u64)> {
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
        [rest @ .., flag, duration] if flag == "--freeze" && matches!(rest.len(), 5 | 6) => {
            let source = rest[2].parse::<u64>()?;
            ensure!(
                rest[3].parse::<u64>()?.checked_sub(source) == Some(1),
                "freeze requires one source grain"
            );
            let ticks = duration.parse::<std::num::NonZeroU16>()?;
            (rest, u64::from(ticks.get()))
        }
        _ => (args, 1),
    };
    ensure!(matches!(args.len(), 2 | 5 | 6), "{USAGE}");
    let ticks = args
        .iter()
        .map(|v| v.parse::<u64>())
        .collect::<Result<Vec<_>, _>>()?;
    Ok((ticks, flow, marker, repeat))
}

fn check_fixture_clip(epoch: u64, ticks: &[u64], repeat: u64) -> Result<()> {
    if ticks.len() == 2 {
        return Ok(());
    }
    let [_, _, start, end, at, ..] = *ticks else {
        unreachable!("validated argument count")
    };
    ensure!(start < end, "invalid clip");
    let last = (end - start)
        .checked_mul(repeat)
        .and_then(|duration| at.checked_add(duration - 1))
        .context("clip duration overflow")?;
    ensure!(
        epoch
            .checked_add(last.max(end - 1))
            .is_some_and(|n| n <= replay_mxl::MAX_CLOCK_INDEX),
        "clip timestamp overflow"
    );
    if let Some(missing) = ticks.get(5) {
        ensure!(
            (start..end).contains(missing),
            "missing tick outside source range"
        );
    }
    Ok(())
}

fn verify(session: &Path, args: &[String]) -> Result<()> {
    let (ticks, flow, marker, repeat) = verify_args(args)?;
    let (first, limit) = (ticks[0], ticks[1]);
    let status: control::Status = serde_json::from_str(&control::send(session, "status")?)?;
    check_range(&status, first, limit)?;
    ensure!(
        status.cameras == 2 || (flow == control::PROGRAM && marker == 0),
        "requires --dual"
    );
    check_fixture_clip(status.epoch, &ticks, repeat)?;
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
            .with_context(|| format!("read output {flow} tick {tick}"))?;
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
        fixture::verify(&frame, expected).with_context(|| format!("output {flow} tick {tick}"))?;
        played += u64::from(expected.is_some());
    }
    println!(
        "verified={} picture={played} black={} reader_lag_over_one_tick={late}",
        limit - first,
        limit - first - played
    );
    Ok(())
}
// Validate only on the CLI side, after the bounded datagram receive.
fn print_json(reply: &str, opening: char) -> Result<()> {
    ensure!(reply.starts_with(opening), "{reply}");
    serde_json::from_str::<serde_json::Value>(reply).context("invalid control JSON")?;
    println!("{reply}");
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [op, path, rest @ ..] = args.as_slice() else {
        bail!("{USAGE}")
    };
    dispatch(op, Path::new(path), rest)
}

fn dispatch(op: &str, session: &Path, rest: &[String]) -> Result<()> {
    match (op, rest) {
        ("doctor", [root, options @ ..]) => driver::doctor(session, Path::new(root), options),
        ("plan", options) => driver::plan(session, options),
        ("inputs", options) => driver::inputs(session, options),
        ("events", []) => events::export(session),
        ("events", [flag]) if flag == "--summary" => events::summary(session),
        ("events", [flag, id]) if flag == "--cue" => events::cue(session, id.parse()?),
        ("events", [flag, first]) if flag == "--arrivals" => {
            events::arrivals(session, first.parse()?)
        }
        ("run", [root, options @ ..]) => driver::run(session, Path::new(root), options),
        ("verify", args) => verify(session, args),
        ("snapshot", []) => snapshot::export(session),
        #[cfg(feature = "bridge")]
        ("bridge", [mode]) => bridge::serve(session, mode),
        ("picture", [bus]) => snapshot::picture(session, bus),
        _ => dispatch_control(op, session, rest),
    }
}

fn dispatch_control(op: &str, session: &Path, rest: &[String]) -> Result<()> {
    match (op, rest) {
        ("status" | "metrics" | "monitor", []) => print_json(&control::send(session, op)?, '{'),
        ("cue-preview" | "play-cue" | "cancel-cue", _) => {
            let command = control::cli_request(op, rest, control::expected_epoch()?)?;
            print_json(&control::send_exact(session, &command)?, '{')
        }
        ("stop", []) => {
            let reply = control::send(session, op)?;
            ensure!(reply == "stopping", "stop rejected: {reply}");
            println!("{reply}");
            Ok(())
        }
        ("timeline" | "holds", [_]) | ("double-feed", [_, _, _, _] | [_, _, _, _, _]) => {
            print_json(
                &control::send(session, &format!("{op} {}", rest.join(" ")))?,
                '[',
            )
        }
        ("available", [_] | [_, _])
        | ("marks", [])
        | ("recall", [_, _, _, _, _] | [_, _, _, _, _, _])
        | ("inspect" | "common", [] | [_])
        | ("routes", [] | [_])
        | ("clear", [_])
        | ("clear-current", [_, _])
        | ("mark" | "mark-feed", [_, _])
        | ("mark-range", [_, _, _])
        | ("freeze-feed", [_, _, _])
        | ("speed" | "pause" | "resume" | "extend-pause" | "trim-mark", [_, _, _, _, _])
        | ("instant" | "instant-feed", [_, _, _] | [_, _, _, _]) => {
            let result = control::send(session, &format!("{op} {}", rest.join(" ")))?;
            print_json(&result, '{')
        }
        ("take", [] | [_])
        | ("freeze", [_, _, _, _, _])
        | ("sequence", [_, _, _, _, _, _, ..])
        | (
            "move-cut" | "move-take" | "hold" | "release" | "trim" | "angle" | "renew",
            [_, _, _, _],
        )
        | ("untake", [_, _, _])
        | (
            "roll" | "cancel" | "cut" | "return-cut" | "uncut" | "promote" | "promote-range"
            | "unmark",
            [_, _, _],
        )
        | ("play" | "preview", [_, _, _, _] | [_, _, _, _, _])
        | ("replace", [_, _, _, _, _, _] | [_, _, _, _, _, _, _])
            if op == "freeze"
                || !matches!(rest.len(), 5 | 7)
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn still_verification_checks_source_and_last_output_boundary() {
        let parse =
            |s: &str| verify_args(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
        let (ticks, flow, marker, repeat) =
            parse("10 90 4 5 20 --freeze 50 --camera-b --preview").unwrap();
        assert_eq!(
            (flow, marker, repeat),
            (control::PREVIEW, control::B_MARK, 50)
        );
        let epoch = replay_mxl::MAX_CLOCK_INDEX - 69;
        assert!(check_fixture_clip(epoch, &ticks, repeat).is_ok());
        assert!(check_fixture_clip(epoch + 1, &ticks, repeat).is_err());
        for invalid in [
            "10 90 4 6 20 --freeze 50",
            "10 90 4 5 20 --freeze 0",
            "10 90 4 5 20 --freeze 65536",
            "10 90 --freeze 1",
        ] {
            assert!(parse(invalid).is_err());
        }
        assert!(check_fixture_clip(0, &[0, 20, 1, 2, 4, 2], 1).is_err());
        assert!(check_fixture_clip(0, &[0, 20, 1, u64::MAX, 4], 4).is_err());
    }

    #[test]
    fn verification_is_bounded_even_for_extreme_status_values() {
        let mut status = control::Status {
            epoch: 10,
            next: u64::MAX,
            ..Default::default()
        };
        assert!(check_range(&status, 0, 1).is_ok());
        assert!(check_range(&status, 0, 4_320_001).is_err());
        assert!(check_range(&status, u64::MAX - 1, u64::MAX).is_err());
        assert!(check_range(&status, 10, 9).is_err());
        status.epoch = replay_mxl::MAX_CLOCK_INDEX - 1;
        assert!(check_range(&status, 0, 2).is_ok());
        assert!(check_range(&status, 0, 3).is_err());
        status.epoch = 10;
        status.next = 0;
        assert!(check_range(&status, 4_320_000, 4_320_001).is_err());
        assert!(check_range(&status, 0, 4_320_000).is_ok());
    }
}
