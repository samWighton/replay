//! Recompute one published grade from the other bus's exact parent picture.
use crate::{Snapshot, compare, saved};
use anyhow::{Context, Result, ensure};
use replay_processing::{clf, v210};
use std::path::Path;

#[derive(Debug, PartialEq)]
struct Pair {
    parent_bus: usize,
    source_grain: u64,
    output_grain: u64,
    parent_flow: String,
    graded_flow: String,
}

fn aligned(s: &Snapshot) -> Result<(Pair, &crate::Grade)> {
    let published = |bus: &str, report: &Option<crate::output::Report>| {
        report
            .as_ref()
            .and_then(|r| r.published_input())
            .with_context(|| format!("{bus} has no published camera picture"))
    };
    let (a, source) = published("programme", &s.programme_output)?;
    let (b, other) = published("preview", &s.preview_output)?;
    ensure!(
        source == other,
        "different source ticks: programme {source}, preview {other}"
    );
    let input = |i: usize| {
        s.inputs
            .get(i)
            .and_then(Option::as_ref)
            .context("missing input")
    };
    let buses = [input(a)?, input(b)?];
    ensure!(buses[0].flow != buses[1].flow, "same Flow on both buses");
    let linked = |i: usize| {
        buses[1 - i].grade.as_ref().and_then(|g| g.parent.as_ref()) == Some(&buses[i].flow)
    };
    let parent_bus = match (linked(0), linked(1)) {
        (true, false) => 0,
        (false, true) => 1,
        _ => anyhow::bail!("expected one direct parent relationship"),
    };
    let child = buses[1 - parent_bus];
    let grade = child.grade.as_ref().context("missing grade")?;
    ensure!(
        grade.process_list.as_ref().is_some_and(|id| !id.is_empty()),
        "missing ProcessList ID"
    );
    Ok((
        Pair {
            parent_bus,
            output_grain: s
                .inspection
                .epoch
                .checked_add(s.inspection.tick.checked_sub(1).context("no publication")?)
                .context("output Grain overflow")?,
            source_grain: s
                .inspection
                .epoch
                .checked_add(source)
                .context("source Grain overflow")?,
            parent_flow: buses[parent_bus].flow.clone(),
            graded_flow: child.flow.clone(),
        },
        grade,
    ))
}

pub fn alignment(s: &Snapshot) -> Option<(String, bool)> {
    if s.inputs[1].is_none() || !s.inputs.iter().flatten().any(|i| i.grade.is_some()) {
        return None;
    }
    Some(match aligned(s) {
        Ok((p, _)) => {
            let buses = ["programme", "preview"];
            (
                format!(
                    "Grade pair aligned   ·   {} parent → {} grade   ·   source Grain {}   ·   output Grain {}   ·   pixels unchecked",
                    buses[p.parent_bus],
                    buses[1 - p.parent_bus],
                    p.source_grain,
                    p.output_grain
                ),
                true,
            )
        }
        Err(e) => (format!("Grade comparison unavailable   ·   {e}"), false),
    })
}

fn pair(s: &Snapshot, t: &clf::Transform) -> Result<Pair> {
    let (pair, grade) = aligned(s)?;
    ensure!(
        grade.process_list.as_deref() == Some(t.id.as_str()),
        "ProcessList ID mismatch"
    );
    ensure!(
        grade.profile.as_deref().is_none_or(|p| p == t.profile()),
        "broadcast profile mismatch"
    );
    ensure!(
        grade
            .clipping
            .as_deref()
            .is_none_or(|c| c == t.clipping.token()),
        "output clipping mismatch"
    );
    Ok(pair)
}

pub fn run(file: &Path, path: &Path, mode: Option<&str>) -> Result<()> {
    let t = clf::load(file)?;
    let (s, frames) = saved::pictures(path)?;
    let p = pair(&s, &t)?;
    let mut expected = vec![0; v210::FRAME_BYTES];
    t.frame(&frames[p.parent_bus], &mut expected)?;
    let actual = &frames[1 - p.parent_bus];
    let first_difference = expected.iter().zip(actual).position(|(x, y)| x != y);
    let exact = first_difference.is_none();
    let bus = ["preview", "programme"][p.parent_bus];
    let result = if exact { "byte match" } else { "byte mismatch" };
    if mode == Some("--json") {
        println!(
            "{}",
            serde_json::json!({
                "kind":"grade_verification","byte_match":exact,"graded_bus":bus,
                "source_grain":p.source_grain,"parent":p.parent_flow,"graded":p.graded_flow,
                "output_grain":p.output_grain,"first_different_byte":first_difference,
                "process_list":t.id,"profile":t.profile(),"clipping":t.clipping.token(),
                "short_decimals":t.short_decimals(),"warning":t.warning(),
                "difference":v210::difference(&expected,actual)?
            })
        );
        ensure!(exact, "published grade differs from recomputed v210");
        return Ok(());
    }
    let description = format!(
        "Recomputed vs {bus}   ·   source Grain {}   ·   {result}   ·   {}",
        p.source_grain, t.id
    );
    if mode == Some("--png") {
        eprintln!("{description}");
    }
    compare::show_diff(&expected, actual, mode == Some("--png"), description)
}

#[cfg(test)]
mod tests {
    use super::*;
    use replay_processing::{Cube, clf::Clipping};

    #[test]
    fn provenance_tracks_published_pictures_in_either_order() -> Result<()> {
        let mut data: serde_json::Value =
            serde_json::from_str(include_str!("../monitor-example.json"))?;
        let decode = |d: &serde_json::Value| crate::decode(d.to_string().as_bytes());
        let t = clf::Transform::from_cube(
            data["inputs"][1]["grade"]["process_list"]
                .as_str()
                .unwrap()
                .into(),
            Clipping::SdiClip,
            Cube::new(vec![[0.; 3]; 33 * 33 * 33].into())?,
        );
        assert!(pair(&decode(&data)?, &t).is_err()); // substitution
        let (line, ok) = alignment(&decode(&data)?).unwrap();
        assert!(!ok && line.contains("preview has no published camera picture"));
        data["preview_output"] = data["programme_output"].clone();
        data["preview_output"]["latest"]["camera"] = 1.into();
        let mut expected = pair(&decode(&data)?, &t)?;
        assert_eq!(
            (
                expected.parent_bus,
                expected.source_grain,
                expected.output_grain
            ),
            (0, 103, 109)
        );
        data["programme_output"]["latest"]["camera"] = 1.into();
        data["preview_output"]["latest"]["camera"] = 0.into();
        expected.parent_bus = 1;
        assert_eq!(pair(&decode(&data)?, &t)?, expected);
        let (line, ok) = alignment(&decode(&data)?).unwrap();
        assert!(
            ok && line.contains("preview parent → programme grade")
                && line.contains("pixels unchecked")
        );
        for field in ["process_list", "parent", "profile", "clipping"] {
            let mut bad = data.clone();
            bad["inputs"][1]["grade"][field] = "different".into();
            assert!(pair(&decode(&bad)?, &t).is_err(), "{field}");
        }
        data["preview_output"]["latest"]["source"] = 2.into();
        assert!(pair(&decode(&data)?, &t).is_err());
        let (line, ok) = alignment(&decode(&data)?).unwrap();
        assert!(!ok && line.contains("programme 3, preview 2"));
        data["inputs"][1]["grade"] = serde_json::Value::Null;
        assert!(alignment(&decode(&data)?).is_none());
        Ok(())
    }
}
