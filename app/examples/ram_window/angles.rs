//! A rehearsal override for one held replay. Retain the normal camera
//! cycle before and after the insert; only the requested pair changes.
use anyhow::{Context, Result, ensure};
use replay_pipeline::{AngleCut, Insert};

pub(super) struct Schedule<'a> {
    pub mark_after: usize,
    pub share_grades: bool,
    pub speed: replay_pipeline::ReplaySpeed,
    pub section: Option<(u64, u64)>,
    pub timing: &'a str,
    pub cut: Option<&'a str>,
    pub omit: Option<&'a str>,
    pub recut: Option<&'a str>,
}

pub(super) fn options(args: &[String]) -> Result<(&[String], Option<Schedule<'_>>)> {
    let (args, omit) = super::option(args, "--omit-hq");
    let (args, recut) = super::option(args, "--recut");
    let (args, cut) = super::option(args, "--replay-cut");
    let (args, share_grades) = match args {
        [rest @ .., flag] if flag == "--share-grades" => (rest, true),
        _ => (args, false),
    };
    let (args, speed) = super::option(args, "--replay-speed");
    ensure!(
        !share_grades || speed.is_some(),
        "--share-grades requires --replay-speed"
    );
    ensure!(
        speed.is_none() || cut.is_some(),
        "--replay-speed requires --replay-cut"
    );
    let (speed, section) = parse_speed(speed)?;
    ensure!(
        (omit.is_none() && recut.is_none()) || cut.is_some(),
        "--omit-hq and --recut require --replay-cut"
    );
    let (args, after) = super::option(args, "--mark-after");
    let mark_after = match after {
        Some(s) => {
            let ticks = s.parse::<usize>()?;
            ensure!(
                ticks > 0 && cut.is_some(),
                "--mark-after requires positive ticks and --replay-cut"
            );
            ticks
        }
        None => 0,
    };
    let (args, timing) = super::option(args, "--replay-at");
    ensure!(
        timing.is_some() || cut.is_none(),
        "--replay-cut requires --replay-at"
    );
    Ok((
        args,
        timing.map(|timing| Schedule {
            mark_after,
            share_grades,
            speed,
            section,
            timing,
            cut,
            omit,
            recut,
        }),
    ))
}

fn parse_speed(value: Option<&str>) -> Result<(replay_pipeline::ReplaySpeed, Option<(u64, u64)>)> {
    let (speed, section) = match value.and_then(|s| s.split_once(':')) {
        Some((name, range)) => {
            let (a, b) = range.split_once(':').context("expected speed:IN:OUT")?;
            (Some(name), Some((a.parse()?, b.parse()?)))
        }
        None => (value, None),
    };
    let speed = match speed {
        None => replay_pipeline::ReplaySpeed::Normal,
        Some("half") => replay_pipeline::ReplaySpeed::Half,
        Some("quarter") => replay_pipeline::ReplaySpeed::Quarter,
        _ => anyhow::bail!("expected --replay-speed half|quarter[:IN:OUT]"),
    };
    Ok((speed, section))
}

fn camera(part: Option<&str>) -> Result<usize> {
    let [id @ b'A'..=b'H'] = part.unwrap_or_default().as_bytes() else {
        anyhow::bail!("expected replay camera A–H");
    };
    Ok(usize::from(*id - b'A'))
}

pub(super) fn omission(
    value: &str,
    insert: Insert,
    count: usize,
    tail: usize,
) -> Result<(usize, usize)> {
    let (id, source) = value
        .split_once(':')
        .context("expected --omit-hq CAMERA:SOURCE")?;
    if let Some(distance) = source.strip_prefix("end-") {
        let distance = distance.parse::<usize>()?;
        ensure!(
            (1..=tail.min(count)).contains(&distance),
            "expected a position in the final rolling history"
        );
        return Ok((camera(Some(id))?, count - distance));
    }
    let source = source.parse()?;
    ensure!(
        insert.recorded().contains(&source),
        "HQ omission must be inside the recorded mark"
    );
    Ok((camera(Some(id))?, usize::try_from(source)?))
}

pub(super) fn parse(value: &str, insert: Insert) -> Result<AngleCut<usize>> {
    let mut parts = value.split(':');
    let first = camera(parts.next())?;
    let after = parts.next().unwrap_or_default().parse()?;
    let second = camera(parts.next())?;
    ensure!(
        parts.next().is_none(),
        "expected --replay-cut FROM:AFTER:TO"
    );
    AngleCut::new(insert, [first, second], after)
        .context("replay cut requires different cameras and at least one picture on each side")
}

pub(super) fn sequence(value: &str, insert: Insert) -> Result<super::Rotation> {
    let mut parts = value.split(':');
    let first = camera(parts.next())?;
    let mut change = || -> Result<_> {
        let after = parts.next().context("expected cut offset")?.parse()?;
        Ok((after, camera(parts.next())?))
    };
    let cuts = [change()?, change()?];
    ensure!(parts.next().is_none(), "expected FROM:AFTER:TO:AFTER:LAST");
    replay_pipeline::AngleSequence::new(insert, first, cuts)
        .map(super::Rotation::Sequence)
        .context("expected increasing offsets and distinct adjacent replay cameras")
}

#[test]
fn two_cuts_can_return_to_the_original_angle_between_repeats() {
    let insert = Insert::at_speed(100..150, 547, replay_pipeline::ReplaySpeed::Quarter).unwrap();
    let r = sequence("B:97:F:99:B", insert).unwrap();
    assert_eq!(r.edit(), Some((1, 644, 5)));
    assert_eq!(r.second_cut(), Some((646, 1)));
    assert_eq!(
        [643, 644, 645, 646].map(|i| r.camera(i + super::DELAY)),
        [1, 5, 5, 1]
    );
    for i in [546, 747] {
        assert_eq!(
            r.camera(i + super::DELAY),
            super::Rotation::All.camera(i + super::DELAY)
        );
    }
    for bad in [
        "B:97:F:97:A",
        "B:97:F:98:F",
        "B:97:F:200:G",
        "B:97:F:98:I",
        "B:97:F:98:B:99:A",
    ] {
        assert!(sequence(bad, insert).is_err());
    }
}

#[test]
fn retrospective_decision_needs_a_mark_and_an_edit() {
    let mut args = [
        "--replay-at",
        "600:100",
        "--mark-after",
        "39",
        "--replay-cut",
        "B:5:F",
    ]
    .map(str::to_owned);
    let (rest, schedule) = options(&args).unwrap();
    assert!(rest.is_empty());
    assert_eq!(schedule.unwrap().mark_after, 39);
    assert!(options(&args[..4]).is_err());
    assert!(options(&args[2..]).is_err());
    for bad in ["0", "-1", "1:2"] {
        args[3] = bad.into();
        assert!(options(&args).is_err());
    }
}

#[test]
fn parse_partial_slow_motion_requires_two_original_offsets() {
    assert_eq!(
        parse_speed(Some("quarter:5:20")).unwrap(),
        (replay_pipeline::ReplaySpeed::Quarter, Some((5, 20)))
    );
    for bad in [
        "quarter:5",
        "quarter::20",
        "half:5:20:1",
        "normal:0:1",
        "half:-1:3",
    ] {
        assert!(parse_speed(Some(bad)).is_err());
    }
}

#[test]
fn slow_motion_requires_an_explicit_edit() {
    let args = [
        "--replay-at",
        "627:127",
        "--replay-speed",
        "half",
        "--replay-cut",
        "B:49:F",
    ]
    .map(str::to_owned);
    let (rest, schedule) = options(&args).unwrap();
    assert!(rest.is_empty());
    assert_eq!(schedule.unwrap().speed, replay_pipeline::ReplaySpeed::Half);
    assert!(options(&args[..4]).is_err());
    let mut shared = args.to_vec();
    shared.insert(4, "--share-grades".into());
    assert!(options(&shared).unwrap().1.unwrap().share_grades);
    shared.drain(2..4);
    assert!(options(&shared).is_err());
}

#[test]
fn omission_targets_one_recorded_grain_not_a_presentation() {
    let insert = Insert::new(127..152, 574).unwrap();
    let parse = |s| omission(s, insert, 800, 39);
    for invalid in [
        "A:126", "H:152", "B:574", "I:128", "A:130:0", "C", "A:end-0", "B:end-40", "X:end-2",
        "H:end-",
    ] {
        assert!(parse(invalid).is_err());
    }
    assert_eq!(parse("A:127").unwrap(), (0, 127));
    assert_eq!(parse("H:151").unwrap(), (7, 151));
    assert_eq!(parse("H:end-1").unwrap(), (7, 799));
    assert_eq!(parse("F:end-39").unwrap(), (5, 761));
    assert!(options(&["--omit-hq".into(), "A:127".into()]).is_err());
}

#[test]
fn selected_pairs_follow_the_held_cut_only_inside_the_insert() {
    use super::{CAMERAS, DELAY, Rotation};
    let insert = Insert::new(127..152, 574).unwrap();
    for invalid in [
        "A:0:B", "A:25:B", "A:7:A", "I:1:A", "A:1:HH", "A:7:B:2", "B:3", "C::B",
    ] {
        assert!(parse(invalid, insert).is_err());
    }
    for first in 0..CAMERAS {
        for second in 0..CAMERAS {
            if first == second {
                continue;
            }
            let cut = AngleCut::new(insert, [first, second], 7).unwrap();
            let rotation = Rotation::Edited(cut);
            assert_eq!(rotation.camera(573 + DELAY), 7);
            assert_eq!(rotation.camera(599 + DELAY), 0);
            for i in 574..599 {
                assert_eq!(
                    rotation.camera(i + DELAY),
                    if i < 581 { first } else { second }
                );
            }
        }
    }
}
