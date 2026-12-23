//! A rehearsal override for one held replay. Retain the normal camera
//! cycle before and after the insert; only the requested pair changes.
use anyhow::{Context, Result, ensure};
use replay_pipeline::{AngleCut, Insert};

pub(super) struct Schedule<'a> {
    pub timing: &'a str,
    pub cut: Option<&'a str>,
}

pub(super) fn options(args: &[String]) -> Result<(&[String], Option<Schedule<'_>>)> {
    let (args, cut) = super::option(args, "--replay-cut");
    let (args, timing) = super::option(args, "--replay-at");
    ensure!(
        timing.is_some() || cut.is_none(),
        "--replay-cut requires --replay-at"
    );
    Ok((args, timing.map(|timing| Schedule { timing, cut })))
}

pub(super) fn parse(value: &str, insert: Insert) -> Result<AngleCut<usize>> {
    let mut parts = value.split(':');
    let camera = |part: Option<&str>| -> Result<usize> {
        let [id @ b'A'..=b'H'] = part.unwrap_or_default().as_bytes() else {
            anyhow::bail!("expected replay camera A–H");
        };
        Ok(usize::from(*id - b'A'))
    };
    let first = camera(parts.next())?;
    let after = parts.next().unwrap_or_default().parse()?;
    let second = camera(parts.next())?;
    ensure!(
        parts.next().is_none(),
        "expected --replay-cut FROM:AFTER:TO"
    );
    AngleCut::new(insert, [first, second], after)
        .context("replay cut requires different cameras and 1–24 pictures before the cut")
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
