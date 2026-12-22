//! Guarded, Preview-only transport. Only the CLI constructs owned strings.
use super::{
    CueTrace, EXPECT_EPOCH, SOURCE, SOURCE_B, accepted, camera, hold_args, json, report_timing,
    speed, tick,
};
use replay_app::schedule::{Bus, Clip, Cue, MIN_CUE_TICKS, Schedule, Speed, Switcher};
use replay_engine::residency::Hold;
use serde::Serialize;

const LIMIT: u64 = 1500;

impl From<Cue> for CueTrace {
    fn from(cue: Cue) -> Self {
        Self {
            id: cue.id,
            end: cue.end,
        }
    }
}

pub(super) fn limit(schedules: &[Schedule], switcher: &Switcher) -> Option<u64> {
    (schedules.len() == 2 && switcher.delay() != 0).then_some(LIMIT)
}

#[derive(Debug, PartialEq)]
pub(super) enum Transport {
    Park(usize, Hold, u64, std::ops::Range<u64>),
    Play(u64, Speed),
    Cancel(u64),
}

#[derive(Serialize)]
pub(super) struct Receipt {
    id: u64,
    source: &'static str,
    start: u64,
    end: u64,
    until: u64,
    at: u64,
    finish: u64,
    ready: bool,
}

impl Receipt {
    pub(super) fn new(schedules: &[Schedule], cue: Cue) -> Self {
        Self {
            id: cue.id,
            source: [SOURCE, SOURCE_B][cue.camera],
            start: cue.still.start,
            end: cue.end,
            until: cue.mark.until,
            at: cue.still.at,
            finish: cue.still.finish().expect("admitted freeze"),
            ready: schedules[cue.camera]
                .storage
                .ready(cue.still.start)
                .is_some(),
        }
    }
}

impl Transport {
    pub(super) fn parse(
        op: &str,
        parts: &mut std::str::SplitAsciiWhitespace<'_>,
    ) -> Result<Self, &'static str> {
        match op {
            "cue-preview" => {
                let camera = camera(parts.next())?;
                let mark = hold_args(parts)?;
                let ticks = tick(parts.next())?;
                if mark.start >= mark.end {
                    return Err("invalid mark");
                }
                if !(MIN_CUE_TICKS..=LIMIT).contains(&ticks) {
                    return Err("expected 5 to 1500 parked ticks");
                }
                let range = match parts.next() {
                    Some(start) => tick(Some(start))?..tick(parts.next())?,
                    None => mark.start..mark.end,
                };
                if range.is_empty() || range.start < mark.start || range.end > mark.end {
                    return Err("selection outside mark");
                }
                Ok(Self::Park(camera, mark, ticks, range))
            }
            "play-cue" => {
                let id = tick(parts.next())?;
                let speed = speed(parts.next())?;
                if !matches!(speed, Speed::Half | Speed::Quarter) {
                    return Err("expected --half or --quarter");
                }
                Ok(Self::Play(id, speed))
            }
            "cancel-cue" => Ok(Self::Cancel(tick(parts.next())?)),
            _ => Err("unknown cue command"),
        }
    }

    pub(super) fn apply<'a>(
        self,
        schedules: &mut [Schedule],
        epoch: u64,
        preview: &crate::metrics::OutputHealth,
        edited: &mut impl FnMut(Bus, usize, Clip, &'static str, Option<CueTrace>),
        response: &'a mut [u8],
    ) -> Result<&'a str, &'static str> {
        let last = replay_mxl::MAX_CLOCK_INDEX
            .checked_sub(epoch)
            .ok_or("invalid epoch")?;
        match self {
            Self::Park(camera, mark, ticks, range) => {
                let cue = Schedule::cue_range(schedules, camera, mark, range, ticks, last)?;
                edited(
                    Bus::Preview,
                    camera,
                    cue.still,
                    accepted(cue.still.speed),
                    Some(cue.into()),
                );
                json(response, &Receipt::new(schedules, cue))
            }
            Self::Play(id, speed) => {
                let cue = Schedule::active_cue(schedules)
                    .filter(|c| c.id == id)
                    .ok_or("stale preview cue")?;
                // The still may have buffered before its first publication,
                // or recovered from a miss since the last output tick.
                let next = schedules[cue.camera].next();
                if next <= cue.still.at || !preview.published(next - 1, cue.camera, cue.still.start)
                {
                    return Err("cue picture not published");
                }
                let moving = Schedule::play_cue(schedules, id, speed, last)?;
                let still = Clip::freeze(cue.still.start, cue.still.at, moving.at - cue.still.at)
                    .expect("play shortened the admitted freeze");
                let reply = report_timing(
                    Bus::Preview,
                    cue.camera,
                    moving.at,
                    (still, moving, None),
                    &mut |bus, camera, clip, kind| {
                        edited(bus, camera, clip, kind, Some(cue.into()))
                    },
                );
                json(response, &reply)
            }
            Self::Cancel(id) => {
                // Withdrawal can release the only ready buffer. Report the
                // exact state of the cue being withdrawn, before that release.
                let cue = Schedule::active_cue(schedules).ok_or("stale preview cue")?;
                let receipt = Receipt::new(schedules, cue);
                Schedule::cancel_cue(schedules, id)?;
                edited(
                    Bus::Preview,
                    cue.camera,
                    cue.still,
                    "cancelled",
                    Some(cue.into()),
                );
                json(response, &receipt)
            }
        }
    }
}

/// The CLI supplies an explicit exclusive bound, never a fresh deadline
/// inferred from a later status query. Only the recorder checks its clock.
pub(crate) fn cli_request(op: &str, args: &[String], epoch: Option<u64>) -> anyhow::Result<String> {
    let epoch = epoch.ok_or_else(|| anyhow::anyhow!("set {EXPECT_EPOCH} for cue commands"))?;
    let [before, expiry, body @ ..] = args else {
        anyhow::bail!("expected before TICK");
    };
    anyhow::ensure!(before == "before", "expected before TICK");
    let expiry = expiry.parse::<u64>()?;
    let body = body.join(" ");
    let mut parts = body.split_ascii_whitespace();
    Transport::parse(op, &mut parts).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(parts.next().is_none(), "trailing data");
    Ok(format!("@{epoch} before {expiry} {op} {body}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{CAMERA, CAMERA_B, Command, RESPONSE, Status, monitor, parse_request};

    #[test]
    fn cli_and_recorder_require_matching_epoch_and_short_exclusive_guard() {
        for (op, body) in [
            ("cue-preview", format!("{SOURCE} 0 20 2000 1500")),
            ("play-cue", "1 --half".into()),
            ("cancel-cue", "1".into()),
        ] {
            let args: Vec<_> = format!("before 55 {body}")
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect();
            assert!(cli_request(op, &args, None).is_err());
            assert!(cli_request(op, &args[2..], Some(42)).is_err());
            let command = cli_request(op, &args, Some(42)).unwrap();
            assert_eq!(command, format!("@42 before 55 {op} {body}"));
            let parse = |s: &str| parse_request(s.as_bytes(), 42, 30);
            assert!(matches!(parse(&command), Ok(Command::Cue(_))));
            for prefix in [
                "",
                "@42 ",
                "before 55 ",
                "@43 before 55 ",
                "@42 before 30 ",
                "@42 before 56 ",
            ] {
                assert!(parse(&format!("{prefix}{op} {body}")).is_err());
            }
        }
        for (op, body) in [
            ("cue-preview", format!("{SOURCE} 1 2 80 1501")),
            ("cue-preview", format!("{CAMERA} 1 2 80 50")),
            ("cue-preview", format!("{SOURCE} 1 2 80 0")),
            ("cue-preview", format!("{SOURCE} 1 2 80 4")),
            ("cue-preview", format!("{SOURCE} 1 8 80 10 3")),
            ("cue-preview", format!("{SOURCE} 1 8 80 10 0 7")),
            ("cue-preview", format!("{SOURCE} 1 8 80 10 7 7")),
            ("cue-preview", format!("{SOURCE} 1 8 80 10 4 9")),
            ("play-cue", "1".into()),
            ("play-cue", "1 --normal".into()),
            ("cancel-cue", "1 extra".into()),
        ] {
            let args: Vec<_> = format!("before 55 {body}")
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect();
            assert!(cli_request(op, &args, Some(42)).is_err());
            let command = format!("@42 before 55 {op} {body}");
            assert!(parse_request(command.as_bytes(), 42, 30).is_err());
        }
    }

    #[cfg(feature = "bridge")]
    #[test]
    fn preview_bridge_allows_only_guarded_transport_and_short_elapsed_marks() {
        let check = |s: &str| crate::control::preview_request(s, 42, 101);
        for body in [
            format!("cue-preview {SOURCE_B} 1 101 3101 1500"),
            format!("cue-preview {SOURCE_B} 1 101 3101 1500 10 21"),
            "play-cue 1 --quarter".into(),
            "cancel-cue 1".into(),
            "mark-range 1 101 3101".into(),
        ] {
            assert!(check(&format!("@42 before 126 {body}")).is_ok());
            assert!(check(&body).is_err());
            assert!(check(&format!("@42 {body}")).is_err());
            assert!(check(&format!("@42 before 127 {body}")).is_err());
        }
        for bad in [
            "mark-range 0 101 3101",
            "mark-range 101 101 3101",
            "mark-range 101 100 3101",
            "mark-range 100 102 3101",
            "mark-range 1 101 101",
            "mark-range 1 101 3102",
            "mark-range 1 101 18446744073709551615",
            "mark 100 3000",
            "mark-feed 100 3000",
            "unmark 1 101 3101",
            "renew 1 101 3101 3102",
            "clear preview",
            "play-cue 1 --half extra",
        ] {
            assert!(check(&format!("@42 before 126 {bad}")).is_err(), "{bad}");
        }
    }

    #[test]
    fn no_capability_advertised_without_dual_delayed_feed() {
        let pair = [Schedule::dual(32), Schedule::dual(32)];
        let status = Status {
            input_flows: [CAMERA, CAMERA_B].map(|id| Some(replay_mxl::FlowId::parse(id).unwrap())),
            ..Default::default()
        };
        let mut response = [0; RESPONSE];
        for schedules in [&pair[..1], &pair[..]] {
            let reply = monitor(
                schedules,
                &Switcher::new(0),
                &status,
                &Default::default(),
                &mut response,
            )
            .unwrap();
            let view: serde_json::Value = serde_json::from_str(reply).unwrap();
            assert!(view.get("cue_limit").is_none());
            assert!(view.get("preview_cue").is_none());
            assert!(view.get("shared_marks").is_none());
        }
    }
}
