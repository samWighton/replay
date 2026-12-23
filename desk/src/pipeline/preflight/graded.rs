//! Join independent input and processor probes by Flow and absolute Grain.
//! No extrapolation beyond the intersection, even if both reports pass.
use super::{Lane, Report, ordered, uuid};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Receiver {
    history: Option<[usize; 2]>,
    capture_lag: usize,
    maximum_lag: usize,
    #[serde(default)]
    publication_offset: usize,
    input_flows: [String; 2],
    input_sources: [String; 2],
    grades: [Grade; 1],
    sample: Sample,
    #[serde(default)]
    proxy_flows: Vec<String>,
}
#[derive(Deserialize)]
struct Grade {
    flow: String,
    parents: [String; 1],
    process_list: String,
}
#[derive(Deserialize)]
struct Sample {
    #[serde(default)]
    slowest_checks: Vec<super::Check>,
    first_grain: u64,
    first_probe_tick: u64,
    frames: usize,
    angles: [Lane; 2],
    overruns: Vec<usize>,
    peak_finish_us: u64,
    clean: bool,
    #[serde(default)]
    proxies: Vec<Lane>,
    current: Option<super::Current>,
}

pub(super) struct Comparison {
    flow: String,
    process_id: String,
    pub start: usize,
    pub end: usize,
    pub lag: usize,
    pub limit: usize,
    pub camera: char,
    pub process: String,
    pub complete: usize,
    offset: usize,
    lanes: [Lane; 2],
}

impl Receiver {
    pub fn join(self, input: &Report) -> Result<Comparison> {
        let [parent, child] = self.input_flows;
        let [grade] = self.grades;
        let angle = input
            .input_flows
            .iter()
            .position(|id| id == &parent)
            .context("Relay Flow is not an HQ input")?;
        let source = &self.input_sources[0];
        ensure!(
            uuid(source)
                && self.input_sources[1] == *source
                && input
                    .input_sources
                    .as_ref()
                    .and_then(|ids| ids[angle].as_ref())
                    == Some(source),
            "Expected matching production Source on relay and grade"
        );
        ensure!(
            uuid(&child)
                && !input.input_flows.contains(&child)
                && !input.proxy_flows.contains(&child)
                && grade.flow == child
                && grade.parents[0] == parent
                && grade.process_list.len() <= 256
                && !grade.process_list.trim().is_empty()
                && !grade.process_list.chars().any(char::is_control),
            "Expected original Flow then its processed child"
        );
        let s = self.sample;
        ensure!(
            self.proxy_flows.is_empty()
                && s.proxies.is_empty()
                && s.current.is_none()
                && (1..=1500).contains(&s.frames)
                && input.publication_offset == self.publication_offset
                && self.capture_lag > input.capture_lag
                && self.capture_lag <= self.maximum_lag
                && self.maximum_lag <= 1800
                && s.first_grain
                    .checked_add((self.capture_lag + s.frames) as u64)
                    .is_some()
                && s.first_probe_tick == s.first_grain + self.capture_lag as u64,
            "Expected a later, HQ-only receiver sample with matching publication offset"
        );
        ensure!(
            ordered(&s.overruns, s.frames + 1)
                && s.overruns.is_empty() == (s.peak_finish_us < 20000)
                && s.angles.iter().all(|l| l.valid(s.frames))
                && s.clean
                    == (s.overruns.is_empty() && s.angles.iter().all(|l| l.unavailable.is_empty())),
            "Inconsistent receiver evidence"
        );
        let a = &input.sample;
        if !s.overruns.is_empty() {
            let detail = super::overrun_detail(
                &s.slowest_checks,
                &s.overruns,
                s.first_probe_tick,
                s.peak_finish_us,
            )
            .unwrap_or_else(|| format!("{} receiver overruns", s.overruns.len()));
            anyhow::bail!(
                "Receiver lag {}: {detail}. Repeat before comparing.",
                self.capture_lag
            );
        }
        ensure!(a.overruns() == 0, "Input probe overran. {}", input.advice());
        let first = a.first_grain.max(s.first_grain);
        let last = (a.first_grain + a.frames as u64).min(s.first_grain + s.frames as u64);
        ensure!(first < last, "No common source Grains");
        let start = (first - a.first_grain) as usize;
        let end = (last - a.first_grain) as usize;
        let offset = (first - s.first_grain) as usize;
        let complete = (start..end)
            .filter(|&i| !a.missing(i) && !s.angles.iter().any(|l| l.missing(i - start + offset)))
            .count();
        let name = grade
            .process_list
            .strip_prefix("urn:uuid:")
            .unwrap_or(&grade.process_list);
        Ok(Comparison {
            start,
            end,
            offset,
            complete,
            lag: self.capture_lag,
            limit: super::lag_limit(self.history, self.publication_offset, self.maximum_lag),
            camera: if angle == 0 { 'A' } else { 'B' },
            process: if name.chars().count() > 20 {
                format!("{}…", name.chars().take(16).collect::<String>())
            } else {
                name.to_owned()
            },
            lanes: s.angles,
            flow: child,
            process_id: grade.process_list,
        })
    }
}

impl Comparison {
    fn available(&self, input: &Report, i: usize) -> bool {
        !input.sample.missing(i)
            && !self
                .lanes
                .iter()
                .any(|l| l.missing(i - self.start + self.offset))
    }
    fn restrict(&mut self, input: &Report, start: usize, end: usize) {
        self.offset += start - self.start;
        self.start = start;
        self.end = end;
        self.complete = (start..end).filter(|&i| self.available(input, i)).count();
    }
    pub fn compare(&mut self, input: &Report, later: &mut Self) -> Result<Delta> {
        ensure!(
            self.camera == later.camera
                && self.flow == later.flow
                && self.process_id == later.process_id,
            "Expected identical camera, grade Flow and ProcessList"
        );
        ensure!(self.lag < later.lag, "Second receiver must sample later");
        let start = self.start.max(later.start);
        let end = self.end.min(later.end);
        ensure!(start < end, "No Grains in common across all three probes");
        self.restrict(input, start, end);
        later.restrict(input, start, end);
        let mut delta = Delta {
            first_grain: input.sample.first_grain + start as u64,
            frames: end - start,
            early_lag: self.lag,
            later_lag: later.lag,
            early_complete: self.complete,
            later_complete: later.complete,
            gained: vec![],
            lost: vec![],
            failed_both: vec![],
        };
        for i in start..end {
            let grain = input.sample.first_grain + i as u64;
            match (self.available(input, i), later.available(input, i)) {
                (false, true) => delta.gained.push(grain),
                (true, false) => delta.lost.push(grain),
                (false, false) => delta.failed_both.push(grain),
                (true, true) => {}
            }
        }
        Ok(delta)
    }
    pub fn diagnosis(&self, report: &Report, i: usize) -> (&'static str, u32) {
        use super::{AMBER, BLUE, MINT};
        let j = i - self.start + self.offset;
        let [relay, grade] = &self.lanes;
        let camera = usize::from(self.camera == 'B');
        if report.sample.angles[camera].missing(i) {
            return (
                "HQ missed at input. A later relay cannot clear that miss.",
                AMBER,
            );
        }
        match (relay.missing(j), grade.missing(j)) {
            (true, true) => (
                "Relay and grade missed. Check the processor’s input and skipped Grains.",
                AMBER,
            ),
            (true, false) => (
                "Grade available but relay missed. Check relay publication.",
                AMBER,
            ),
            (false, true) if grade.seen_one_tick_later.binary_search(&j).is_ok() => (
                "Relay available. Grade seen 20 ms later. Check receiver lag and history.",
                BLUE,
            ),
            (false, true) => (
                "Relay available. Grade absent twice. Check processor faults.",
                AMBER,
            ),
            (false, false) if report.sample.missing(i) => {
                let s = &report.sample;
                if s.angles[1 - camera].missing(i) {
                    return (
                        if camera == 0 {
                            "HQ B missed at input. Relay and grade A available."
                        } else {
                            "HQ A missed at input. Relay and grade B available."
                        },
                        AMBER,
                    );
                }
                if let Some(current) = &s.current
                    && (0..2).all(|lane| !s.lanes()[lane].1.missing(i))
                {
                    let missing = current
                        .unavailable
                        .each_ref()
                        .map(|v| v.binary_search(&i).is_ok());
                    return (
                        match missing {
                            [true, true] => {
                                "Current proxies A + B missed · both available at +20 ms. Grade available."
                            }
                            [true, false] => {
                                "Current proxy A missed · available at +20 ms. Grade available."
                            }
                            [false, true] => {
                                "Current proxy B missed · available at +20 ms. Grade available."
                            }
                            _ => unreachable!("complete inputs"),
                        },
                        BLUE,
                    );
                }
                ("Relay and grade available. Check proxy sampling.", AMBER)
            }
            _ => ("All checks available for this Grain.", MINT),
        }
    }
    pub fn lane(&self, lane: usize, i: usize) -> (&Lane, usize) {
        (&self.lanes[lane], i - self.start + self.offset)
    }
    pub fn next(&self, input: &Report, from: usize) -> Option<usize> {
        (from..self.end)
            .chain(self.start..from)
            .find(|&i| !self.available(input, i))
    }
}

#[derive(serde::Serialize)]
pub(super) struct Delta {
    first_grain: u64,
    frames: usize,
    early_lag: usize,
    later_lag: usize,
    early_complete: usize,
    later_complete: usize,
    pub gained: Vec<u64>,
    pub lost: Vec<u64>,
    pub failed_both: Vec<u64>,
}
impl Delta {
    pub fn label(&self, lag: usize) -> String {
        let target = if lag == self.early_lag {
            self.later_lag
        } else {
            self.early_lag
        };
        format!(
            "Later +{} ms: {} gained · {} lost · {} failed both     L  Switch to lag {target} ›",
            (self.later_lag - self.early_lag) * 20,
            self.gained.len(),
            self.lost.len(),
            self.failed_both.len()
        )
    }
}
