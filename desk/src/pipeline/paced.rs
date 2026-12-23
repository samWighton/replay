//! Read-only measured trial. Align by release time, never by array length.
use super::{AMBER, BLUE, MINT, MUTED, PANEL, row, text};
use anyhow::{Result, ensure};
use gpui::{
    Application, Bounds, Context, MouseButton, Pixels, Window, WindowBounds, WindowOptions, canvas,
    div, prelude::*, px, relative, rgb, size,
};
use serde::Deserialize;
use std::{cell::Cell, io::Read, path::Path, rc::Rc};

#[derive(Deserialize)]
struct Trial {
    #[serde(default = "legacy_budget")]
    render_ticks: usize,
    #[serde(default = "still")]
    loop_frames: usize,
    #[serde(default)]
    refill: bool,
    #[serde(default)]
    between_tick_starts: usize,
    stages: Option<Vec<Stage>>,
    grade_insert: Option<Stage>,
    schema: String,
    offline: bool,
    hz: usize,
    frames: usize,
    workers: usize,
    lead: usize,
    pause_ticks: usize,
    pause_offsets: [usize; 2],
    edit_offset: usize,
    insert: [usize; 2],
    finish_margin_us: Vec<Option<i64>>,
    missed: Vec<usize>,
    verified: usize,
    verification_overran_presentation: Vec<usize>,
    proxies: Option<Proxies>,
    mxl: Option<Output>,
    arrival_trace: Option<Arrivals>,
    disk: Option<Disk>,
    jobs: Option<usize>,
    clean: bool,
    hq_clean: bool,
}

fn legacy_budget() -> usize {
    5
}

fn still() -> usize {
    1
}

#[derive(Deserialize)]
struct Stage {
    edge: usize,
    id: Option<String>,
    description: Option<String>,
}

impl Stage {
    fn label(&self) -> String {
        let id = self.id.as_deref().unwrap_or("");
        let id = id.strip_prefix("urn:uuid:").unwrap_or(id);
        let short: String = id.chars().filter(|c| !c.is_control()).take(8).collect();
        let description = self.description.as_deref().unwrap_or("").trim();
        let label: String = description
            .chars()
            .filter(|c| !c.is_control())
            .take(42)
            .collect();
        let ellipsis = if description.chars().count() > 42 {
            "…"
        } else {
            ""
        };
        if label.is_empty() {
            format!("CLF {short}")
        } else {
            format!("{label}{ellipsis} ({short})")
        }
    }
}

#[derive(Deserialize)]
struct Arrivals {
    recorded_at: Vec<Option<u64>>,
    pressure_ticks: usize,
    latest_read_age: u64,
}

#[derive(Deserialize)]
struct Disk {
    private: Option<PrivateInputs>,
    rolling: Option<Rolling>,
    reads: [usize; 2],
    pressure_ticks: usize,
    input_copies: usize,
    peak_copy_us: u64,
    unready_at_delivery: Vec<usize>,
}

#[derive(Deserialize)]
struct PrivateInputs {
    depth: usize,
    buffers: usize,
    reused: Vec<usize>,
}

#[derive(Deserialize)]
struct Rolling {
    first_source: usize,
    arrival_ticks: usize,
    history: usize,
    gap_masks: Vec<u8>,
    submit_us: Option<Vec<u64>>,
    evictions: [usize; 2],
    clean: bool,
}

impl Rolling {
    fn validate(&self, frames: usize, preroll: usize) -> Result<()> {
        ensure!(
            self.arrival_ticks == 450
                && self.first_source == 49 - preroll
                && self.history == 64
                && self.gap_masks.len() == frames + preroll
                && self.gap_masks.iter().all(|&m| m <= 3)
                && self
                    .submit_us
                    .as_ref()
                    .is_none_or(|times| times.len() == self.gap_masks.len())
                && self.clean == (self.gap_masks.iter().all(|&m| m == 0) && self.late() == 0),
            "Inconsistent rolling capture evidence"
        );
        for (camera, &count) in self.evictions.iter().enumerate() {
            let recorded = self.first_source
                + self
                    .gap_masks
                    .iter()
                    .filter(|&&mask| mask & (1 << camera) == 0)
                    .count();
            ensure!(
                count == recorded.saturating_sub(self.history),
                "Inconsistent ring turnover"
            );
        }
        Ok(())
    }

    fn late(&self) -> usize {
        self.submit_us
            .iter()
            .flatten()
            .filter(|&&us| us >= 20_000)
            .count()
    }
}

#[derive(Deserialize)]
struct Proxies {
    encoder: Option<Encoder>,
    late_skipped_masks: Option<Vec<[u8; 2]>>,
    input_files: Option<usize>,
    per_camera: Option<[CameraCost; 8]>,
    skipped_pictures: Option<usize>,
    cameras: usize,
    lanes: usize,
    sets: usize,
    preroll: usize,
    complete: usize,
    over_period: usize,
    last_proxy_us: Vec<Option<u64>>,
    clean: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Encoder {
    Image,
    Libjpeg,
}

#[derive(Deserialize)]
struct CameraCost {
    camera: String,
    skipped: usize,
    jpeg_bytes: u64,
    p95_us: Option<u64>,
    max_us: Option<u64>,
    over_period: usize,
}

impl Proxies {
    fn faults_at(&self, slot: usize) -> [u8; 2] {
        if let Some(masks) = &self.late_skipped_masks {
            return masks.get(slot).copied().unwrap_or_default();
        }
        // Older reports only distinguish the two set-level failure kinds.
        match self.last_proxy_us.get(slot) {
            Some(None) => [0, 1],
            Some(Some(us)) if *us > 20_000 => [1, 0],
            _ => [0, 0],
        }
    }

    fn validate_faults(&self) -> Result<()> {
        let Some(faults) = &self.late_skipped_masks else {
            return Ok(());
        };
        let cameras = self
            .per_camera
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing camera costs"))?;
        ensure!(faults.len() == self.sets, "Missing proxy releases");
        for (&[late, skipped], sample) in faults.iter().zip(&self.last_proxy_us) {
            ensure!(
                late & skipped == 0
                    && (skipped != 0) == sample.is_none()
                    && sample.is_none_or(|us| (us > 20_000) == (late != 0)),
                "Inconsistent proxy release"
            );
        }
        for (i, camera) in cameras.iter().enumerate() {
            let count = |field: usize| faults.iter().filter(|m| m[field] & (1 << i) != 0).count();
            ensure!(
                count(0) == camera.over_period && count(1) == camera.skipped,
                "Inconsistent proxy incidents for {}",
                camera.camera
            );
        }
        Ok(())
    }

    fn release_label(&self, slot: usize) -> Option<String> {
        let mut label = match self.last_proxy_us.get(slot)? {
            Some(us) => format!("Last of eight proxies   ·   {:.3} ms", *us as f64 / 1000.),
            None => "Proxy set incomplete".to_owned(),
        };
        if let Some(&[late, skipped]) = self
            .late_skipped_masks
            .as_ref()
            .and_then(|sets| sets.get(slot))
        {
            for (cause, mask) in [("Skipped", skipped), ("Late", late)] {
                if mask != 0 {
                    let names: String = ('A'..='H')
                        .enumerate()
                        .filter_map(|(i, c)| (mask & (1 << i) != 0).then_some(c))
                        .collect();
                    label.push_str(&format!("   ·   {cause}: {names}"));
                }
            }
        }
        Some(label)
    }

    fn validate_cameras(&self) -> Result<()> {
        self.validate_faults()?;
        let Some(cameras) = &self.per_camera else {
            return Ok(());
        };
        ensure!(
            matches!(self.input_files, Some(2 | 8)),
            "Missing proxy fixture count"
        );
        for (c, label) in cameras.iter().zip(["A", "B", "C", "D", "E", "F", "G", "H"]) {
            let n = self
                .sets
                .checked_sub(c.skipped)
                .ok_or_else(|| anyhow::anyhow!("Invalid skipped count"))?;
            ensure!(
                c.camera == label
                    && c.over_period <= n
                    && c.skipped <= self.sets - self.complete
                    && (c.jpeg_bytes > 0) == (n > 0)
                    && c.p95_us.is_some() == (n > 0)
                    && c.max_us.is_some() == (n > 0)
                    && c.p95_us <= c.max_us
                    && (c.over_period > 0) == c.max_us.is_some_and(|v| v > 20_000),
                "Inconsistent proxy camera {label}"
            );
        }
        ensure!(
            self.skipped_pictures == Some(cameras.iter().map(|c| c.skipped).sum())
                && cameras.iter().map(|c| c.over_period).sum::<usize>() >= self.over_period
                && (!self.clean || cameras.iter().all(|c| c.over_period == 0)),
            "Inconsistent proxy totals"
        );
        Ok(())
    }

    fn workload(&self) -> Option<String> {
        let cameras = self.per_camera.as_ref()?;
        let mbps = cameras.iter().map(|c| c.jpeg_bytes as f64).sum::<f64>() * 8. * 50.
            / self.sets as f64
            / 1e6;
        let worst = cameras
            .iter()
            .filter_map(|c| Some((c.p95_us?, &c.camera)))
            .max();
        let timing = worst.map_or_else(
            || "No images encoded".into(),
            |(us, name)| format!("Highest p95: {name} · {:.3} ms", us as f64 / 1000.),
        );
        let codec = match self.encoder {
            Some(Encoder::Image) => "JPEG (image)",
            Some(Encoder::Libjpeg) => "libjpeg",
            None => "JPEG",
        };
        Some(format!(
            "{} input files   ·   {codec} payload {mbps:.2} Mbit/s   ·   {timing}   ·   {} skipped",
            self.input_files?, self.skipped_pictures?
        ))
    }
}

#[derive(Deserialize)]
struct Output {
    first: u64,
    offset_us: Vec<Option<u64>>,
    black_staged: Vec<usize>,
    read_back: usize,
    skipped: usize,
    late: usize,
    clean: bool,
}

impl Output {
    fn problem(&self, i: usize) -> Option<&'static str> {
        match self.offset_us[i] {
            None => Some("Skipped"),
            Some(us) if us >= 20_000 => Some("Late"),
            _ if self.black_staged.binary_search(&i).is_ok() => Some("Black"),
            _ => None,
        }
    }
}

impl Trial {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == "replay-paced-1"
                && self.offline
                && self.hz == 50
                && (150..=3000).contains(&self.frames)
                && (1..=8).contains(&self.loop_frames)
                && self.between_tick_starts <= self.frames + 3
                && (self.refill || self.between_tick_starts == 0)
                && (1..=8).contains(&self.workers)
                && self.lead <= 24
                && (1..=16).contains(&self.render_ticks)
                && self
                    .stages
                    .as_ref()
                    .is_none_or(|stages| (1..=2).contains(&stages.len())
                        && stages.iter().all(|s| matches!(s.edge, 33 | 65)))
                && self.pause_ticks <= 20
                && self.pause_offsets == [35, 60]
                && (51..=99 - self.render_ticks).contains(&self.edit_offset)
                && self.insert == [100, 103],
            "Expected a replay-paced-1 trial"
        );
        let overruns = &self.verification_overran_presentation;
        if let Some(alt) = &self.grade_insert {
            let Some([original]) = self.stages.as_deref() else {
                anyhow::bail!("Expected one original grade")
            };
            ensure!(
                matches!(alt.edge, 33 | 65)
                    && alt.id != original.id
                    && [&original.id, &alt.id]
                        .into_iter()
                        .all(|id| id.as_ref().is_some_and(|s| !s.trim().is_empty()
                            && s.len() <= 256
                            && !s.chars().any(char::is_control))),
                "Invalid grade change"
            );
        }
        let valid = |indices: &[usize]| {
            indices.iter().all(|&i| i < self.frames) && indices.windows(2).all(|p| p[0] < p[1])
        };
        ensure!(
            self.finish_margin_us.len() == self.frames
                && valid(&self.missed)
                && valid(overruns)
                && overruns.iter().all(|i| !self.missed.contains(i))
                && self.verified == self.frames - self.missed.len()
                && self.hq_clean == (self.missed.is_empty() && overruns.is_empty())
                && self
                    .finish_margin_us
                    .iter()
                    .enumerate()
                    .all(|(i, m)| m.is_some_and(|us| us >= 0) || self.missed.contains(&i)),
            "Inconsistent HQ evidence"
        );
        if let Some(p) = &self.proxies {
            let complete = p.last_proxy_us.iter().flatten().count();
            let late = p
                .last_proxy_us
                .iter()
                .flatten()
                .filter(|&&n| n > 20_000)
                .count();
            ensure!(
                p.cameras == 8
                    && matches!(p.lanes, 2 | 4 | 8)
                    && p.preroll == self.preroll()
                    && p.sets == self.frames + p.preroll
                    && p.last_proxy_us.len() == p.sets
                    && p.complete == complete
                    && p.over_period == late
                    && p.clean == (late == 0 && complete == p.sets),
                "Inconsistent proxy evidence"
            );
            p.validate_cameras()?;
        }
        if let Some(d) = &self.disk {
            let hits = d.private.as_ref().map_or(0, |p| p.reused.len());
            if let Some(p) = &d.private {
                ensure!(p.depth<=24 && p.buffers==self.workers+p.depth+p.depth.min(3)
                    && hits<=p.depth.min(3) && (hits==0 || self.grade_insert.is_some())
                    && valid(&p.reused) && p.reused.iter().all(|&i|(100..103).contains(&i)
                    && self.finish_margin_us[i].is_some()),"Inconsistent processor input reuse");
            }
            ensure!(
                self.arrival_trace.is_none()
                    && self.frames <= 200
                    && d.input_copies <= self.frames + 3
                    && self.jobs == Some(d.input_copies + hits)
                    && if self.grade_insert.is_some() {
                        d.reads[0] <= self.frames + 3 && d.reads[1] == 0
                    } else {
                        d.reads[0] <= self.frames && d.reads[1] <= 3
                    }
                    && (self.verified..=d.reads.iter().sum()).contains(&d.input_copies)
                    && valid(&d.unready_at_delivery)
                    && d.unready_at_delivery
                        .iter()
                        .all(|&i| self.missed.contains(&i) && self.finish_margin_us[i].is_none()),
                "Inconsistent direct I/O evidence"
            );
            if let Some(r) = &d.rolling {
                r.validate(self.frames, self.preroll())?;
            }
        }
        if let Some(trace) = &self.arrival_trace {
            ensure!(
                self.frames == 200
                    && trace.recorded_at.len() == self.frames
                    && trace.latest_read_age == 500 - 2 - self.render_ticks as u64
                    && trace.recorded_at.iter().enumerate().all(|(i, at)| {
                        let earliest = i as u64;
                        let deadline = earliest + trace.latest_read_age;
                        at.is_none_or(|t| t >= earliest)
                            && (at.is_some_and(|t| t <= deadline)
                                || self.finish_margin_us[i].is_none())
                    }),
                "Inconsistent recorded arrivals"
            );
        }
        if let Some(o) = &self.mxl {
            let read = o.offset_us.iter().flatten().count();
            let late = o
                .offset_us
                .iter()
                .flatten()
                .filter(|&&us| us >= 20_000)
                .count();
            ensure!(
                o.offset_us.len() == self.frames
                    && o.first > 0
                    && o.first.checked_add(self.frames as u64).is_some()
                    && o.black_staged == self.missed
                    && o.read_back == read
                    && o.skipped == self.frames - read
                    && o.late == late
                    && o.clean == (read == self.frames && late == 0 && self.missed.is_empty()),
                "Inconsistent MXL evidence"
            );
        }
        ensure!(
            self.clean
                == (self.hq_clean
                    && self.rolling().is_none_or(|r| r.clean)
                    && self.proxies.as_ref().is_none_or(|p| p.clean)
                    && self.mxl.as_ref().is_none_or(|o| o.clean)),
            "Inconsistent trial verdict"
        );
        Ok(())
    }

    fn preroll(&self) -> usize {
        self.lead + self.render_ticks + 1
    }
    fn rolling(&self) -> Option<&Rolling> {
        self.disk.as_ref()?.rolling.as_ref()
    }
    fn capture_gap(&self, slot: usize) -> u8 {
        self.rolling()
            .and_then(|r| r.gap_masks.get(slot))
            .copied()
            .unwrap_or(0)
    }
    fn ingest_faults(&self, slot: usize) -> u8 {
        let late = self
            .rolling()
            .and_then(|r| r.submit_us.as_ref()?.get(slot))
            .is_some_and(|&us| us >= 20_000);
        self.capture_gap(slot) | (u8::from(late) << 2)
    }
    fn len(&self) -> usize {
        self.preroll() + self.frames + usize::from(self.mxl.is_some())
    }

    fn handoff(&self, slot: usize) -> Option<usize> {
        slot.checked_sub(self.preroll())
            .filter(|&i| i < self.frames)
    }

    fn publication(&self, slot: usize) -> Option<(&Output, usize)> {
        Some((self.mxl.as_ref()?, self.handoff(slot.checked_sub(1)?)?))
    }

    fn page_target(&self, start: usize) -> Option<usize> {
        (start..(start + PAGE).min(self.len())).find(|&i| self.fault(i))
    }

    fn setup(&self) -> String {
        let pauses = if self.pause_ticks == 0 {
            "No pauses".into()
        } else {
            format!("2 × {} ms pause", self.pause_ticks * 20)
        };
        let mode = if self.refill {
            format!("{} between-tick starts", self.between_tick_starts)
        } else {
            "Tick starts only".into()
        };
        format!(
            "Offline 50 Hz   ·   {} workers   ·   {} extra ticks   ·   {pauses}   ·   {mode}",
            self.workers, self.lead
        )
    }

    fn no_start(&self, i: usize) -> String {
        if let Some(d) = &self.disk {
            return if d.unready_at_delivery.contains(&i) {
                "Disk input unavailable at latest start".into()
            } else {
                "Disk input ready but HQ job did not start".into()
            };
        }
        if let Some(t) = &self.arrival_trace {
            let Some(at) = t.recorded_at[i] else {
                return "HQ input gap in arrival trace".into();
            };
            let deadline = i as u64 + t.latest_read_age;
            if at > deadline {
                return format!(
                    "HQ recorded {} ticks after latest read start",
                    at - deadline
                );
            }
        }
        "HQ job did not start".into()
    }
    fn hq_fault(&self, i: usize) -> bool {
        self.missed.binary_search(&i).is_ok()
            || self
                .verification_overran_presentation
                .binary_search(&i)
                .is_ok()
    }
    fn fault(&self, slot: usize) -> bool {
        self.ingest_faults(slot) != 0
            || self.handoff(slot).is_some_and(|i| self.hq_fault(i))
            || self
                .publication(slot)
                .is_some_and(|(o, i)| o.problem(i).is_some())
            || self
                .proxies
                .as_ref()
                .is_some_and(|p| p.faults_at(slot) != [0, 0])
    }
    // Skip a sustained run of the same failure, but stop if the other
    // path fails during it or delayed proxies turn into a missing set.
    fn incident(&self, slot: usize) -> bool {
        let state = |i: usize| {
            let hq = self.handoff(i).and_then(|f| {
                self.hq_fault(f).then(|| match self.finish_margin_us[f] {
                    None => "no start",
                    Some(n) if n < 0 => "late",
                    Some(_) if self.missed.contains(&f) => "unavailable",
                    Some(_) => "overrun",
                })
            });
            let proxy = self.proxies.as_ref().map_or([0, 0], |p| p.faults_at(i));
            (
                hq,
                proxy,
                self.publication(i).and_then(|(o, i)| o.problem(i)),
            )
        };
        let (hq, proxy, output) = state(slot);
        let (old_hq, old_proxy, old_output) =
            slot.checked_sub(1).map_or((None, [0, 0], None), state);
        self.ingest_faults(slot) & !slot.checked_sub(1).map_or(0, |s| self.ingest_faults(s)) != 0
            || (hq.is_some() && hq != old_hq)
            || proxy[0] & !old_proxy[0] != 0
            || proxy[1] & !old_proxy[1] != 0
            || (output.is_some() && output != old_output)
    }
    fn stage(&self, slot: usize) -> String {
        let Some(i) = slot.checked_sub(self.preroll()) else {
            return format!(
                "Preroll   ·   {} ticks to first handoff",
                self.preroll() - slot
            );
        };
        let [cut, end] = self.insert;
        if i == self.frames {
            return "Final MXL publication".into();
        }
        let event = if i == self.edit_offset {
            "Edit received"
        } else if (cut..end).contains(&i) {
            if self.grade_insert.is_some() {
                "A · Alternate grade"
            } else {
                "B insert"
            }
        } else if i == end {
            if self.grade_insert.is_some() {
                "A · Original grade restored"
            } else {
                "Return to A"
            }
        } else if self
            .pause_offsets
            .iter()
            .any(|&at| (at..at + self.pause_ticks).contains(&i))
        {
            "HQ starts paused"
        } else {
            "Camera A"
        };
        if self.loop_frames > 1 {
            format!(
                "Handoff {i}   ·   {event}   ·   Loop frame {} of {}",
                i % self.loop_frames + 1,
                self.loop_frames
            )
        } else {
            format!("Handoff {i}   ·   {event}")
        }
    }

    fn selected_grade(&self, i: usize) -> Option<String> {
        let alt = self.grade_insert.as_ref()?;
        let original = self.stages.as_ref()?.first()?;
        let changed = (self.insert[0]..self.insert[1]).contains(&i);
        let stage = if changed { alt } else { original };
        let reuse = self
            .disk
            .as_ref()
            .and_then(|d| d.private.as_ref())
            .is_some_and(|p| p.reused.contains(&i));
        let input = if reuse { "   ·   Reused HQ input" } else { "" };
        Some(format!("{}{}", stage.label(), input))
    }
}

struct View {
    trial: Trial,
    slot: usize,
    focus: gpui::FocusHandle,
}

const PAGE: usize = 200;

#[derive(Clone, Copy, PartialEq)]
enum Lane {
    Hq,
    Proxy,
    Mxl,
}

impl View {
    // Keep the whole run visible while each chart retains one bar per release.
    fn overview(&self, cx: &Context<Self>) -> gpui::Div {
        let t = &self.trial;
        let mut strip = div().flex().w_full().gap_1();
        for start in (0..t.len()).step_by(PAGE) {
            let fault = t.page_target(start);
            let selected = (start..start + PAGE).contains(&self.slot);
            strip = strip.child(
                div()
                    .id(("trial-page", start))
                    .flex_1()
                    .h(px(18.))
                    .py(px(3.))
                    .cursor_pointer()
                    .border_b_2()
                    .border_color(rgb(if selected { 0xffffff } else { 0x0e1722 }))
                    .hover(|el| el.border_color(rgb(BLUE)))
                    .child(div().size_full().bg(rgb(if fault.is_some() {
                        AMBER
                    } else {
                        0x32685e
                    })))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.slot = fault.unwrap_or(start);
                        cx.notify();
                    })),
            );
        }
        strip
    }

    fn chart(&self, lane: Lane, plot_height: f32, cx: &Context<Self>) -> gpui::Div {
        let t = &self.trial;
        let start = self.slot / PAGE * PAGE;
        let n = t.len().min(PAGE);
        let end = (start + n).min(t.len());
        let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measured = bounds.clone();
        let mut plot = div()
            .w_full()
            .h(px(plot_height))
            .relative()
            .flex()
            .items_end()
            .bg(rgb(0x09121c))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, e: &gpui::MouseDownEvent, _, cx| {
                    let b = bounds.get();
                    if b.size.width > px(0.) {
                        let fraction = (e.position.x - b.origin.x) / b.size.width;
                        view.slot =
                            (start + (fraction.clamp(0., 1.) * n as f32) as usize).min(end - 1);
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(move |b, _, _| measured.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            );
        for slot in start..end {
            let (height, color) = if lane == Lane::Hq && t.ingest_faults(slot) != 0 {
                (92., AMBER)
            } else if lane == Lane::Mxl {
                match t.publication(slot) {
                    None => (0., PANEL),
                    Some((o, i)) if o.problem(i).is_some() => (92., AMBER),
                    Some((o, i)) => ((o.offset_us[i].unwrap() as f32 / 500.).max(3.), MINT),
                }
            } else if lane == Lane::Proxy {
                match t.proxies.as_ref().unwrap().last_proxy_us.get(slot).copied() {
                    None => (0., PANEL),
                    Some(None) => (92., AMBER),
                    Some(Some(us)) => (
                        (us as f32 / 500.).clamp(3., 92.),
                        if us > 20_000 { AMBER } else { BLUE },
                    ),
                }
            } else if let Some(i) = t.handoff(slot) {
                if t.hq_fault(i) {
                    (92., AMBER)
                } else {
                    (
                        (t.finish_margin_us[i].unwrap() as f32 / 6000.).clamp(3., 92.),
                        MINT,
                    )
                }
            } else {
                (0., PANEL)
            };
            plot = plot.child(
                div()
                    .flex_none()
                    .w(relative(1. / n as f32))
                    .h(px(if height == 0. {
                        0.
                    } else {
                        (height * plot_height / 92.).max(2.)
                    }))
                    .bg(rgb(color)),
            );
        }
        if lane != Lane::Hq {
            plot = plot.child(
                div()
                    .absolute()
                    .bottom(px(40. * plot_height / 92.))
                    .h(px(1.))
                    .w_full()
                    .bg(rgb(MUTED)),
            );
        }
        let shift = usize::from(lane == Lane::Mxl);
        for at in [t.edit_offset, t.insert[0] + shift, t.insert[1] + shift] {
            if !(start..end).contains(&(at + t.preroll())) {
                continue;
            }
            plot = plot.child(
                div()
                    .absolute()
                    .left(relative((at + t.preroll() - start) as f32 / n as f32))
                    .w(px(1.))
                    .h_full()
                    .bg(rgb(0x667689)),
            );
        }
        plot.child(
            div()
                .absolute()
                .left(relative(((self.slot - start) as f32 + 0.5) / n as f32))
                .w(px(2.))
                .h_full()
                .bg(rgb(0xffffff)),
        )
    }

    fn detail(&self) -> gpui::Div {
        let t = &self.trial;
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(PANEL))
            .rounded_md()
            .p_3()
            .child(div().text_lg().child(t.stage(self.slot)));
        if let Some(r) = t.rolling()
            && let Some(&us) = r.submit_us.as_ref().and_then(|times| times.get(self.slot))
            && us >= 20_000
        {
            card = card.child(text(
                format!(
                    "Capture submission late   ·   Source tick {}   ·   +{:.3} ms",
                    r.first_source + self.slot,
                    us as f64 / 1000.
                ),
                AMBER,
            ));
        }
        if let Some(r) = t.rolling()
            && t.capture_gap(self.slot) != 0
        {
            let cameras = ["", "A", "B", "A + B"][usize::from(t.capture_gap(self.slot))];
            card = card.child(text(
                format!(
                    "Capture gap   ·   {cameras}   ·   Source tick {}",
                    r.first_source + self.slot
                ),
                AMBER,
            ));
        }
        if let Some(i) = t.handoff(self.slot) {
            if let Some(grade) = t.selected_grade(i) {
                card = card.child(text(format!("Requested grade   ·   {grade}"), MUTED));
            }
            let label = match t.finish_margin_us[i] {
                None => t.no_start(i),
                Some(us) if us < 0 => format!("HQ finished {} µs late", us.unsigned_abs()),
                Some(_) if t.missed.contains(&i) => {
                    "HQ finished but was unavailable at handoff".into()
                }
                Some(_) if t.hq_fault(i) => "HQ verification overran presentation".into(),
                Some(us) => format!(
                    "HQ verified   ·   {:.3} ms to spare at grade completion",
                    us as f64 / 1000.
                ),
            };
            card = card.child(text(label, if t.hq_fault(i) { AMBER } else { MINT }));
        }
        if let Some((o, i)) = t.publication(self.slot) {
            let label = match o.offset_us[i] {
                None => "Skipped expired tick".into(),
                Some(us) => format!(
                    "{}   ·   +{:.3} ms",
                    if o.black_staged.binary_search(&i).is_ok() {
                        "Black substitution"
                    } else {
                        "Picture read back"
                    },
                    us as f64 / 1000.
                ),
            };
            card = card.child(text(
                format!("MXL {}   ·   Frame {i}   ·   {label}", o.first + i as u64),
                if o.problem(i).is_some() { AMBER } else { MINT },
            ));
        }
        if let Some(p) = &t.proxies
            && let Some(label) = p.release_label(self.slot)
        {
            let clean = p.last_proxy_us[self.slot].is_some_and(|us| us <= 20_000);
            card = card.child(text(label, if clean { BLUE } else { AMBER }));
        }
        card
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.trial;
        let height = f32::from(window.viewport_size().height);
        let lanes = 1 + usize::from(t.mxl.is_some()) + usize::from(t.proxies.is_some());
        let compact = height < 810.;
        let fixed = if compact { 510. } else { 585. };
        let plot_height = ((height - fixed) / lanes as f32).clamp(36., 108.);
        let verdict = if t.clean {
            text("Budgets met", MINT)
        } else {
            text("Budget exceeded", AMBER)
        };
        div().id("paced").size_full().overflow_y_scroll().track_focus(&self.focus)
            .on_key_down(cx.listener(|view, e: &gpui::KeyDownEvent, _, cx| {
                let t = &view.trial;
                let n = t.len();
                view.slot = match e.keystroke.key.as_str() {
                    "left" => view.slot.saturating_sub(1),
                    "right" => (view.slot+1).min(n-1),
                    "pageup" => view.slot.saturating_sub(PAGE),
                    "pagedown" => (view.slot+PAGE).min(n-1),
                    "home" => 0,
                    "end" => n-1,
                    "m" => (1..=n).map(|i| (view.slot+i)%n).find(|&i| t.incident(i)).unwrap_or(view.slot),
                    "e" => t.preroll()+t.edit_offset,
                    "i" => t.preroll()+t.insert[0],
                    "o" => t.preroll()+t.insert[1],
                    _ => return,
                };
                cx.notify();
            }))
            .bg(rgb(0x0e1722)).text_color(rgb(0xf2f6fa)).text_sm()
            .child(div().flex().flex_col().gap_2().p_4()
                .when(compact, |el|el.gap_1().p_3())
                .child(row().flex_wrap().child(div().text_2xl().child(if t.rolling().is_some() {"Rolling capture trial"} else if t.disk.is_some() {"Recorded HQ trial"} else {"Measured CPU trial"})).child(verdict))
                .child(text(t.setup(),MUTED))
                .when_some(t.rolling(),|el,r|el.child(text(format!(
                    "Dual ingest   ·   {} frames per ring   ·   {} overwrites   ·   {} capture gaps{}",
                    r.history,r.evictions.iter().sum::<usize>(),r.gap_masks.iter().map(|m|m.count_ones()).sum::<u32>(),
                    r.submit_us.as_ref().map(|_|format!("   ·   {} late submissions",r.late())).unwrap_or_default()
                ),if r.clean {MUTED}else{AMBER})))
                .when_some(t.disk.as_ref(),|el,d|el.child(text(format!(
                    "Direct reads   A {}   B {}   ·   {} ticks of read pressure   ·   Peak input copy {:.2} ms{}",
                    d.reads[0],d.reads[1],d.pressure_ticks,d.peak_copy_us as f64/1000.,
                    d.private.as_ref().filter(|p|p.depth>0).map(|p|format!("   ·   {} input hits (depth {})",p.reused.len(),p.depth)).unwrap_or_default()
                ),MUTED)))
                .when_some(t.stages.as_ref(), |el, stages| el.child(text(format!(
                    "CLF {}{}   ·   {} ms render budget   ·   {} ms edit notice{}",
                    stages.iter().map(|s| format!("{}³",s.edge)).collect::<Vec<_>>().join(" → "),
                    t.grade_insert.as_ref().map(|_|"   ·   Camera A grade change at 100–102").unwrap_or_default(),
                    t.render_ticks*20, (t.insert[0]+1-t.edit_offset)*20,
                    t.arrival_trace.as_ref().map(|a|format!("   ·   Trace: {} ticks of read pressure",a.pressure_ticks)).unwrap_or_default()
                ),MUTED)))
                .child(format!("HQ margin   ·   Higher is better   ·   {} missed   ·   {} verification overruns",t.missed.len(), t.verification_overran_presentation.len()))
                .child(self.chart(Lane::Hq,plot_height,cx))
                .when_some(t.mxl.as_ref(), |el,o| el
                    .child(format!("MXL loopback   ·   {} read back   ·   {} black staged   ·   {} skipped   ·   {} late",o.read_back,o.black_staged.len(),o.skipped,o.late))
                    .child(self.chart(Lane::Mxl,plot_height,cx)))
                .when_some(t.proxies.as_ref(), |el,p| el
                    .child(format!("Proxy time   ·   Lower is better   ·   {} lanes   ·   {} incomplete   ·   {} over 20 ms",p.lanes,p.sets-p.complete,p.over_period))
                    .child(self.chart(Lane::Proxy,plot_height,cx))
                    .when_some(p.workload(), |el,label|el.child(text(label,MUTED))))
                .when(t.proxies.is_none(), |el| el.child(text("Proxies not measured", MUTED)))
                .when(t.len()>PAGE, |el| el.child(self.overview(cx)))
                .child(text(if t.len()>PAGE {
                    let hint = if t.clean {"Home / End for first or last tick"} else {"Click amber to inspect first fault on page"};
                    format!("Page {}/{}   ·   PgUp / PgDn   ·   {} handoffs total   ·   {hint}",self.slot/PAGE+1,t.len().div_ceil(PAGE),t.frames)
                } else {
                    let guide = if lanes > 1 {"   ·   Horizontal line = 20 ms"} else {""};
                    format!("Amber = missed budget   ·   Vertical marks = edit, insert, return{guide}")
                }, MUTED))
                .child(self.detail())
                .child(text("Click or ← → inspect   ·   M next incident   ·   E edit   ·   I insert   ·   O return", BLUE)))
    }
}

pub(super) fn open(path: &Path) -> Result<()> {
    // Allow a full minute with per-release camera masks and repeated
    // missed indices in the stage breakdown and MXL substitution list.
    const MAX_BYTES: usize = 256 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "Trial exceeds 256 KiB");
    let trial: Trial = serde_json::from_slice(&bytes)?;
    trial.validate()?;
    let slot = (0..trial.len())
        .find(|&i| trial.fault(i))
        .unwrap_or(trial.preroll() + trial.insert[0]);
    Application::new().run(move |cx| {
        let bounds = Bounds::centered(
            None,
            size(px(900.), px(if trial.mxl.is_some() { 848. } else { 682. })),
            cx,
        );
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                cx.new(|_| View { trial, slot, focus })
            },
        )
        .expect("open measured trial");
        cx.activate(true);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_gaps_are_timed_at_capture_even_when_the_other_angle_is_selected() {
        let mut r = Rolling {
            first_source: 14,
            arrival_ticks: 450,
            history: 64,
            gap_masks: vec![0; 185],
            submit_us: None,
            evictions: [135, 135],
            clean: true,
        };
        r.validate(150, 35).unwrap();
        r.submit_us = Some(vec![20_000; 185]);
        assert!(r.validate(150, 35).is_err());
        r.submit_us = Some(vec![19_999; 185]);
        r.validate(150, 35).unwrap();
        r.gap_masks[5] = 2;
        assert!(r.validate(150, 35).is_err());
        r.clean = false;
        assert!(r.validate(150, 35).is_err());
        r.evictions[1] -= 1;
        r.validate(150, 35).unwrap();
        r.first_source += 1;
        assert!(r.validate(150, 35).is_err());
    }

    #[test]
    fn per_camera_summary_counts_payload_over_all_releases() {
        let mut p = Proxies {
            encoder: Some(Encoder::Libjpeg),
            late_skipped_masks: Some(vec![[0, 0]; 100]),
            cameras: 8,
            lanes: 8,
            sets: 100,
            preroll: 0,
            complete: 99,
            over_period: 0,
            skipped_pictures: Some(1),
            clean: false,
            input_files: Some(8),
            last_proxy_us: vec![Some(9000); 100],
            per_camera: Some(std::array::from_fn(|i| CameraCost {
                camera: char::from(b'A' + i as u8).to_string(),
                skipped: usize::from(i == 0),
                jpeg_bytes: 1_000_000,
                p95_us: Some(8000 + i as u64),
                max_us: Some(9000),
                over_period: 0,
            })),
        };
        p.last_proxy_us[0] = None;
        p.late_skipped_masks.as_mut().unwrap()[0] = [128, 1];
        let h = &mut p.per_camera.as_mut().unwrap()[7];
        h.over_period = 1;
        h.max_us = Some(21_000);
        p.validate_cameras().unwrap();
        assert_eq!(
            p.release_label(0).unwrap(),
            "Proxy set incomplete   ·   Skipped: A   ·   Late: H"
        );
        assert!(p.release_label(100).is_none());
        p.late_skipped_masks.as_mut().unwrap()[0] = [1, 1]; // Same image late and skipped.
        assert!(p.validate_cameras().is_err());
        p.late_skipped_masks.as_mut().unwrap()[0] = [64, 1]; // Wrong camera.
        assert!(p.validate_cameras().is_err());
        p.late_skipped_masks.as_mut().unwrap()[0] = [128, 1];
        let label = p.workload().unwrap();
        assert!(label.contains("32.00 Mbit/s") && label.contains("H · 8.007 ms"));
        p.skipped_pictures = Some(0);
        assert!(p.validate_cameras().is_err());
    }

    #[test]
    fn align_preroll_and_reject_false_success_or_misaligned_evidence() {
        let mut t: Trial = serde_json::from_value(serde_json::json!({
            "schema":"replay-paced-1", "offline":true, "hz":50, "frames":150,
            "workers":6,"lead":12,"pause_ticks":12,"pause_offsets":[35,60],
            "edit_offset":91,"insert":[100,103],"missed":[74],"verified":149,
            "verification_overran_presentation":[], "finish_margin_us":vec![1000;150],
            "hq_clean":false,"clean":false,
            "proxies":{"cameras":8,"lanes":4,"sets":168,"preroll":18,"complete":167,
                "over_period":1,"last_proxy_us":vec![20_000;168],"clean":false}
        }))
        .unwrap();
        t.finish_margin_us[74] = None;
        let p = t.proxies.as_mut().unwrap();
        p.last_proxy_us[0] = None;
        p.last_proxy_us[118] = Some(20_001);
        t.validate().unwrap();
        assert_eq!(
            (0..t.len()).filter(|&i| t.fault(i)).collect::<Vec<_>>(),
            [0, 92, 118]
        );
        assert!(t.stage(118).contains("B insert"));
        assert!(t.stage(121).contains("Return"));
        let p = t.proxies.as_mut().unwrap();
        p.last_proxy_us[90..94].fill(Some(24_000));
        assert!(t.incident(90));
        assert!(!t.incident(91));
        assert!(t.incident(92)); // Concurrent HQ miss.
        assert!(!t.incident(93));
        let mut masks = vec![[0, 0]; 168];
        masks[90..94].copy_from_slice(&[[1, 0], [3, 0], [3, 0], [2, 0]]);
        t.proxies.as_mut().unwrap().late_skipped_masks = Some(masks);
        assert!(t.incident(91)); // B joins the slowdown on A.
        assert!(!t.incident(93)); // A recovers while B stays late.
        t.proxies.as_mut().unwrap().late_skipped_masks = None;
        t.proxies.as_mut().unwrap().last_proxy_us[90..94].fill(Some(20_000));
        t.validate().unwrap();
        t.clean = true;
        assert!(t.validate().is_err());
        t.clean = false;
        t.proxies.as_mut().unwrap().preroll = 17;
        assert!(t.validate().is_err());
        t.proxies = None;
        t.validate().unwrap();
        t.jobs = Some(152);
        t.disk = Some(Disk {
            private: None,
            rolling: None,
            reads: [150, 3],
            pressure_ticks: 2,
            input_copies: 152,
            peak_copy_us: 950,
            unready_at_delivery: vec![74],
        });
        t.validate().unwrap();
        assert!(t.no_start(74).contains("unavailable"));
        t.disk.as_mut().unwrap().unready_at_delivery[0] = 75;
        assert!(t.validate().is_err()); // This picture actually finished.
        t.disk.as_mut().unwrap().unready_at_delivery.clear();
        assert!(t.no_start(74).contains("input ready"));
        t.jobs = Some(153);
        assert!(t.validate().is_err()); // One job has no disk input.
        t.disk = None;
        t.render_ticks = 10;
        assert!(t.validate().is_err()); // Ten ticks of notice cannot cover twelve.
        t.edit_offset = 89;
        t.validate().unwrap();
        assert!(t.stage(112).contains("Edit received"));
        assert!(t.stage(123).contains("B insert"));
        t.frames = 401;
        t.verified = 399;
        t.missed.push(377);
        t.finish_margin_us.resize(t.frames, Some(1000));
        t.finish_margin_us[377] = None;
        t.validate().unwrap();
        assert_eq!(t.page_target(0), Some(97));
        assert_eq!(t.page_target(200), None);
        assert_eq!(t.page_target(400), Some(400));
        let mut offsets = vec![Some(1200); t.frames];
        offsets[400] = None;
        offsets[399] = Some(20000);
        t.mxl = Some(Output {
            first: 900,
            offset_us: offsets,
            black_staged: vec![74, 377],
            read_back: 400,
            skipped: 1,
            late: 1,
            clean: false,
        });
        t.validate().unwrap();
        assert_eq!(t.publication(400).unwrap().1, 376);
        assert!(t.incident(401)); // Black follows the failed handoff.
        assert!(t.incident(t.len() - 2));
        assert!(t.incident(t.len() - 1)); // Final release has no new HQ handoff.
        assert_eq!(t.handoff(t.len() - 1), None);
        t.mxl.as_mut().unwrap().late = 0;
        assert!(t.validate().is_err());
        t.mxl = None;
        t.finish_margin_us[73] = Some(-1);
        assert!(t.validate().is_err());
    }
}
