//! Compare retained park and Roll bookings with Preview publications. Only
//! explicit cue edits establish identity; a matching picture never does.
use super::{Boundary, Origin, Record, Segment, inspect, snapshot};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::path::Path;

#[derive(Serialize)]
struct Edit {
    seq: u64,
    tick: u64,
    kind: String,
    at: u64,
    finish: u64,
}

#[derive(Serialize, PartialEq, Debug, Clone, Copy)]
struct Selection {
    camera: usize,
    start: u64,
    end: u64,
}

#[derive(Serialize)]
struct Evidence {
    origin: Option<Origin>,
    #[serde(flatten)]
    publication: Boundary,
}

impl Evidence {
    fn from_row(row: &Record<'_>) -> Result<Self> {
        Ok(Self {
            origin: row.origin,
            publication: Boundary::publication(row)?,
        })
    }
}

#[derive(Default, Serialize)]
struct Run {
    at: u64,
    finish: u64,
    repeats: u64,
    matched: u64,
    different: u64,
    miss: u64,
    black: u64,
    late: u64,
    unreported: u64,
    first_unreported: Option<u64>,
    first_difference: Option<u64>,
    first_return: Option<u64>,
    difference_publication: Option<Evidence>,
    return_publication: Option<Evidence>,
    finish_publication: Option<Evidence>,
    #[serde(skip)]
    next: u64,
}

impl Run {
    fn freeze(edit: &Edit) -> Self {
        let ticks = edit.finish - edit.at;
        Self {
            at: edit.at,
            finish: edit.finish,
            repeats: ticks,
            next: edit.at,
            unreported: ticks,
            ..Self::default()
        }
    }

    // Cancel takes effect on the next unpublished tick. Roll shortens
    // the freeze to the moving start, including the edit lead. Neither
    // makes the unused tail of the original hold a publication gap.
    fn shorten_freeze(&mut self, finish: u64) -> Result<()> {
        ensure!(
            (self.next..=self.finish).contains(&finish),
            "inconsistent end of parked cue"
        );
        self.unreported -= self.finish - finish;
        self.finish = finish;
        self.repeats = finish - self.at;
        Ok(())
    }

    fn new(edit: &Edit, selection: Selection, repeats: u64) -> Result<Self> {
        let ticks = edit.finish - edit.at;
        ensure!(
            (selection.end - selection.start).checked_mul(repeats) == Some(ticks),
            "cue duration does not match the accepted speed"
        );
        Ok(Self {
            at: edit.at,
            finish: edit.finish,
            repeats,
            next: edit.at,
            unreported: ticks,
            ..Self::default()
        })
    }

    fn observe(&mut self, row: &Record<'_>, selection: Selection) -> Result<()> {
        if self.at == self.finish || !(self.at..=self.finish).contains(&row.due) {
            return Ok(());
        }
        if row.origin == Some(Origin::Return) && self.first_return.is_none() {
            self.first_return = Some(row.due);
            self.return_publication = Some(Evidence::from_row(row)?);
        }
        // The first tick after the booking can supply return evidence
        // but is not part of the booked run.
        if row.due == self.finish {
            self.finish_publication = Some(Evidence::from_row(row)?);
            return Ok(());
        }
        if row.due > self.next {
            self.first_unreported.get_or_insert(self.next);
        }
        self.next = row.due + 1;
        self.unreported -= 1;
        self.late += u64::from(row.offset_us.context("missing publication offset")? >= 20_000);
        let expected = selection.start + (row.due - self.at) / self.repeats;
        match row.kind {
            "present"
                if row.origin == Some(Origin::Insert)
                    && row.camera == Some(selection.camera)
                    && row.source == Some(expected) =>
            {
                self.matched += 1;
                return Ok(());
            }
            "present" => self.different += 1,
            "miss" => self.miss += 1,
            "black" => self.black += 1,
            _ => unreachable!(),
        }
        if self.first_difference.is_none() {
            self.first_difference = Some(row.due);
            self.difference_publication = Some(Evidence::from_row(row)?);
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
struct Trace {
    epoch: Option<u64>,
    id: u64,
    selection: Option<Selection>,
    edits: Vec<Edit>,
    park: Option<Run>,
    roll: Option<Run>,
    partial_tails: usize,
    sequence_gaps: u64,
    last_reported_drops: Option<u64>,
}

impl Trace {
    fn observe(&mut self, row: &Record<'_>) -> Result<()> {
        if let Some(cue) = row.cue.filter(|cue| cue.id == self.id) {
            ensure!(row.bus == Some("preview"), "unexpected cue bus");
            let selection = Selection {
                camera: row.camera.context("missing cue camera")?,
                start: row.source.context("missing cue source")?,
                end: cue.end,
            };
            ensure!(
                selection.camera < 2
                    && selection.start < selection.end
                    && *self.selection.get_or_insert(selection) == selection,
                "inconsistent cue selection"
            );
            let edit = Edit {
                seq: row.seq,
                tick: row.tick.context("missing cue edit tick")?,
                kind: row.kind.into(),
                at: row.due,
                finish: row.finish.context("missing cue finish")?,
            };
            ensure!(
                edit.at < edit.finish && self.edits.len() < 3,
                "invalid cue edit"
            );
            let last = self.edits.last().map(|edit| edit.kind.as_str());
            match row.kind {
                "accepted_freeze" if last.is_none() => self.park = Some(Run::freeze(&edit)),
                "cancelled" | "trimmed" if matches!(last, None | Some("accepted_freeze")) => {
                    if let Some(park) = &mut self.park {
                        ensure!(park.at == edit.at, "inconsistent freeze start");
                        let finish = if row.kind == "cancelled" {
                            ensure!(park.finish == edit.finish, "inconsistent cancelled freeze");
                            edit.tick.max(park.at)
                        } else {
                            edit.finish
                        };
                        park.shorten_freeze(finish)?;
                    }
                }
                "accepted_half" | "accepted_quarter"
                    if matches!(last, None | Some("accepted_freeze" | "trimmed")) =>
                {
                    let repeats = if row.kind == "accepted_half" { 2 } else { 4 };
                    if let Some(park) = &mut self.park {
                        if last == Some("trimmed") {
                            ensure!(park.finish == edit.at, "inconsistent Roll start");
                        }
                        park.shorten_freeze(edit.at)?;
                    }
                    self.roll = Some(Run::new(&edit, selection, repeats)?);
                }
                _ => anyhow::bail!("unexpected cue edit at sequence {}", row.seq),
            }
            self.edits.push(edit);
        } else if row.bus == Some("preview")
            && matches!(row.kind, "present" | "miss" | "black")
            && let Some(selection) = self.selection
        {
            for run in [&mut self.park, &mut self.roll].into_iter().flatten() {
                run.observe(row, selection)?;
            }
        }
        Ok(())
    }
}

fn trace(segments: &[Segment; 2], id: u64) -> Result<Trace> {
    let mut result = Trace {
        id,
        ..Trace::default()
    };
    let summary = inspect(segments, |row| result.observe(row))?;
    ensure!(
        !result.edits.is_empty(),
        "no retained edit for cue {id}; check epoch, log rotation and drops"
    );
    for run in [&mut result.park, &mut result.roll].into_iter().flatten() {
        if run.next < run.finish {
            run.first_unreported.get_or_insert(run.next);
        }
    }
    result.epoch = summary.epoch;
    result.partial_tails = summary.partial_tails;
    result.sequence_gaps = summary.sequence_gaps;
    result.last_reported_drops = summary.last_reported_drops;
    Ok(result)
}

pub fn cue(path: &Path, id: u64) -> Result<()> {
    ensure!(id > 0, "expected a positive cue ID");
    let segments = snapshot(path, crate::control::expected_epoch()?)?;
    println!("{}", serde_json::to_string(&trace(&segments, id)?)?);
    Ok(())
}

#[cfg(all(test, feature = "bridge"))]
fn verify_expiry(segments: &[Segment; 2]) -> Result<()> {
    for id in [1, 2] {
        let cue = trace(segments, id)?;
        let park = cue.park.as_ref().context("missing parked still")?;
        ensure!(
            cue.roll.is_none()
                && park.matched > 0
                && park.matched == park.finish - park.at
                && park.first_return == Some(park.finish)
                && park.return_publication.as_ref().is_some_and(|e| {
                    let p = e.publication;
                    p.kind == "present" && p.camera == Some(1) && p.source == Some(park.finish - 10)
                }),
            "incomplete parked return for cue {id}"
        );
        if id == 1 {
            ensure!(
                cue.edits.len() == 2
                    && cue.edits[1].kind == "cancelled"
                    && park.finish == cue.edits[1].tick,
                "expected active cancellation"
            );
        } else {
            ensure!(
                cue.edits.len() == 1 && park.matched == 50,
                "expected natural expiry"
            );
        }
        eprintln!("Stepped still trace: {}", serde_json::to_string(&cue)?);
    }
    Ok(())
}

#[cfg(all(test, feature = "bridge"))]
pub(crate) fn verify_drill(path: &Path, epoch: u64) -> Result<()> {
    let segments = snapshot(path, Some(epoch))?;
    if std::env::var_os("REPLAY_TEST_EXPIRY").is_some() {
        return verify_expiry(&segments);
    }
    for id in [1, 3] {
        let cancelled = trace(&segments, id)?;
        ensure!(
            cancelled.roll.is_none()
                && cancelled
                    .park
                    .as_ref()
                    .is_some_and(|p| p.at == p.finish && p.unreported == 0)
                && cancelled
                    .edits
                    .last()
                    .is_some_and(|e| e.kind == "cancelled"),
            "expected cancelled cue {id}"
        );
    }
    let booked = trace(&segments, 2)?;
    let run = booked.roll.as_ref().context("missing Roll")?;
    ensure!(
        booked.selection
            == Some(Selection {
                camera: 1,
                start: 12,
                end: 18
            })
            && booked.edits.len() == 3
            && booked
                .park
                .as_ref()
                .is_some_and(|p| p.finish == run.at && p.matched == run.at - p.at && p.matched > 0)
            && run.matched == 6 * run.repeats
            && run.return_publication.as_ref().is_some_and(|e| {
                let p = e.publication;
                p.kind == "present" && p.camera == Some(1) && p.source == Some(run.finish - 10)
            })
            && run.first_return == Some(run.finish),
        "incomplete stepped Roll trace"
    );
    eprintln!("Stepped cue trace: {}", serde_json::to_string(&booked)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        control::CueTrace,
        metrics::MissReason,
        telemetry::{Event, Log},
    };
    use std::fs::File;

    fn history(rows: impl IntoIterator<Item = Event>) -> Result<[Segment; 2]> {
        let dir = tempfile::tempdir()?;
        let mut log = Log::new(&File::open(dir.path())?, 100)?;
        for row in rows {
            log.record(row);
        }
        log.finish()?;
        snapshot(dir.path(), Some(100))
    }

    fn edit(kind: &'static str, at: u64, finish: u64) -> Event {
        Event {
            cue: Some(CueTrace { id: 2, end: 14 }),
            kind,
            tick: at - 3,
            due: at,
            finish: Some(finish),
            camera: Some(1),
            bus: Some("preview"),
            source: 12,
            ..Event::default()
        }
    }

    fn picture(due: u64, source: u64) -> Event {
        Event {
            kind: "present",
            bus: Some("preview"),
            camera: Some(1),
            source,
            tick: due,
            due,
            offset_us: Some(0),
            origin: Some(Origin::Insert),
            ..Event::default()
        }
    }

    #[test]
    fn cancelled_still_counts_only_publications_before_withdrawal() -> Result<()> {
        let freeze = edit("accepted_freeze", 33, 100);
        let cancel = |tick| Event {
            tick,
            ..edit("cancelled", 33, 100)
        };
        let back = Event {
            origin: Some(Origin::Return),
            ..picture(36, 26)
        };
        let rows = history([freeze, picture(33, 12), picture(35, 13), cancel(36), back])?;
        let park = trace(&rows, 2)?.park.unwrap();
        assert_eq!(
            (park.at, park.finish, park.matched, park.different),
            (33, 36, 1, 1)
        );
        assert_eq!(
            (park.unreported, park.first_unreported, park.first_return),
            (1, Some(34), Some(36))
        );
        let pending = trace(&history([freeze, cancel(31), picture(33, 12)])?, 2)?
            .park
            .unwrap();
        assert_eq!(
            (pending.finish, pending.matched, pending.unreported),
            (33, 0, 0)
        );
        assert!(pending.finish_publication.is_none());
        assert!(trace(&history([cancel(36), back])?, 2)?.park.is_none());
        Ok(())
    }

    #[test]
    fn roll_without_retained_trim_still_ends_the_freeze_at_the_moving_start() -> Result<()> {
        let rows = history([
            edit("accepted_freeze", 33, 100),
            picture(33, 12),
            edit("accepted_half", 40, 44),
            picture(39, 12),
            picture(40, 12),
        ])?;
        let result = trace(&rows, 2)?;
        let park = result.park.unwrap();
        assert_eq!((park.finish, park.matched, park.unreported), (40, 2, 5));
        assert_eq!(park.finish_publication.unwrap().publication.tick, 40);
        assert_eq!(result.roll.unwrap().matched, 1);
        Ok(())
    }

    #[test]
    fn quarter_roll_counts_only_its_own_preview_interval() -> Result<()> {
        let mut rows = vec![
            edit("accepted_freeze", 33, 100),
            Event {
                tick: 37,
                ..edit("trimmed", 33, 40)
            },
            edit("accepted_quarter", 40, 48),
        ];
        for tick in 39..=48 {
            rows.push(Event {
                bus: Some("programme"),
                ..picture(tick, 5)
            });
            rows.push(if tick == 48 {
                Event {
                    origin: Some(Origin::Return),
                    ..picture(tick, 38)
                }
            } else {
                picture(tick, 12 + tick.saturating_sub(40) / 4)
            });
        }
        let segments = history(rows)?;
        let trace = trace(&segments, 2)?;
        assert_eq!(trace.edits.len(), 3);
        let roll = trace.roll.unwrap();
        assert_eq!(
            (roll.matched, roll.unreported, roll.first_return),
            (8, 0, Some(48))
        );
        assert_eq!(roll.first_difference, None);
        Ok(())
    }

    #[test]
    fn a_late_missed_out_is_not_part_of_the_run_or_a_successful_return_picture() -> Result<()> {
        let mut rows = vec![edit("accepted_half", 40, 44)];
        rows.extend((40..44).map(|tick| picture(tick, 12 + (tick - 40) / 2)));
        rows.push(Event {
            kind: "miss",
            origin: Some(Origin::Return),
            offset_us: Some(20_001),
            reason: Some(MissReason::ReadPending),
            camera: Some(0),
            ..picture(44, 34)
        });
        let roll = trace(&history(rows)?, 2)?.roll.unwrap();
        assert_eq!((roll.matched, roll.late, roll.miss), (4, 0, 0));
        assert_eq!(roll.first_difference, None);
        let out = roll.return_publication.unwrap().publication;
        assert_eq!((out.tick, out.camera, out.source), (44, Some(0), Some(34)));
        assert_eq!(
            (out.kind, out.offset_us, out.reason),
            ("miss", 20_001, Some(MissReason::ReadPending))
        );
        Ok(())
    }

    #[test]
    fn another_insert_at_finish_does_not_imply_a_return() -> Result<()> {
        let rows = history([edit("accepted_half", 40, 44), picture(44, 12)])?;
        let roll = trace(&rows, 2)?.roll.unwrap();
        assert!(roll.return_publication.is_none());
        assert_eq!(
            roll.finish_publication.unwrap().origin,
            Some(Origin::Insert)
        );
        assert_eq!(roll.unreported, 4);
        Ok(())
    }

    #[test]
    fn rotated_park_and_missing_ticks_do_not_mask_misses_or_early_returns() -> Result<()> {
        let rows = history([
            edit("accepted_quarter", 40, 48),
            Event {
                offset_us: Some(20_000),
                ..picture(40, 12)
            },
            Event {
                kind: "miss",
                reason: Some(MissReason::ReadPending),
                ..picture(42, 12)
            },
            Event {
                camera: Some(0),
                ..picture(43, 12)
            },
            picture(44, 12),
            // Same camera and source as expected but already back on feed.
            Event {
                origin: Some(Origin::Return),
                ..picture(45, 13)
            },
            Event {
                kind: "black",
                camera: None,
                origin: Some(Origin::Base),
                ..picture(46, 0)
            },
        ])?;
        let roll = trace(&rows, 2)?.roll.unwrap();
        assert_eq!((roll.matched, roll.late, roll.different), (1, 1, 3));
        assert_eq!((roll.miss, roll.black, roll.unreported), (1, 1, 2));
        assert_eq!(
            roll.difference_publication.unwrap().publication.reason,
            Some(MissReason::ReadPending)
        );
        assert_eq!(roll.return_publication.unwrap().publication.tick, 45);
        assert!(roll.finish_publication.is_none());
        assert_eq!(
            (
                roll.first_unreported,
                roll.first_difference,
                roll.first_return
            ),
            (Some(41), Some(42), Some(45))
        );
        Ok(())
    }

    #[test]
    fn absent_or_conflicting_edits_never_imply_playback() -> Result<()> {
        let park = edit("accepted_freeze", 33, 100);
        let cancel = Event {
            tick: 35,
            ..edit("cancelled", 33, 100)
        };
        let half = edit("accepted_half", 40, 44);
        let rows = history([park, cancel, picture(40, 12)])?;
        assert!(trace(&rows, 2)?.roll.is_none());
        assert!(trace(&rows, 3).is_err());
        for invalid in [
            vec![cancel, half],
            vec![half, half],
            vec![
                park,
                Event {
                    camera: Some(0),
                    ..half
                },
            ],
            vec![edit("accepted_half", 40, 48)],
        ] {
            assert!(trace(&history(invalid)?, 2).is_err());
        }
        let roll = trace(&history([half])?, 2)?.roll.unwrap();
        assert_eq!((roll.unreported, roll.first_unreported), (4, Some(40)));
        Ok(())
    }
}
