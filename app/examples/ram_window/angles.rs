//! A rehearsal override for one held replay. Retain the normal camera
//! cycle before and after the insert; only the requested pair changes.
use anyhow::{Context, Result, ensure};
use replay_pipeline::{AngleCut, Insert};

pub(super) struct Schedule<'a> {
    pub share_grades: bool,
    pub speed: replay_pipeline::ReplaySpeed,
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
    let speed = match speed {
        None => replay_pipeline::ReplaySpeed::Normal,
        Some("half") => replay_pipeline::ReplaySpeed::Half,
        Some("quarter") => replay_pipeline::ReplaySpeed::Quarter,
        _ => anyhow::bail!("expected --replay-speed half|quarter"),
    };
    ensure!(
        (omit.is_none() && recut.is_none()) || cut.is_some(),
        "--omit-hq and --recut require --replay-cut"
    );
    let (args, timing) = super::option(args, "--replay-at");
    ensure!(
        timing.is_some() || cut.is_none(),
        "--replay-cut requires --replay-at"
    );
    Ok((
        args,
        timing.map(|timing| Schedule {
            share_grades,
            speed,
            timing,
            cut,
            omit,
            recut,
        }),
    ))
}

fn camera(part: Option<&str>) -> Result<usize> {
    let [id @ b'A'..=b'H'] = part.unwrap_or_default().as_bytes() else {
        anyhow::bail!("expected replay camera A–H");
    };
    Ok(usize::from(*id - b'A'))
}

pub(super) fn omission(value: &str, insert: Insert) -> Result<(usize, usize)> {
    let (id, source) = value
        .split_once(':')
        .context("expected --omit-hq CAMERA:SOURCE")?;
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
    for invalid in ["A:126", "H:152", "B:574", "I:128", "A:130:0", "C"] {
        assert!(omission(invalid, insert).is_err());
    }
    assert_eq!(omission("A:127", insert).unwrap(), (0, 127));
    assert_eq!(omission("H:151", insert).unwrap(), (7, 151));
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
