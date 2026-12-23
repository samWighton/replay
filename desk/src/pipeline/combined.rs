//! Eight-input fixture review. Align lanes by original picture, not by
//! completion time; the trailing twelve inputs never enter the read window.
use super::{AMBER, BLUE, MINT, MUTED, PANEL, row, text};
use anyhow::{Result, ensure};
use gpui::{
    Application, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size,
};
use serde::Deserialize;
use std::{io::Read, path::Path};

mod cut;
mod drops;
mod held;
mod joint;
mod look;
mod mark_audit;
mod monitor;
mod packed;
mod payload;
mod phasing;
mod presentation;
mod proof;
mod recut;
mod repeat_work;
mod returns;
mod same_turn;
mod sampler;
pub(super) use cut::WindowCut;

const READ: usize = 12;
const PAGE: usize = 150;
const MINUTE: usize = 3000;
const MAX_FRAMES: usize = 10 * MINUTE;
const REPORT_LIMIT: usize = 4 * 1024 * 1024;
const PERIOD: u64 = 20_000;

#[derive(Deserialize)]
pub(super) struct Report {
    #[serde(skip)]
    release: bool,
    schema: String,
    synthetic: bool,
    shared_source: bool,
    clip_frames: usize,
    frames: usize,
    shards: usize,
    proxy_shards: Option<usize>,
    hq_cpus: Option<Vec<usize>>,
    proxy_cpus: Option<Vec<usize>>,
    mxl_lag: u64,
    mxl_history: Option<u64>,
    first_grain: Option<u64>,
    setup_us: Option<u64>,
    #[serde(default)]
    hq_offset: u64,
    #[serde(default)]
    cut_slip_us: u64,
    #[serde(default)]
    cut_checks: Vec<CutCheck>,
    hq_phase_us: u64,
    #[serde(default)]
    hq_spread_us: u64,
    hq_distribution: Option<Vec<phasing::Distribution>>,
    capture_phase_us: Option<u64>,
    delayed_reads: usize,
    partner_views: Option<usize>,
    read_cycle: Option<[usize; 8]>,
    verified_read_bytes: Option<u64>,
    held_camera_mask: Option<u8>,
    retrospective_mark: Option<held::Retrospective>,
    mark_audit: Option<mark_audit::Audit>,
    replay_start: Option<usize>,
    replay_source: Option<usize>,
    omit_hq: Option<(usize, usize)>,
    verified_tail_slots: Option<usize>,
    verified_resident_slots: Option<[usize; 8]>,
    #[serde(default)]
    retained_extra_ticks: usize,
    slots_per_input: Option<usize>,
    #[serde(default)]
    read_drain_us: Vec<u64>,
    missing_masks: Vec<(usize, u8)>,
    proxy_finish_us: Timing,
    #[serde(default)]
    proxy_drops: Vec<(usize, drops::DropMasks)>,
    proxy_slip: Option<drops::Slip>,
    #[serde(default)]
    latest_proxy: bool,
    publisher_finish_us: Timing,
    capture_finish_us: Timing,
    #[serde(default, deserialize_with = "packed::optional")]
    ingest_finish_us: Option<Vec<u64>>,
    desk: Desk,
    grade: Grade,
    clean: bool,
}

#[derive(Deserialize)]
struct Timing {
    #[serde(default)]
    capture_first: bool,
    #[serde(deserialize_with = "packed::series")]
    samples: Vec<u64>,
    late: Vec<usize>,
    slowest_shards: Option<Vec<Transfer>>,
}

#[derive(Deserialize)]
struct Transfer {
    source: usize,
    first_camera: usize,
    start_us: u64,
    through_us: Vec<u64>,
    step_cpu_us: Option<Vec<u64>>,
    step_runqueue_us: Option<Vec<Option<u32>>>,
    step_faults: Option<Vec<Option<[u32; 2]>>>,
    read_start_us: [Option<u64>; 2],
}

fn clock_allowance(wall: u64) -> u64 {
    // Independent microsecond clocks can differ slightly in rate.
    wall.saturating_add(2 + wall / 1000)
}

#[derive(Deserialize)]
struct CutCheck {
    source: usize,
    camera: usize,
    publish_us: [u64; 2],
    capture_us: [u64; 2],
}

impl CutCheck {
    fn valid(&self, r: &Report) -> bool {
        let [a, b] = self.publish_us;
        let [c, d] = self.capture_us;
        self.camera == r.grade.camera(self.source)
            && a >= r.hq_phase_us + r.cut_slip_us + r.shard_shift(self.camera)
            && a <= b
            && b <= r.publisher_finish_us.samples[self.source]
            && c <= d
            && d <= r.capture_finish_us.samples[self.source]
            && (d.saturating_add((r.mxl_lag - r.hq_offset) * PERIOD) >= a
                || mask(&r.missing_masks, self.source) & (1 << self.camera) != 0)
    }
    fn detail(&self, slack: u64) -> String {
        let [a, b] = self.publish_us.map(|t| t as f64 / 1000.);
        let [c, d] = self
            .capture_us
            .map(|t| t.saturating_add(slack) as f64 / 1000.);
        let order = if d < a {
            "Checked before publish"
        } else if c > b {
            "Checked after publish"
        } else {
            "Intervals overlap"
        };
        format!(
            "{} · Publish {a:.3}–{b:.3} ms · Capture {c:.3}–{d:.3} ms · {order}",
            char::from(b'A' + self.camera as u8)
        )
    }
}

impl Transfer {
    fn valid_cpu(&self) -> bool {
        if self.step_faults.as_ref().is_some_and(|faults| {
            faults.len() != self.through_us.len() || self.step_cpu_us.is_none()
        }) {
            return false;
        }
        if let Some(waits) = &self.step_runqueue_us
            && (waits.len() != self.through_us.len() || self.step_cpu_us.is_none())
        {
            return false;
        }
        let Some(cpu) = &self.step_cpu_us else {
            return true;
        };
        let starts = std::iter::once(&self.start_us).chain(&self.through_us);
        cpu.len() == self.through_us.len()
            && starts.zip(&self.through_us).zip(cpu).enumerate().all(
                |(i, ((&start, &end), &used))| {
                    let wall = end - start;
                    let wait = self.step_runqueue_us.as_ref().and_then(|v| v[i]);
                    used.saturating_add(u64::from(wait.unwrap_or_default()))
                        <= clock_allowance(wall)
                },
            )
    }

    fn reads_match(
        &self,
        gaps: Option<&[(usize, u8)]>,
        extra: usize,
        grade: Option<&Grade>,
        width: usize,
    ) -> bool {
        let Some((source, gaps)) = self.source.checked_sub(READ + extra).zip(gaps) else {
            return self.read_start_us == [None, None];
        };
        self.read_start_us
            .iter()
            .enumerate()
            .all(|(member, &start)| {
                let camera = grade.map_or_else(|| pair(source), |g| g.camera(source) & !1) + member;
                if camera < self.first_camera
                    || camera >= self.first_camera + width
                    || mask(gaps, source) & (1 << camera) != 0
                {
                    return start.is_none();
                }
                let local = self.through_us.len() - width + camera - self.first_camera;
                let before = if local == 0 {
                    self.start_us
                } else {
                    self.through_us[local - 1]
                };
                start.is_some_and(|us| (before..=self.through_us[local]).contains(&us))
            })
    }
}

impl Timing {
    fn slowest(&self) -> Vec<usize> {
        let mut order = (0..self.samples.len()).collect::<Vec<_>>();
        order.sort_unstable_by_key(|&i| (std::cmp::Reverse(self.samples[i]), i));
        order.truncate(32);
        order
    }

    #[cfg(test)]
    fn check_transfers(&self, width: usize, gaps: Option<&[(usize, u8)]>) -> Result<()> {
        self.check_history(width, gaps, 0, None)
    }
    fn check_history(
        &self,
        width: usize,
        gaps: Option<&[(usize, u8)]>,
        extra: usize,
        grade: Option<&Grade>,
    ) -> Result<()> {
        ensure!(
            !self.capture_first || (width == 2 && gaps.is_some() && self.slowest_shards.is_some()),
            "Invalid capture order"
        );
        let steps = if self.capture_first { width * 2 } else { width };
        let Some(slow) = &self.slowest_shards else {
            return Ok(());
        };
        ensure!(
            slow.len() == 32
                && slow.iter().zip(self.slowest()).all(|(t, i)| {
                    t.source == i
                        && t.first_camera < 8
                        && t.first_camera.is_multiple_of(width)
                        && t.through_us.len() == steps
                        && t.through_us.is_sorted()
                        && t.start_us <= t.through_us[0]
                        && t.through_us.last() == Some(&self.samples[i])
                        && t.valid_cpu()
                        && t.reads_match(gaps, extra, grade, width)
                }),
            "Invalid HQ transfer breakdown"
        );
        Ok(())
    }
    #[cfg(test)]
    fn detail(&self, source: usize, name: &str) -> Option<String> {
        self.transfer_detail(source, name, 0, None)
    }
    fn transfer_detail(
        &self,
        source: usize,
        name: &str,
        extra: usize,
        capture: Option<&Report>,
    ) -> Option<String> {
        let t = self
            .slowest_shards
            .as_ref()?
            .iter()
            .find(|t| t.source == source)?;
        let mut prev = t.start_us;
        let mut longest = (0, 0);
        for (i, &end) in t.through_us.iter().enumerate() {
            if end - prev > longest.1 {
                longest = (i, end - prev);
            }
            prev = end;
        }
        let width = if self.capture_first {
            2
        } else {
            t.through_us.len()
        };
        let camera = |i| char::from(b'A' + (t.first_camera + i % width) as u8);
        let mut shard = camera(0).to_string();
        if width > 1 {
            shard.push('–');
            shard.push(camera(width - 1));
        }
        let step = match (self.capture_first, longest.0 >= width) {
            (false, _) => "",
            (true, false) => "capture ",
            (true, true) => "dispatch ",
        };
        let mut line = format!(
            "{name} {shard} · Start +{:.3} ms · Longest {step}{} {:.3} ms",
            t.start_us as f64 / 1000.,
            camera(longest.0),
            longest.1 as f64 / 1000.
        );
        let id = t.first_camera + longest.0 % width;
        if let Some(cpu) = &t.step_cpu_us {
            line.push_str(&format!(" ({:.3} ms CPU)", cpu[longest.0] as f64 / 1000.));
        }
        let delivery = !self.capture_first || longest.0 >= width;
        let audit = capture
            .filter(|_| delivery)
            .and_then(|r| r.audit_interval(source, id));
        if delivery
            && t.source >= READ + extra
            && capture.map_or_else(
                || pair(t.source - READ - extra),
                |r| r.grade.camera(t.source - READ - extra) & !1,
            ) == id / 2 * 2
            && let Some(start) = t.read_start_us[id % 2]
        {
            line.push_str(&format!(
                " incl. read {:.3} ms",
                (audit.map_or(t.through_us[longest.0], |(begin, _)| begin) - start) as f64 / 1000.
            ));
        }
        if let Some((begin, end)) = audit {
            line.push_str(&format!(
                " · Recheck {:.3} ms",
                (end - begin) as f64 / 1000.
            ));
        }
        if let Some(q) = t.step_runqueue_us.as_ref().and_then(|v| v[longest.0]) {
            line.push_str(&format!(" · Run queue {:.3} ms", f64::from(q) / 1000.));
        }
        if let Some([minor, major]) = t.step_faults.as_ref().and_then(|v| v[longest.0]) {
            if minor == 0 && major == 0 {
                line.push_str(" · No page faults");
            } else {
                line.push_str(&format!(" · Page faults {minor} minor / {major} major"));
            }
        }
        Some(line)
    }
}
#[derive(Deserialize)]
struct Desk {
    delayed_proxy: Option<drops::Delayed>,
    with_return: Option<payload::Link>,
    slowest_batches: Option<Vec<(usize, Batch)>>,
    slice_rechecks: Option<usize>,
    slice_recovered: Option<usize>,
    miss_checks: Option<Vec<ProxyMiss>>,
    payload_model: Option<payload::Link>,
    phase_us: u64,
    wait_until_us: u64,
    finish_us: Timing,
    missing_masks: Vec<(usize, u8)>,
    complete_sets: usize,
}

#[derive(Deserialize)]
struct Batch {
    sample_runqueue_us: Option<u32>,
    encode_runqueue_us: Option<u32>,
    first: usize,
    check_us: u64,
    encode_us: u64,
    encode_cpu_us: u64,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum ProxyStatus {
    Empty,
    Pending,
    Rejected,
    Expired,
    WrongIndex,
    BadLayout,
    Incomplete,
    PostCopy,
}

impl ProxyStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Empty => "empty ring",
            Self::Pending => "pending",
            Self::Rejected => "rejected",
            Self::Expired => "outside history",
            Self::WrongIndex => "wrong Grain",
            Self::BadLayout => "bad layout",
            Self::Incomplete => "partial slices",
            Self::PostCopy => "post-copy failure",
        }
    }
}

#[derive(Deserialize)]
struct ProxyMiss {
    sampler: Option<sampler::Timing>,
    status: Option<ProxyStatus>,
    source: usize,
    camera: usize,
    render_start_us: Option<u64>,
    render_cpu_us: Option<u64>,
    render_wait_us: Option<u32>,
    publish_start_us: Option<u64>,
    published_us: Option<u64>,
    check_us: u64,
    miss_us: u64,
}

impl Desk {
    fn sample_window(&self, check: u64) -> String {
        if self.phase_us == self.wait_until_us {
            return "Single check".into();
        }
        if check == self.wait_until_us {
            "At wait limit".into()
        } else if check > self.wait_until_us {
            format!(
                "Read started {:.2} ms past wait limit",
                (check - self.wait_until_us) as f64 / 1000.
            )
        } else {
            format!(
                "{:.2} ms to wait limit",
                (self.wait_until_us - check) as f64 / 1000.
            )
        }
    }

    fn valid_batches(&self, width: usize) -> bool {
        let Some(batches) = &self.slowest_batches else {
            return true;
        };
        let order = self.finish_us.slowest();
        batches.len() == order.len()
            && batches.iter().zip(order).all(|((source, b), i)| {
                let finish = self.finish_us.samples[i];
                *source == i
                    && b.first < 8
                    && b.first.is_multiple_of(width)
                    && self.phase_us <= b.check_us
                    && b.check_us <= b.encode_us
                    && b.encode_us <= finish
                    && b.encode_cpu_us
                        .saturating_add(u64::from(b.encode_runqueue_us.unwrap_or_default()))
                        <= clock_allowance(finish - b.encode_us)
                    && u64::from(b.sample_runqueue_us.unwrap_or_default())
                        <= clock_allowance(b.encode_us - b.check_us)
                    && self.misses(i).iter().all(|miss| {
                        !(b.first..b.first + width).contains(&miss.camera)
                            || (b.check_us <= miss.check_us
                                && miss.miss_us <= b.encode_us
                                && (miss.camera != b.first || miss.check_us == b.check_us))
                    })
            })
    }

    fn batch_detail(&self, source: usize, width: usize) -> Option<String> {
        let (_, b) = self
            .slowest_batches
            .as_ref()?
            .iter()
            .find(|(s, _)| *s == source)?;
        let mut cameras = char::from(b'A' + b.first as u8).to_string();
        if width > 1 {
            cameras.push('–');
            cameras.push(char::from(b'A' + (b.first + width - 1) as u8));
        }
        let ms = |n: u64| n as f64 / 1000.;
        let queue = |q: Option<u32>| {
            q.map_or_else(String::new, |us| format!(", {:.3} queued", ms(us.into())))
        };
        let gaps = mask(&self.missing_masks, source);
        let encoded = (b.first..b.first + width)
            .filter(|&id| gaps & (1 << id) == 0)
            .count();
        if encoded == 0 {
            return Some(format!(
                "JPEG {cameras} · ms: +{:.3} · Read {:.3}{} · No image to encode",
                ms(b.check_us),
                ms(b.encode_us - b.check_us),
                queue(b.sample_runqueue_us)
            ));
        }
        let stage = if encoded == width {
            "Encode".to_owned()
        } else {
            format!("Encode {encoded}/{width}:")
        };
        Some(format!(
            "JPEG {cameras} · ms: +{:.3} · Read {:.3}{} · {stage} {:.3} ({:.3} CPU{})",
            ms(b.check_us),
            ms(b.encode_us - b.check_us),
            queue(b.sample_runqueue_us),
            ms(self.finish_us.samples[source] - b.encode_us),
            ms(b.encode_cpu_us),
            queue(b.encode_runqueue_us)
        ))
    }

    fn valid_rechecks(&self, frames: usize) -> bool {
        match (self.slice_rechecks, self.slice_recovered) {
            (None, None) => true,
            (Some(n), Some(ok)) => {
                let missed = self
                    .missing_masks
                    .iter()
                    .map(|(_, m)| m.count_ones() as usize)
                    .sum::<usize>();
                (n == 0 || self.phase_us < self.wait_until_us)
                    && ok <= n
                    && n - ok <= missed
                    && ok <= frames * 8 - missed
            }
            _ => false,
        }
    }
    fn valid_misses(&self, r: &Report) -> bool {
        let Some(rows) = &self.miss_checks else {
            return true;
        };
        let expected = self
            .missing_masks
            .iter()
            .flat_map(|&(i, mask)| {
                (0..8)
                    .filter(move |cam| mask & (1 << cam) != 0)
                    .map(move |cam| (i, cam))
            })
            .take(32);
        rows.iter().map(|m| (m.source, m.camera)).eq(expected)
            && rows.iter().all(|m| {
                if m.check_us > m.miss_us
                    || m.miss_us > self.finish_us.samples[m.source]
                    || !self.valid_sampler(m, 8 / r.proxy_shards.unwrap_or(r.shards))
                {
                    return false;
                }
                if r.drops(m.source).cause(m.camera).is_some() {
                    return m.render_start_us.is_none()
                        && m.render_cpu_us.is_none()
                        && m.render_wait_us.is_none()
                        && m.publish_start_us.is_none()
                        && m.published_us.is_none();
                }
                let (Some(start), Some(publish), Some(end)) =
                    (m.render_start_us, m.publish_start_us, m.published_us)
                else {
                    return false;
                };
                start <= publish
                    && (m.render_wait_us.is_none() || m.render_cpu_us.is_some())
                    && m.render_cpu_us.is_none_or(|cpu| {
                        cpu.saturating_add(u64::from(m.render_wait_us.unwrap_or_default()))
                            <= clock_allowance(publish - start)
                    })
                    && publish <= end
                    && end <= r.proxy_finish_us.samples[m.source]
            })
    }

    fn misses(&self, source: usize) -> &[ProxyMiss] {
        let all = self.miss_checks.as_deref().unwrap_or_default();
        &all[all.partition_point(|m| m.source < source)
            ..all.partition_point(|m| m.source <= source)]
    }
}
#[derive(Deserialize)]
struct Grades {
    samples: Vec<Option<u64>>,
}
#[derive(Deserialize)]
struct Grade {
    revision: Option<look::Revision>,
    look: Option<look::Look>,
    process_list: Option<String>,
    camera_cycle: Option<[usize; 8]>,
    replay_cut: Option<(usize, usize, usize, usize)>,
    second_cut: Option<(usize, usize)>,
    replay_len: Option<usize>,
    replay_repeats: Option<usize>,
    slow_section: Option<(usize, usize)>,
    replay_work: Option<Vec<(usize, u64)>>,
    shared_grades: Option<Vec<(usize, usize)>>,
    cached_grades: Option<Vec<usize>>,
    repeat_copy_cpu_us: Option<u64>,
    recut: Option<recut::Receipt>,
    verified_by_camera: Option<[usize; 8]>,
    slowest_jobs: Option<Vec<GradeJob>>,
    worker_cpus: Option<Vec<usize>>,
    #[serde(default)]
    loan: bool,
    #[serde(default)]
    loaned: usize,
    immutable: Option<usize>,
    early_loans: Option<usize>,
    reclaimed: Option<usize>,
    input_slots: usize,
    #[serde(default)]
    nice_increment: u8,
    verified: usize,
    workers: usize,
    quiet_us: u64,
    #[serde(default)]
    reserve_us: u64,
    #[serde(default)]
    declined: Vec<usize>,
    declined_at_us: Option<Vec<u64>>,
    refused: Option<Vec<(usize, Refusal)>>,
    budget_us: u64,
    missing: Vec<usize>,
    late: Vec<usize>,
    finish_us: Grades,
    programme: Programme,
}
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Refusal {
    DecisionLate,
    InputsHeld,
    PoolBusy,
    QueueFull,
}
#[derive(Deserialize)]
struct GradeJob {
    alternate: Option<bool>,
    source: usize,
    camera: Option<usize>,
    worker: usize,
    submitted_us: u64,
    started_us: u64,
    rendered_us: u64,
    finish_us: u64,
    render_cpu_us: u64,
    sleep_us: u64,
}
impl GradeJob {
    // Identify which observed interval crossed the cutoff. No inference
    // about the cause of a long interval (for example, descheduling).
    fn crossed(&self, budget: u64, shared: bool) -> Option<&'static str> {
        if self.submitted_us >= budget {
            Some("before submit")
        } else if self.started_us >= budget {
            Some(if shared {
                "before repeat transfer"
            } else {
                "in queue"
            })
        } else if self.rendered_us >= budget {
            Some(if shared {
                "during repeat transfer"
            } else {
                "during render"
            })
        } else if self.finish_us >= budget {
            Some("at check + offer")
        } else {
            None
        }
    }

    fn detail(&self) -> String {
        let ms = |v: u64| v as f64 / 1000.;
        format!(
            "Worker {} · Submit +{:.2} · Queue {:.2} · Render {:.2} (CPU {:.2}, sleep {:.2}) · Check + offer {:.2} ms",
            self.worker + 1,
            ms(self.submitted_us),
            ms(self.started_us - self.submitted_us),
            ms(self.rendered_us - self.started_us),
            ms(self.render_cpu_us),
            ms(self.sleep_us),
            ms(self.finish_us - self.rendered_us)
        )
    }
}
impl Grade {
    fn valid_declines(&self) -> bool {
        self.declined_at_us.as_ref().is_none_or(|times| {
            times.len() == self.declined.len()
                && times
                    .iter()
                    .all(|&us| us >= self.budget_us - self.reserve_us)
        })
    }

    fn declined_at(&self, source: usize) -> Option<u64> {
        let index = self.declined.binary_search(&source).ok()?;
        self.declined_at_us.as_ref()?.get(index).copied()
    }

    fn decline_detail(&self, source: usize) -> String {
        let Some(time) = self.declined_at(source) else {
            return "Grade declined".into();
        };
        let margin = (self.budget_us as f64 - time as f64) / 1000.;
        let reserve = self.reserve_us as f64 / 1000.;
        format!("Grade declined · {margin:+.3} ms left · {reserve} ms required")
    }

    // All indices here are source-relative, including on the release axis.
    fn next_refused(&self, source: usize) -> Option<usize> {
        let rows = self.refused.as_ref()?;
        let next = rows.partition_point(|&(i, _)| i <= source);
        rows.get(next).or_else(|| rows.first()).map(|&(i, _)| i)
    }

    fn black_summary(&self) -> String {
        let black = self.programme.black_staged.len();
        let late = self.late.len();
        let declined = self.declined.len();
        let refused = self.refused.as_ref().map_or(0, Vec::len);
        let handoff = black - self.missing.len() - late;
        let absent = self.missing.len() - declined - refused;
        let mut line = format!("{black} black staged");
        for (count, why) in [
            (
                absent,
                if self.refused.is_some() {
                    "HQ missing"
                } else {
                    "not submitted"
                },
            ),
            (declined, "declined"),
            (late, "late grades"),
            (handoff, "handoff misses"),
        ] {
            if count > 0 {
                line.push_str(&format!("  ·  {count} {why}"));
            }
        }
        line
    }

    fn refusal(&self, source: usize) -> &'static str {
        let Some(rows) = &self.refused else {
            return "Grade not submitted";
        };
        match rows
            .binary_search_by_key(&source, |&(i, _)| i)
            .ok()
            .map(|idx| rows[idx].1)
        {
            Some(Refusal::InputsHeld) => "No free grade input",
            Some(Refusal::PoolBusy) => "Grade input pool busy",
            Some(Refusal::QueueFull) => "Grade queue full",
            Some(Refusal::DecisionLate) => "Look decision not ready",
            None => "Grade not submitted",
        }
    }
    fn replay_ticks(&self) -> usize {
        let n = self.replay_len.unwrap_or(25);
        let (a, b) = self.slow_section.unwrap_or((0, n));
        n + (b - a) * (self.replay_repeats.unwrap_or(1) - 1)
    }
    // Older rehearsals always graded the first member of each pair.
    // Both schedules switch pairs on the same delayed read boundaries.
    fn camera(&self, source: usize) -> usize {
        if let Some((start, a, change, b)) = self.replay_cut
            && (start..start + self.replay_ticks()).contains(&source)
        {
            if let Some((next, c)) = self.second_cut
                && source >= next
            {
                return c;
            }
            return if source < change { a } else { b };
        }
        self.camera_cycle
            .map_or_else(|| pair(source), |cycle| cycle[(source + READ) / 25 % 8])
    }

    fn angle(&self, source: usize) -> char {
        char::from(b'A' + self.camera(source) as u8)
    }

    fn valid_rotation(&self) -> bool {
        match (self.camera_cycle, self.verified_by_camera) {
            (None, None) => true,
            (Some(cycle), Some(counts))
                if cycle == [0, 2, 4, 6, 1, 3, 5, 7] || fixed_pair(cycle).is_some() =>
            {
                let mut verified = [0; 8];
                for (i, time) in self.finish_us.samples.iter().enumerate() {
                    if time.is_some() {
                        verified[self.camera(i)] += 1;
                    }
                }
                counts == verified
            }
            _ => false,
        }
    }

    fn job(&self, source: usize) -> Option<&GradeJob> {
        self.slowest_jobs
            .as_ref()?
            .iter()
            .find(|job| job.source == source)
    }

    fn valid_jobs(&self) -> bool {
        let Some(rows) = &self.slowest_jobs else {
            return true;
        };
        let mut expected = self
            .finish_us
            .samples
            .iter()
            .enumerate()
            .filter_map(|(i, &us)| us.map(|v| (std::cmp::Reverse(v), i)))
            .collect::<Vec<_>>();
        expected.sort_unstable();
        rows.len() == 32.min(expected.len())
            && rows
                .iter()
                .zip(expected)
                .all(|(j, (std::cmp::Reverse(finish), source))| {
                    let Some(wall) = j.rendered_us.checked_sub(j.started_us) else {
                        return false;
                    };
                    let allowance = clock_allowance(wall);
                    j.source == source
                        && j.camera == self.camera_cycle.map(|_| self.camera(source))
                        && j.worker < self.workers
                        && j.submitted_us <= j.started_us
                        && j.rendered_us <= finish
                        && j.finish_us == finish
                        && j.render_cpu_us <= allowance
                        && j.sleep_us <= allowance
                        && (self.quiet_us != 0 || j.sleep_us == 0)
                })
    }
}
#[derive(Deserialize)]
struct Programme {
    monitor: Option<monitor::Monitor>,
    flow: Option<String>,
    proof: Option<proof::Proof>,
    first: u64,
    #[serde(default)]
    phase_us: u64,
    #[serde(default)]
    cut_slip_us: u64,
    #[serde(default, deserialize_with = "packed::optional")]
    turn_us: Option<Vec<presentation::Turn>>,
    #[serde(default, deserialize_with = "packed::optional")]
    early_copy_us: Option<Vec<Option<(u64, u64)>>>,
    slot_busy: Option<Vec<usize>>,
    offset_us: Vec<Option<u64>>,
    black_staged: Vec<usize>,
    read_back: usize,
    skipped: usize,
    late: usize,
    clean: bool,
}

#[derive(Default)]
struct Continuity {
    timely: usize,
    missed_cuts: Vec<usize>,
    longest: usize,
    start: usize,
}

impl Programme {
    fn fault_at(&self, source: usize) -> Option<&'static str> {
        let black = self.black_staged.binary_search(&source).is_ok();
        match self.offset_us[source] {
            None => Some("Skipped"),
            Some(t) if black && t >= PERIOD => Some("Late black"),
            Some(_) if black => Some("Black"),
            Some(t) if t >= PERIOD => Some("Late output"),
            _ => None,
        }
    }
    // A late black Grain is a single failed picture. Skipped Grains never
    // reached readback even if black had already been prepared.
    fn continuity(&self, changed: impl Fn(usize) -> bool) -> Continuity {
        let mut result = Continuity::default();
        let mut consecutive = 0;
        for i in 0..self.offset_us.len() {
            if self.fault_at(i).is_none() {
                result.timely += 1;
                consecutive = 0;
            } else {
                if changed(i) {
                    result.missed_cuts.push(i);
                }
                consecutive += 1;
                if consecutive > result.longest {
                    result.start = i + 1 - consecutive;
                    result.longest = consecutive;
                }
            }
        }
        result
    }
}

fn valid_placement(cpus: Option<&[usize]>, workers: usize) -> bool {
    cpus.is_none_or(|ids| {
        ids.len() == workers
            && ids
                .iter()
                .enumerate()
                .all(|(i, id)| *id < 1024 && !ids[..i].contains(id))
    })
}

fn ordered(indices: &[usize], n: usize) -> bool {
    indices.windows(2).all(|p| p[0] < p[1]) && indices.last().is_none_or(|&i| i < n)
}
fn mask(items: &[(usize, u8)], i: usize) -> u8 {
    items
        .binary_search_by_key(&i, |p| p.0)
        .map_or(0, |at| items[at].1)
}
fn fixed_pair(cycle: [usize; 8]) -> Option<usize> {
    let a = cycle[0];
    (matches!(a, 0 | 2 | 4 | 6) && cycle == [a, a + 1, a, a + 1, a, a + 1, a, a + 1]).then_some(a)
}

// Slip injection uses the ordinary schedule and excludes edited inserts.
fn is_cut(source: usize) -> bool {
    (source + READ).is_multiple_of(25)
}

fn pair(i: usize) -> usize {
    ((i + READ) / 25 % 4) * 2
}

const LANES: usize = 7;
const NAMES: [&str; LANES] = [
    "Proxy MXL",
    "Desk JPEG",
    "HQ publish",
    "HQ capture",
    "Private grade",
    "Programme MXL",
    "Return JPEG",
];
struct Point {
    edit_fault: Option<&'static str>,
    drain: Option<u64>,
    monitor: bool,
    declined: bool,
    us: Option<u64>,
    budget: u64,
    missing: u8,
    black: bool,
}
impl Point {
    fn spare(&self) -> u64 {
        if self.missing != 0 || self.black || self.edit_fault.is_some() {
            return 0;
        }
        let spare = self.budget.saturating_sub(self.us.unwrap_or(self.budget));
        self.drain
            .map_or(spare, |us| spare.min(PERIOD.saturating_sub(us)))
    }
    fn fault(&self) -> bool {
        self.spare() == 0
    }
    fn label(&self) -> String {
        let mut s = self.us.map_or_else(
            || {
                if self.monitor {
                    "No return"
                } else if self.budget == PERIOD {
                    "Skipped"
                } else if self.declined {
                    "Declined · Too little time left"
                } else {
                    "Not submitted"
                }
                .to_owned()
            },
            |v| match v.cmp(&self.budget) {
                std::cmp::Ordering::Less => format!("{:.3} ms", v as f64 / 1000.),
                std::cmp::Ordering::Equal => format!("{:.3} ms · Deadline hit", v as f64 / 1000.),
                std::cmp::Ordering::Greater => format!(
                    "{:.3} ms · {:.3} ms over",
                    v as f64 / 1000.,
                    (v - self.budget) as f64 / 1000.
                ),
            },
        );
        if self.missing != 0 {
            let cameras: String = ('A'..='H')
                .enumerate()
                .filter_map(|(i, c)| (self.missing & (1 << i) != 0).then_some(c))
                .collect();
            s.push_str(&format!(" · Missing {cameras}"));
        }
        if self.black {
            s.push_str(" · Black staged");
        }
        if let Some(reason) = self.edit_fault {
            s.push_str(" · ");
            s.push_str(reason);
        }
        if let Some(us) = self.drain {
            s.push_str(&format!(
                " · Read {:.3} ms{}",
                us as f64 / 1000.,
                if us >= PERIOD { " late" } else { "" }
            ));
        }
        s
    }
}

impl Report {
    fn ingest_detail(&self, source: usize) -> Option<String> {
        let ingest = *self.ingest_finish_us.as_ref()?.get(source)?;
        let turn = self.capture_finish_us.samples[source];
        let result = if mask(&self.missing_masks, source) != 0 {
            "HQ incomplete"
        } else if ingest >= PERIOD {
            "HQ late"
        } else {
            "8 HQ on time"
        };
        let order = if self.capture_finish_us.capture_first {
            " · Capture pair first"
        } else {
            ""
        };
        if source + 1 == self.frames
            && let Some(counts) = self.verified_resident_slots
        {
            return Some(format!(
                "{result} · Ingest +{:.3} ms · Turn +{:.3} ms · Final RAM check: {}/{} slots verified",
                ingest as f64 / 1000.,
                turn as f64 / 1000.,
                counts.iter().sum::<usize>(),
                self.slots_per_input? * 8
            ));
        }
        Some(format!(
            "{result}{order} · Last capture check +{:.3} ms · Turn end +{:.3} ms",
            ingest as f64 / 1000.,
            turn as f64 / 1000.
        ))
    }

    // On release, the visible grade and return can be hundreds of
    // sources apart. Only compare deadlines belonging to this picture.
    fn picture_margin(&self, source: usize) -> Option<String> {
        let output = self.point(5, source + self.delay(5))?;
        if output.fault() {
            return None;
        }
        let grade = self.grade.finish_us.samples[source]?;
        let grade_left = self.grade.budget_us.checked_sub(grade)?;
        let output_left = PERIOD.checked_sub(output.us?)?;
        Some(format!(
            "{} source {}   ·   Grade {:.3} ms early   ·   Programme {:.3} ms before deadline",
            self.grade.angle(source),
            self.replayed(source)
                .map_or_else(|| source.to_string(), |_| self.replay_position(source)),
            grade_left as f64 / 1000.,
            output_left as f64 / 1000.
        ))
    }

    fn detail(&self, lane: usize, slot: usize) -> gpui::Div {
        if lane == 0
            && let Some(line) = self.dropped_detail(slot)
        {
            return text(line, AMBER);
        }
        if lane == 0
            && let Some((line, warning)) = self.delayed_detail(slot)
        {
            return text(line, if warning { AMBER } else { BLUE });
        }
        if lane == 4
            && let Some(us) = self.point(lane, slot).and_then(|p| p.drain)
            && us >= PERIOD
        {
            return text(
                format!(
                    "Final read dispatch {:.3} ms · 20 ms deadline missed · Grade timed separately",
                    us as f64 / 1000.
                ),
                AMBER,
            );
        }
        if lane == 6 {
            return self.grade.programme.monitor_detail(slot - self.delay(6));
        }
        if matches!(lane, 2 | 3)
            && let Ok(index) = self
                .cut_checks
                .binary_search_by_key(&(slot - self.delay(lane)), |c| c.source)
        {
            return text(
                self.cut_checks[index].detail((self.mxl_lag - self.hq_offset) * PERIOD),
                BLUE,
            );
        }
        if lane == 4
            && let Some(detail) = self.repeat_detail(slot - self.delay(4))
        {
            let late = self.grade.finish_us.samples[slot - self.delay(4)]
                .is_some_and(|us| us >= self.grade.budget_us);
            return text(detail, if late { AMBER } else { BLUE });
        }
        if lane == 4
            && let Some(job) = self.grade.job(slot - self.delay(4))
        {
            let color = if job.finish_us >= self.grade.budget_us {
                AMBER
            } else {
                BLUE
            };
            return text(job.detail(), color);
        }
        let transfer = match lane {
            2 => self
                .publisher_finish_us
                .transfer_detail(slot - self.delay(2), "Publish", 0, None),
            3 => slot.checked_sub(self.delay(3)).and_then(|i| {
                self.capture_finish_us.transfer_detail(
                    i,
                    "Capture",
                    self.retained_extra_ticks,
                    Some(self),
                )
            }),
            _ => None,
        };
        if let Some(s) = transfer {
            return text(s, BLUE);
        }
        if let Some(fault) = self.output_fault(slot - self.delay(lane) + self.delay(5)) {
            return text(fault, AMBER);
        }
        if matches!(lane, 4 | 5)
            && let Some(margin) = self.picture_margin(slot - self.delay(lane))
        {
            return text(margin, MINT);
        }
        if (lane == 2 && self.publisher_finish_us.slowest_shards.is_some())
            || (lane == 3 && self.capture_finish_us.slowest_shards.is_some())
        {
            return text(
                format!("{} outside slowest 32   ·   W inspect peak", NAMES[lane]),
                MUTED,
            );
        }
        text(
            format!(
                "Programme delay {} s   ·   Grade budget {} ms",
                self.programme_delay() as f64 / 50.,
                self.grade.budget_us / 1000
            ),
            MUTED,
        )
    }
    fn next_cut(&self, cuts: &[usize], slot: usize, lane: usize) -> Option<usize> {
        let delay = self.delay(5);
        let source = slot.checked_sub(self.delay(lane))?;
        let next = cuts.partition_point(|&i| i <= source);
        cuts.get(next).or_else(|| cuts.first()).map(|&i| i + delay)
    }

    // On the release axis, the grade in the adjacent lane belongs to
    // a different picture. Trace this output back to its own evidence.
    fn output_fault(&self, slot: usize) -> Option<String> {
        let point = self.point(5, slot)?;
        if !point.fault() {
            return None;
        }
        let i = slot - self.delay(5);
        let camera = |s| self.grade.angle(s);
        let target = if self.angle_change(i) {
            format!("Cut {} → {}", camera(i - 1), camera(i))
        } else {
            format!("Camera {}", camera(i))
        };
        let outcome = self.grade.programme.fault_at(i)?;
        let mut label = format!(
            "{target}   ·   {outcome} at source {}",
            self.replayed(i)
                .map_or_else(|| i.to_string(), |_| self.replay_position(i))
        );
        if point.black {
            let g = &self.grade;
            let detail = match g.finish_us.samples[i] {
                None if self.read_mask(i) & (1 << g.camera(i)) != 0 => {
                    if self.replayed(i).is_some() {
                        "Incomplete held clip".into()
                    } else {
                        "HQ missing".into()
                    }
                }
                None if g.declined.binary_search(&i).is_ok() => g.decline_detail(i),
                None => g.refusal(i).into(),
                Some(us) if us >= g.budget_us => format!(
                    "Grade {:.3} ms over budget",
                    (us - g.budget_us) as f64 / 1000.
                ),
                Some(_) => "Grade on time, black staged".into(),
            };
            label.push_str("   ·   ");
            label.push_str(&detail);
            if let Some(interval) = g
                .job(i)
                .and_then(|job| job.crossed(g.budget_us, g.shared_from(i).is_some()))
            {
                label.push_str(&format!(" · Deadline passed {interval}"));
            }
        }
        Some(label)
    }
    fn programme_delay(&self) -> usize {
        self.release_delay(4) + self.grade.input_slots + 1
    }
    fn has_delay(&self) -> bool {
        self.hq_offset > 0 || self.retained_extra_ticks > 0
    }
    fn fixed(&self) -> Option<usize> {
        self.read_cycle.and_then(fixed_pair)
    }
    fn retention_label(&self) -> Option<(String, u32)> {
        let (i, &peak) = self
            .read_drain_us
            .iter()
            .enumerate()
            .max_by_key(|&(_, us)| us)?;
        let source = self.frames - READ - self.retained_extra_ticks + i;
        let reads = self.fixed().map_or_else(
            || "Rotating".to_string(),
            |a| {
                format!(
                    "Fixed {}{}",
                    char::from(b'A' + a as u8),
                    char::from(b'B' + a as u8)
                )
            },
        );
        let checks = match (self.held_camera_mask, &self.retrospective_mark) {
            (Some(mask), _) if self.mark_audit.is_some() => {
                format!("HQ rechecked {}/8 · H details", mask.count_ones())
            }
            (Some(mask), Some(mark)) => format!(
                "Held {}/8 · Mark +{} ms",
                mask.count_ones(),
                mark.after * 20
            ),
            (Some(mask), None) => format!(
                "Full checks · Held {}–{}: {}/8",
                self.mark().start,
                self.mark().end - 1,
                mask.count_ones()
            ),
            (None, _) if self.verified_read_bytes.is_some() => "Full read checks".into(),
            (None, _) => "Stamp checks".into(),
        };
        if let Some(start) = self.replay_start {
            let reads = self.grade.replay_cut.map_or(reads, |(_, _, change, _)| {
                if let Some((next, _)) = self.grade.second_cut {
                    return format!(
                        "{} → {} → {}",
                        self.grade.angle(start),
                        self.grade.angle(change),
                        self.grade.angle(next)
                    );
                }
                format!(
                    "{} → {} at {}",
                    self.grade.angle(start),
                    self.grade.angle(change),
                    self.replay_position(change)
                )
            });
            let len = self.grade.replay_ticks();
            let speed = if self.grade.slow_section.is_some() {
                "Mixed speed "
            } else {
                self.speed_label()
            };
            let age = start + self.programme_delay() - self.mark().start;
            let drain = if peak >= PERIOD {
                format!(" · Drain late {:.2} ms", peak as f64 / 1000.)
            } else {
                String::new()
            };
            let passed = (start..start + len)
                .filter(|&i| self.grade.programme.fault_at(i).is_none())
                .count();
            return Some((
                format!(
                    "I  Replay {speed}{:.2} s · {:.2} s old at entry · {passed}/{len} on time · {reads} · {checks}{drain} ›",
                    len as f64 / 50.,
                    age as f64 / 50.
                ),
                if passed < len || peak >= PERIOD || self.held_camera_mask != Some(255) {
                    AMBER
                } else {
                    BLUE
                },
            ));
        }
        Some((
            format!(
                "RAM {} ms · {reads} · {} slots/cam · {checks} · Last {} peak {:.3} ms at {source}",
                (READ + self.retained_extra_ticks) * 20,
                self.slots_per_input.unwrap_or(16),
                self.retained_extra_ticks,
                peak as f64 / 1000.
            ),
            if peak >= PERIOD || self.held_camera_mask.is_some_and(|mask| mask != 255) {
                AMBER
            } else {
                BLUE
            },
        ))
    }

    fn angle_change(&self, i: usize) -> bool {
        i > 0 && self.grade.camera(i) != self.grade.camera(i - 1)
    }
    fn cuts(&self) -> impl Iterator<Item = usize> {
        // Either boundary can match the adjacent camera on the running feed.
        let end = self.frames - READ;
        let (first, after, candidates) =
            self.grade
                .replay_cut
                .map_or((end, end, None), |(s, _, change, _)| {
                    let exit = s + self.grade.replay_ticks();
                    (
                        s,
                        exit + 1,
                        Some([
                            Some(s),
                            Some(change),
                            self.grade.second_cut.map(|c| c.0),
                            Some(exit),
                        ]),
                    )
                });
        (25 - READ..first)
            .step_by(25)
            .chain(
                candidates
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|&i| self.angle_change(i)),
            )
            .chain(((after + READ).div_ceil(25) * 25 - READ..end).step_by(25))
    }

    fn slip_label(&self, source: usize, missed: usize) -> String {
        let n = self.cuts().count();
        let status = if self.cuts().any(|i| i == source) {
            let angle = self.grade.camera(source);
            let captured = self.read_mask(source) & (1 << angle) == 0;
            let outcome = if !captured {
                "HQ missing"
            } else if self.point(5, source + self.delay(5)).unwrap().fault() {
                "output fault"
            } else {
                "graded on time"
            };
            format!("{} at {source}: {outcome}", char::from(b'A' + angle as u8))
        } else {
            "Next cut".into()
        };
        format!(
            "J   Injected +{} ms at cuts   ·   Sampling lag {} ms   ·   {}/{n} cuts on time   ·   {status} ›",
            self.cut_slip_us as f64 / 1000.,
            (self.mxl_lag - self.hq_offset) * 20,
            n - missed
        )
    }
    // All enabled lanes have a scheduled observation from the first
    // programme picture until the last live proxy, inclusive.
    fn overlap(&self) -> std::ops::Range<usize> {
        self.programme_delay()..self.frames
    }
    /// Follow the same picture, not the adjacent work at the current turn.
    fn counterpart(&self, slot: usize, lane: usize) -> Option<(usize, usize)> {
        let source = slot.checked_sub(self.delay(lane))?;
        // The insert replaced the scheduled input. There is no matching
        // output for this capture, even though the indices coincide.
        if lane < 4 && self.replayed(source).is_some() {
            return None;
        }
        let target = if lane == 5 { 4 } else { 5 };
        let next = source + self.delay(target);
        self.point(target, next).map(|_| (next, target))
    }
    fn delay(&self, lane: usize) -> usize {
        if !self.release {
            return 0;
        }
        self.release_delay(lane)
    }
    fn release_delay(&self, lane: usize) -> usize {
        let lag = self.mxl_lag as usize;
        match lane {
            2 => self.hq_offset as usize,
            3 => lag,
            4 => lag + READ + self.retained_extra_ticks,
            5 | 6 => self.programme_delay(),
            _ => 0,
        }
    }
    fn release_turn(&self, slot: usize, lane: usize) -> usize {
        slot - self.delay(lane) + self.release_delay(lane)
    }

    fn at_turn(&self, turn: usize, lane: usize) -> Option<(usize, Point)> {
        let source = turn.checked_sub(self.release_delay(lane))?;
        let slot = source + self.delay(lane);
        self.point(lane, slot).map(|point| (slot, point))
    }
    fn width(&self) -> usize {
        self.frames + self.delay(5).saturating_sub(READ)
    }

    fn unscheduled(&self, lane: usize, slot: usize) -> String {
        if !self.release || !self.has_delay() {
            return "Not scheduled".into();
        }
        let start = self.delay(lane);
        if slot < start {
            format!("Starts in {:.2} s", (start - slot) as f64 / 50.)
        } else {
            let end = start + self.frames - if lane >= 4 { READ } else { 0 };
            format!("Ended at turn {}", end - 1)
        }
    }
    fn change_axis(&mut self, slot: usize, preferred: usize) -> (usize, usize) {
        let lane = std::iter::once(preferred)
            .chain(0..LANES)
            .find(|&l| self.point(l, slot).is_some())
            .expect("covered turn");
        let source = slot - self.delay(lane);
        self.release = !self.release;
        (source + self.delay(lane), lane)
    }
    fn anchor(&self, i: usize) -> usize {
        (0..LANES)
            .find(|&l| self.point(l, i).is_some_and(|p| p.fault()))
            .unwrap_or_else(|| {
                (0..LANES)
                    .filter_map(|l| {
                        let p = self.point(l, i)?;
                        Some((p.spare(), l))
                    })
                    .min()
                    .unwrap()
                    .1
            })
    }
    fn closest_peak(&self, peaks: &[Option<(usize, u64)>; LANES]) -> usize {
        peaks
            .iter()
            .enumerate()
            .filter_map(|(lane, &peak)| {
                let (i, us) = peak?;
                Some((self.point(lane, i)?.budget.saturating_sub(us), i))
            })
            .chain(self.read_drain_us.iter().enumerate().map(|(i, &us)| {
                (
                    PERIOD.saturating_sub(us),
                    self.frames - READ - self.retained_extra_ticks + i + self.delay(4),
                )
            }))
            .min()
            .unwrap()
            .1
    }
    fn point(&self, lane: usize, i: usize) -> Option<Point> {
        let i = i.checked_sub(self.delay(lane))?;
        if i >= self.frames {
            return None;
        }
        let g = &self.grade;
        let p = &g.programme;
        let us = match lane {
            0 => (self.drops(i).all() != 255).then_some(self.proxy_finish_us.samples[i]),
            1 => Some(self.desk.finish_us.samples[i]),
            2 => Some(self.publisher_finish_us.samples[i]),
            3 => Some(self.capture_finish_us.samples[i]),
            4 => *g.finish_us.samples.get(i)?,
            6 => p.monitor.as_ref()?.turn_us.get(i)?.2,
            _ => *p.offset_us.get(i)?,
        };
        let missing = match lane {
            0 => self.drops(i).all(),
            1 => mask(&self.desk.missing_masks, i),
            3 => mask(&self.missing_masks, i),
            _ => 0,
        };
        Some(Point {
            edit_fault: match lane {
                3 => self
                    .retrospective_mark
                    .as_ref()
                    .and_then(|m| m.command_fault(i)),
                4 => g
                    .recut
                    .as_ref()
                    .filter(|c| c.missed_at(self.replay_start, i))
                    .and_then(recut::Receipt::problem),
                _ => None,
            },
            drain: if lane == 4 {
                i.checked_sub(self.frames - READ - self.retained_extra_ticks)
                    .and_then(|j| self.read_drain_us.get(j))
                    .copied()
            } else {
                None
            },
            monitor: lane == 6,
            declined: lane == 4 && g.declined.binary_search(&i).is_ok(),
            us,
            missing,
            budget: if lane == 4 { g.budget_us } else { PERIOD },
            black: lane == 5 && p.black_staged.binary_search(&i).is_ok(),
        })
    }
    fn next(&self, from: usize) -> Option<usize> {
        (from..self.width())
            .chain(0..from)
            .find(|&i| (0..LANES).any(|l| self.point(l, i).is_some_and(|p| p.fault())))
    }

    fn window_version(&self) -> Option<u8> {
        let suffix = self.schema.strip_prefix("replay-window-")?;
        if !matches!(suffix.as_bytes().first(), Some(b'1'..=b'9')) {
            return None;
        }
        suffix.parse::<u8>().ok().filter(|v| *v <= 13)
    }

    fn validate(&self) -> Result<()> {
        let n = self.frames;
        ensure!(
            (match self.window_version() {
                Some(1) => self.grade.camera_cycle.is_none(),
                Some(_) => self.grade.camera_cycle.is_some() && self.mxl_history == Some(5),
                None => false,
            }) && self.valid_retention()
                && self.synthetic
                && self.grade.valid_rotation()
                && (if self.shared_source {
                    self.hq_offset == 0
                } else {
                    self.clip_frames == 8
                })
                && matches!(self.clip_frames, 0 | 8 | 50)
                && (100..=MAX_FRAMES).contains(&n)
                && matches!(self.shards, 1 | 2 | 4 | 8)
                && valid_placement(self.hq_cpus.as_deref(), 2 * self.shards)
                && self.proxy_shards.is_none_or(|p| self.clip_frames > 0
                    && matches!(p, 1 | 2 | 4 | 8)
                    && p >= self.shards)
                && valid_placement(
                    self.proxy_cpus.as_deref(),
                    self.proxy_shards.unwrap_or(self.shards)
                )
                && self.proxy_cpus.as_ref().is_none_or(|reserved| {
                    [&self.hq_cpus, &self.grade.worker_cpus]
                        .into_iter()
                        .flatten()
                        .flatten()
                        .all(|cpu| !reserved.contains(cpu))
                })
                && self.hq_offset <= 1500
                && self.cut_slip_us <= 40_000
                && (!self.shared_source || self.cut_slip_us == 0)
                && (self.hq_offset + 1..=self.hq_offset + 3).contains(&self.mxl_lag)
                && self.mxl_history.is_none_or(|h| h == 5)
                && self.mxl_lag + (READ + self.retained_extra_ticks) as u64 + 51 < n as u64
                && self.valid_phasing(),
            "Expected a shared or paired-clip eight-input rehearsal"
        );
        for list in [&self.missing_masks, &self.desk.missing_masks] {
            ensure!(
                list.windows(2).all(|p| p[0].0 < p[1].0)
                    && list.iter().all(|&(i, m)| i < n && m != 0),
                "Invalid camera gaps"
            );
        }
        let reads = (0..n - READ)
            .map(|i| {
                2 - (self.read_mask(i) & (3 << (self.grade.camera(i) & !1))).count_ones() as usize
            })
            .sum::<usize>();
        let surviving = (n - self.slots_per_input.unwrap_or(16) + self.mark_len()..n)
            .map(|i| mask(&self.missing_masks, i).count_zeros() as usize)
            .sum::<usize>();
        ensure!(
            self.grade.recut.as_ref().is_none_or(|c| c.valid(self))
                && self.valid_omission()
                && self.delayed_reads == reads
                && self
                    .partner_views
                    .is_none_or(|count| self.verified_read_bytes.is_some()
                        && count
                            == (0..n - READ)
                                .filter(
                                    |&i| self.read_mask(i) & (1 << (self.grade.camera(i) ^ 1)) == 0
                                )
                                .count())
                && self
                    .held_camera_mask
                    .is_none_or(|held| held
                        == !self.mark().fold(0, |m, i| m | mask(&self.missing_masks, i)))
                && self
                    .verified_read_bytes
                    .is_none_or(|bytes| self.retained_extra_ticks > 0
                        && bytes == reads as u64 * replay_processing::v210::FRAME_BYTES as u64)
                && self
                    .verified_tail_slots
                    .is_none_or(|slots| slots == surviving)
                && self.valid_resident_slots()
                && self.desk.phase_us <= self.desk.wait_until_us
                && self.desk.wait_until_us < PERIOD
                && self
                    .desk
                    .payload_model
                    .as_ref()
                    .is_none_or(|model| model.valid(
                        n,
                        self.desk.complete_sets,
                        &self.desk.finish_us.samples
                    ))
                && self.desk.complete_sets == n - self.desk.missing_masks.len(),
            "Inconsistent delivery counts"
        );
        for t in [
            &self.proxy_finish_us,
            &self.desk.finish_us,
            &self.publisher_finish_us,
            &self.capture_finish_us,
        ] {
            ensure!(
                t.samples.len() == n
                    && t.late
                        .iter()
                        .copied()
                        .eq((0..n).filter(|&i| t.samples[i] >= PERIOD)),
                "Invalid input timing"
            );
        }
        ensure!(
            if self.cut_slip_us == 0 {
                self.cut_checks.is_empty()
            } else {
                self.cut_checks.iter().map(|c| c.source).eq(self.cuts())
                    && self.cut_checks.iter().all(|c| c.valid(self))
            },
            "Inconsistent injected cut evidence"
        );
        ensure!(
            self.valid_mark_time()
                && self.ingest_finish_us.as_ref().is_none_or(|v| v.len() == n
                    && v.iter()
                        .zip(&self.capture_finish_us.samples)
                        .all(|(&a, &b)| a <= b)),
            "Invalid capture completion timing"
        );
        self.publisher_finish_us
            .check_history(8 / self.shards, None, 0, None)?;
        ensure!(
            self.valid_drops()
                && self.desk.valid_misses(self)
                && self.desk.valid_rechecks(n)
                && self
                    .desk
                    .valid_batches(8 / self.proxy_shards.unwrap_or(self.shards)),
            "Invalid proxy sampling or JPEG batch evidence"
        );
        let gaps = self.replay_start.map(|_| {
            (0..n - READ)
                .filter_map(|i| {
                    let m = self.read_mask(i);
                    (m != 0).then_some((i, m))
                })
                .collect::<Vec<_>>()
        });
        self.capture_finish_us.check_history(
            8 / self.shards,
            Some(gaps.as_deref().unwrap_or(&self.missing_masks)),
            self.retained_extra_ticks,
            Some(&self.grade),
        )?;
        ensure!(
            self.valid_distribution() && self.valid_capture_order(),
            "Invalid per-shard HQ timing"
        );
        ensure!(self.valid_audit(), "Inconsistent retained HQ checks");
        self.validate_output(n - READ)?;
        ensure!(
            self.valid_joint_link(),
            "Invalid shared camera and return model"
        );
        ensure!(
            self.clean == self.next(0).is_none(),
            "Contradictory combined verdict"
        );
        Ok(())
    }

    fn insert(&self) -> Option<replay_pipeline::Insert> {
        let first = self.replay_source.unwrap_or_default() as u64;
        let (a, b) = self.grade.slow_section.unwrap_or((0, self.mark_len()));
        replay_pipeline::Insert::with_section(
            first..first.checked_add(self.mark_len() as u64)?,
            self.replay_start? as u64,
            match self.grade.replay_repeats {
                Some(2) => replay_pipeline::ReplaySpeed::Half,
                Some(4) => replay_pipeline::ReplaySpeed::Quarter,
                None => replay_pipeline::ReplaySpeed::Normal,
                _ => return None,
            },
            a as u64..b as u64,
        )
    }
    fn replayed(&self, i: usize) -> Option<usize> {
        self.insert()?.timestamp(i as u64).map(|s| s as usize)
    }
    fn read_mask(&self, i: usize) -> u8 {
        if self.replayed(i).is_some() {
            !self.held_camera_mask.unwrap_or_default()
        } else {
            mask(&self.missing_masks, i)
        }
    }
    fn mark(&self) -> std::ops::Range<usize> {
        let start = self.replay_source.unwrap_or_default();
        start..start + self.mark_len()
    }
    fn mark_len(&self) -> usize {
        if self.replay_start.is_some() {
            self.grade.replay_len.unwrap_or(25)
        } else if self.held_camera_mask.is_some() {
            2
        } else {
            0
        }
    }

    fn valid_resident_slots(&self) -> bool {
        let Some(verified) = self.verified_resident_slots else {
            return true;
        };
        let Some(slots) = self.slots_per_input else {
            return false;
        };
        if self.verified_tail_slots.is_none() || slots > self.frames || slots == 0 {
            return false;
        }
        let indexed = self.held_camera_mask.is_some();
        let first = if indexed { 0 } else { self.frames - slots };
        let mut received = [self.frames - first; 8];
        for &(_, mask) in self.missing_masks.iter().filter(|&&(i, _)| i >= first) {
            for (id, count) in received.iter_mut().enumerate() {
                *count -= usize::from(mask & (1 << id) != 0);
            }
        }
        // An indexed write reserves a slot before its completion. Only
        // a failed final turn can leave a previously full ring short.
        let last = mask(&self.missing_masks, self.frames - 1);
        received
            .into_iter()
            .enumerate()
            .all(|(id, n)| verified[id] == n.min(slots - usize::from(last & (1 << id) != 0)))
    }

    fn valid_retention(&self) -> bool {
        if !self.valid_length() {
            return false;
        }
        let extra = self.retained_extra_ticks;
        let first = self.replay_source.unwrap_or_default();
        let Some(version) = self.window_version() else {
            return false;
        };
        if (version >= 5) != self.replay_start.is_some()
            || (self.grade.replay_cut.is_none()
                && (self.schema == "replay-window-6") != (first > 0))
            || !self.valid_replay_cut()
            || self.replay_source.is_some() && self.replay_start.is_none()
        {
            return false;
        }
        if let Some(start) = self.replay_start {
            if !(13..=23).contains(&extra)
                || start > MAX_FRAMES
                || self.mxl_lag > 3
                || self.grade.input_slots > 50
                || self.grade.programme.monitor.is_none()
            {
                return false;
            }
            let turn = start + self.programme_delay();
            if !(500..=1500).contains(&turn.saturating_sub(first))
                || turn + self.grade.replay_ticks() >= self.frames
            {
                return false;
            }
        }
        if version >= 4 {
            if self.held_camera_mask.is_none()
                || self.verified_read_bytes.is_none()
                || self.read_cycle.is_none()
            {
                return false;
            }
        } else if self.held_camera_mask.is_some() {
            return false;
        }
        if self.read_cycle.is_some() && self.read_cycle != self.grade.camera_cycle {
            return false;
        }
        if self.grade.camera_cycle.and_then(fixed_pair).is_some()
            && (extra == 0 || self.read_cycle.is_none())
        {
            return false;
        }
        if version < 3 {
            return extra == 0
                && self.read_drain_us.is_empty()
                && self.slots_per_input.is_none_or(|n| n == 16);
        }
        (1..=48).contains(&extra)
            && self.slots_per_input
                == Some(extra + 16 + usize::from(self.replay_start.is_some()) * self.mark_len())
            && self.verified_tail_slots.is_some()
            && self.read_drain_us.len() == extra
            && matches!(self.clip_frames, 8 | 50)
            && self.first_grain.is_some()
            && self.hq_offset == 0
    }

    fn valid_immutable(&self, n: usize) -> bool {
        let g = &self.grade;
        if !self.valid_early_loans(n) {
            return false;
        }
        let Some(count) = g.immutable else {
            return true;
        };
        if !g.loan {
            return count == 0;
        }
        count
            == g.loan_count(n, |i| {
                i >= n - self.retained_extra_ticks
                    || (self.replay_start.is_some()
                        && !self.awaiting_hold(i)
                        && (self.mark().contains(&i) || self.replayed(i).is_some())
                        && self.held_camera_mask.unwrap_or_default() & (1 << g.camera(i)) != 0)
            })
    }

    fn valid_early_loans(&self, n: usize) -> bool {
        let g = &self.grade;
        match (g.early_loans, g.reclaimed) {
            (None, None) => true,
            (Some(early), Some(reclaimed)) if g.immutable.is_some() => {
                if self.replay_start.is_none() || !g.loan {
                    return early == 0 && reclaimed == 0;
                }
                let held = self.held_camera_mask.unwrap_or_default();
                let before_drain = n - self.retained_extra_ticks;
                let eligible = |i| {
                    if self.awaiting_hold(i) {
                        self.retrospective_mark
                            .as_ref()
                            .is_some_and(|mark| mark.rolling_loans)
                    } else {
                        i < self.mark().start || held & (1 << g.camera(i)) == 0
                    }
                };
                // A queue refusal may occur after a spare was reserved.
                let scheduled = (0..before_drain)
                    .filter(|&i| eligible(i) && self.read_mask(i) & (1 << g.camera(i)) == 0)
                    .count();
                early == g.loan_count(before_drain, eligible) && reclaimed <= scheduled
            }
            _ => false,
        }
    }

    fn validate_output(&self, n: usize) -> Result<()> {
        let g = &self.grade;
        let p = &g.programme;
        let samples = &g.finish_us.samples;
        ensure!(
            (12..=50).contains(&g.input_slots)
                && g.budget_us == g.input_slots as u64 * PERIOD
                && (1..=12).contains(&g.workers)
                && valid_placement(g.worker_cpus.as_deref(), g.workers)
                && g.quiet_us <= 6000
                && g.nice_increment <= 19
                && g.reserve_us < g.budget_us
                && (g.reserve_us != 0 || g.declined.is_empty())
                && g.valid_declines()
                && ordered(&g.declined, n)
                && g.declined
                    .iter()
                    .all(|&i| g.missing.binary_search(&i).is_ok()
                        && self.read_mask(i) & (1 << g.camera(i)) == 0)
                && samples.len() == n
                && g.valid_look()
                && g.valid_revision()
                && g.valid_jobs()
                && self.valid_repeat_work()
                && p.offset_us.len() == n
                && ordered(&p.black_staged, n)
                && p.valid_turns()
                && p.first > self.programme_delay() as u64
                && self.first_grain.map_or(self.shared_source, |base| base
                    == p.first - self.programme_delay() as u64)
                && p.first.checked_add(self.frames as u64).is_some(),
            "Invalid output window"
        );
        ensure!(
            p.valid_proof() && self.valid_inputs(),
            "Inconsistent programme or camera proof"
        );
        ensure!(p.valid_monitor(), "Invalid programme monitor samples");
        ensure!(
            self.valid_replay_returns(),
            "Inconsistent held replay readbacks"
        );
        ensure!(
            g.missing
                .iter()
                .copied()
                .eq((0..n).filter(|&i| samples[i].is_none()))
                && g.verified == n - g.missing.len()
                && g.refused
                    .as_ref()
                    .is_none_or(|rows| rows.iter().map(|&(i, _)| i).eq(g
                        .missing
                        .iter()
                        .copied()
                        .filter(|&i| g.declined.binary_search(&i).is_err()
                            && self.read_mask(i) & (1 << g.camera(i)) == 0)))
                && self.valid_immutable(n)
                && g.loaned
                    == if g.loan {
                        g.loan_count(n - self.retained_extra_ticks, |i| {
                            i >= self.mark().end
                                && !self.awaiting_hold(i)
                                && self.replayed(i).is_none()
                                && (self.replay_start.is_none()
                                    || self.held_camera_mask.unwrap_or_default()
                                        & (1 << g.camera(i))
                                        != 0)
                        })
                    } else {
                        0
                    }
                && g.late
                    .iter()
                    .copied()
                    .eq((0..n).filter(|&i| samples[i].is_some_and(|v| v >= g.budget_us))),
            "Invalid grade counts"
        );
        ensure!(
            (0..n).all(
                |i| (self.read_mask(i) & (1 << g.camera(i)) == 0 || samples[i].is_none())
                    && (samples[i].is_some_and(|t| t < g.budget_us)
                        || p.black_staged.binary_search(&i).is_ok())
            ),
            "Invalid substitution evidence"
        );
        let skipped = p.offset_us.iter().filter(|x| x.is_none()).count();
        let late = p
            .offset_us
            .iter()
            .flatten()
            .filter(|&&t| t >= PERIOD)
            .count();
        ensure!(
            p.skipped == skipped
                && p.read_back == n - skipped
                && p.late == late
                && p.clean == (late == 0 && skipped == 0 && p.black_staged.is_empty()),
            "Invalid MXL evidence"
        );
        Ok(())
    }
}

struct View {
    scan: returns::Scan,
    showing_return: bool,
    trace: Option<held::Trace>,
    joint: bool,
    showing_proof: bool,
    compare_angle: Option<usize>,
    bank: Option<super::sample::Bank>,
    failed_open: bool,
    miss_index: usize,
    rate: usize,
    traffic: usize,
    axis: Axis,
    other_axis: Axis,
    anchor: usize,
    output: Continuity,
    report: Report,
    focus: gpui::FocusHandle,
    slot: usize,
}

#[derive(Default)]
struct Incidents {
    total: usize,
    runs: Vec<std::ops::Range<usize>>,
}

impl Incidents {
    fn record(&mut self, i: usize) {
        self.total += 1;
        if let Some(last) = self.runs.last_mut().filter(|run| run.end == i) {
            last.end += 1;
        } else {
            self.runs.push(i..i + 1);
        }
    }
    fn next(&self, slot: usize) -> Option<usize> {
        let n = self.runs.partition_point(|r| r.start <= slot);
        self.runs
            .get(n)
            .or_else(|| self.runs.first())
            .map(|r| r.start)
    }
    fn badge(&self) -> Option<String> {
        match self.runs.as_slice() {
            [] => None,
            [r] if self.total == 1 => Some(format!("Fault at {} ›", r.start)),
            [r] => Some(format!(
                "{} faults · {}–{} ›",
                self.total,
                r.start,
                r.end - 1
            )),
            runs => Some(format!("{} faults · {} runs ›", self.total, runs.len())),
        }
    }
}

#[derive(Default)]
struct Overlap {
    faults: usize,
    tight: usize,
    closest: Option<(u64, usize)>,
}

impl Overlap {
    fn record(&mut self, turn: usize, spare: u64) {
        if spare == 0 {
            self.faults += 1;
        } else {
            self.tight += usize::from(spare < 5_000);
            if self.closest.is_none_or(|(best, _)| spare < best) {
                self.closest = Some((spare, turn));
            }
        }
    }

    fn tip(&self) -> String {
        let Some((us, turn)) = self.closest else {
            return "No clear turns with all lanes running".into();
        };
        format!(
            "Clear turns with <5 ms spare: {} · Least spare {:.3} ms on turn {turn} · Excludes lead-in and tail",
            self.tight,
            us as f64 / 1000.
        )
    }
}

struct Axis {
    overlap: Overlap,
    incidents: [Incidents; LANES],
    pages: Vec<Page>,
    closest: usize,
    peaks: [Option<(usize, u64)>; LANES],
}
impl Axis {
    fn navigate(
        &self,
        report: &Report,
        slot: usize,
        lane: usize,
        key: &str,
    ) -> Option<(usize, usize)> {
        let last = report.width() - 1;
        let next = match key {
            "left" => slot.saturating_sub(1),
            "right" => (slot + 1).min(last),
            "pageup" => slot.saturating_sub(PAGE),
            "pagedown" => (slot + PAGE).min(last),
            "home" => 0,
            "end" => last,
            "m" => {
                let i = self.next(report, slot);
                return Some((i, report.anchor(i)));
            }
            "w" => return self.peaks[lane].map(|(i, _)| (i, lane)),
            "o" => return report.counterpart(slot, lane),
            "j" => {
                let source = slot - report.delay(lane);
                let next = report
                    .cuts()
                    .find(|&i| i > source)
                    .or_else(|| report.cuts().next())?;
                let target = if report.cut_slip_us > 0 { 2 } else { 5 };
                return Some((next + report.delay(target), target));
            }
            "n" => return self.incidents[lane].next(slot).map(|i| (i, lane)),
            "up" => {
                return (0..lane)
                    .rev()
                    .find(|&l| report.point(l, slot).is_some())
                    .map(|l| (slot, l));
            }
            "down" => {
                return (lane + 1..LANES)
                    .find(|&l| report.point(l, slot).is_some())
                    .map(|l| (slot, l));
            }
            _ => return None,
        };
        let lane = if report.point(lane, next).is_some() {
            lane
        } else {
            report.anchor(next)
        };
        Some((next, lane))
    }

    fn next(&self, report: &Report, slot: usize) -> usize {
        if report.clean {
            return self.closest;
        }
        if self.pages.is_empty() {
            return report.next(slot + 1).unwrap_or(self.closest);
        }
        let span = report.overview_span();
        let page = slot / span;
        if self.pages[page].affected != 0
            && let Some(i) = (slot + 1..((page + 1) * span).min(report.width()))
                .find(|&i| (0..LANES).any(|l| report.point(l, i).is_some_and(|p| p.fault())))
        {
            return i;
        }
        self.pages[page + 1..]
            .iter()
            .chain(&self.pages[..=page])
            .find(|p| p.affected != 0)
            .map_or(self.closest, |p| p.jump)
    }
    // Visit each scheduled point once per clock. Incidents count lane
    // failures; the overview and overlap count distinct affected turns.
    fn new(report: &Report) -> Self {
        let mut incidents: [Incidents; LANES] = Default::default();
        let mut peaks = [None; LANES];
        let mut overlap = Overlap::default();
        let shared = if report.release && report.has_delay() {
            report.overlap()
        } else {
            0..0
        };
        let width = report.width();
        let span = report.overview_span();
        let show = report.frames > MINUTE || report.has_delay();
        let mut pages = Vec::with_capacity(if show { width.div_ceil(span) } else { 0 });
        for first in (0..width).step_by(span) {
            let mut page = Page {
                affected: 0,
                jump: first,
            };
            let mut best = u64::MAX;
            for i in first..(first + span).min(width) {
                let mut spare = u64::MAX;
                for (lane, (peak, events)) in peaks.iter_mut().zip(&mut incidents).enumerate() {
                    let Some(point) = report.point(lane, i) else {
                        continue;
                    };
                    if let Some(us) = point.us
                        && peak.is_none_or(|(_, worst)| us > worst)
                    {
                        *peak = Some((i, us));
                    }
                    let margin = point.spare();
                    if margin == 0 {
                        events.record(i);
                    }
                    spare = spare.min(margin);
                }
                if shared.contains(&i) && spare != u64::MAX {
                    overlap.record(i, spare);
                }
                if spare < best {
                    best = spare;
                    page.jump = i;
                }
                page.affected += usize::from(spare == 0);
            }
            if show {
                pages.push(page);
            }
        }
        Self {
            incidents,
            peaks,
            pages,
            overlap,
            closest: report.closest_peak(&peaks),
        }
    }
}

/// One overview segment. Count affected positions,
/// not individual faults: a black output and its late grade may coincide.
struct Page {
    affected: usize,
    jump: usize,
}

impl Page {
    fn tip(&self, report: &Report, first: usize, last: usize) -> String {
        let unit = if report.release { "Turns" } else { "Frames" };
        let lane = report.anchor(self.jump);
        let target = if self.affected == 0 {
            let point = report.point(lane, self.jump).unwrap();
            let left = point.spare();
            format!("Least spare {:.3} ms", left as f64 / 1000.)
        } else {
            "First fault".into()
        };
        format!(
            "{unit} {first}–{last} · {} affected · {target}: {} at {}",
            self.affected, NAMES[lane], self.jump
        )
    }
}

impl Report {
    // Keep roughly a hundred clickable segments for longer rehearsals.
    // The detailed view and Page Up/Down always cover three seconds.
    fn overview_span(&self) -> usize {
        if self.frames > 5 * MINUTE {
            2 * PAGE
        } else {
            PAGE
        }
    }
}

impl View {
    fn link_peak(&self) -> Option<(usize, String, bool)> {
        self.link()?.selected(self.traffic).0.peak(self.rate)
    }

    fn jump_link(&mut self, cx: &mut Context<Self>) {
        if let Some((source, ..)) = self.link_peak() {
            (self.slot, self.anchor) = if self.joint {
                self.report.link_target(source)
            } else {
                (source, 1)
            };
            cx.notify();
        }
    }

    fn cycle_link(&mut self, cx: &mut Context<Self>) {
        if self.anchor != 1 && !(self.anchor == 6 && self.joint) {
            return;
        }
        let desk = &self.report.desk;
        let misses = desk.misses(self.slot);
        if self.anchor == 1 && misses.len() > 1 {
            self.miss_index = (self.miss_index + 1) % misses.len();
            cx.notify();
        } else if desk.payload_model.is_some() {
            self.rate = (self.rate + 1) % 5;
            cx.notify();
        }
    }

    fn cycle_traffic(&mut self, cx: &mut Context<Self>) {
        if self.link().is_some_and(payload::Link::has_comparison) {
            self.traffic = (self.traffic + 1) % 3;
            cx.notify();
        }
    }

    fn diagnosis(&self, cx: &Context<Self>) -> gpui::AnyElement {
        if let Some((line, missing)) = self.traced_capture() {
            return text(line, if missing { AMBER } else { BLUE }).into_any_element();
        }
        if self.anchor == 6 && !self.joint && self.report.desk.with_return.is_some() {
            return row()
                .flex_wrap()
                .child(self.report.detail(6, self.slot))
                .child(self.joint_button(cx))
                .into_any_element();
        }
        if self.anchor != 1 && !(self.anchor == 6 && self.joint) {
            return self
                .report
                .detail(self.anchor, self.slot)
                .into_any_element();
        }
        let desk = &self.report.desk;
        let misses = desk.misses(self.slot);
        if !misses.is_empty() {
            let m = &misses[self.miss_index % misses.len()];
            let ms = |v: u64| v as f64 / 1000.;
            let cam = char::from(b'A' + m.camera as u8);
            let status = m.status.map_or("missing", ProxyStatus::label);
            let window = if desk.delayed_proxy.as_ref().is_some_and(|d| d.matches(m)) {
                format!("Injected delay · Wait to +{:.2}", ms(desk.wait_until_us))
            } else {
                desk.sample_window(m.check_us)
            };
            let mut summary = format!(
                "{cam} {status} · {window} · ms: Read {:.2}–{:.2}",
                ms(m.check_us),
                ms(m.miss_us)
            );
            if let Some(why) = self.report.drops(m.source).cause(m.camera) {
                summary.push_str(&format!(" · No publication: {why}"));
            } else if let (Some(start), Some(end)) = (m.publish_start_us, m.published_us) {
                summary.push_str(&format!(" · Publish {:.2}–{:.2}", ms(start), ms(end)));
            }
            if let (Some(cpu), Some(publish), Some(start)) =
                (m.render_cpu_us, m.publish_start_us, m.render_start_us)
            {
                summary.push_str(&format!(
                    " · Render {:.2} ({:.2} CPU{})",
                    ms(publish - start),
                    ms(cpu),
                    m.render_wait_us
                        .map_or_else(String::new, |t| format!(", {:.2} queued", ms(u64::from(t))))
                ));
            }
            if misses.len() == 1 {
                return text(summary, AMBER).into_any_element();
            }
            return text(format!("{summary}   L  Next camera ›"), AMBER)
                .id("next-miss")
                .cursor_pointer()
                .bg(rgb(PANEL))
                .px_2()
                .hover(|el| el.bg(rgb(0x25435b)))
                .on_click(cx.listener(|v, _, _, cx| v.cycle_link(cx)))
                .into_any_element();
        }
        if let Some(link) = self.link() {
            let joint = self.joint;
            let (tick, ready) = if joint {
                let tick = self.report.release_turn(self.slot, self.anchor);
                (tick, self.report.link_ready(tick).0)
            } else {
                (self.slot, desk.finish_us.samples[self.slot])
            };
            let traffic = self.traffic;
            let (model, label) = link.selected(traffic);
            let tip = model.tip();
            let rate = self.rate;
            let summary = text(
                model.summary(rate, tick, ready),
                if model.late(rate) { AMBER } else { BLUE },
            )
            .id("jpeg-link")
            .cursor_pointer()
            .bg(rgb(PANEL))
            .px_1()
            .hover(|el| el.bg(rgb(0x25435b)))
            .tooltip(move |_, cx| cx.new(|_| super::TimelineTip(tip.clone())).into())
            .on_click(cx.listener(|v, _, _, cx| v.cycle_link(cx)));
            return row()
                .flex_wrap()
                .when(desk.with_return.is_some(),|el|el.child(self.joint_button(cx)))
                .when(link.has_comparison(),|el|el.child(text(format!("Y  {label} ›"),BLUE)
                    .id("jpeg-sharing").cursor_pointer().bg(rgb(PANEL)).px_2()
                    .hover(|el|el.bg(rgb(0x25435b)))
                    .tooltip(|_,cx|cx.new(|_|super::TimelineTip("Model 24 Mbit/s extra traffic · 60 kB every 20 ms or 1,200 B every 0.4 ms".into())).into())
                    .on_click(cx.listener(|v,_,_,cx|v.cycle_traffic(cx)))))
                .child(summary)
                .when_some(self.link_peak(), |el, (_, label, late)| {
                    el.child(
                        text(label, if late { AMBER } else { BLUE })
                            .id("jpeg-peak")
                            .cursor_pointer()
                            .bg(rgb(PANEL))
                            .px_1()
                            .hover(|el| el.bg(rgb(0x25435b)))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if v.rate == rate && v.traffic==traffic && v.joint==joint {
                                    v.jump_link(cx)
                                }
                            })),
                    )
                })
                .into_any_element();
        }
        let missing = self.report.frames - desk.complete_sets;
        if missing > 0 {
            text(
                format!(
                    "No link estimate · JPEG sets incomplete: {missing} · N next JPEG incident"
                ),
                AMBER,
            )
            .into_any_element()
        } else {
            text("No JPEG link estimate in this report", MUTED).into_any_element()
        }
    }

    fn overview(&self, cx: &Context<Self>) -> impl IntoElement {
        let span = self.report.overview_span();
        let current = self.slot / span;
        let mut strip = div().flex().flex_1().h(px(20.)).gap(px(1.));
        let release = self.report.release;
        for (index, page) in self.axis.pages.iter().enumerate() {
            let jump = page.jump;
            let last = ((index + 1) * span).min(self.report.width()) - 1;
            let tip = page.tip(&self.report, index * span, last);
            let fraction = page.affected as f32 / (last + 1 - index * span) as f32;
            let overlap = self.report.overlap();
            let outside = release
                && self.report.has_delay()
                && (last < overlap.start || index * span >= overlap.end);
            strip = strip.child(
                div()
                    .id(("jump-page", index))
                    .tooltip(move |_, cx| cx.new(|_| super::TimelineTip(tip.clone())).into())
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .bg(rgb(if outside { 0x364557 } else { 0x286b69 }))
                    // One missing picture must be visible, but a nearly
                    // clean page should not resemble a continuous outage.
                    .when(fraction > 0., |el| {
                        el.child(
                            div()
                                .w_full()
                                .h(gpui::relative(fraction))
                                .min_h(px(3.))
                                .bg(rgb(AMBER)),
                        )
                    })
                    .cursor_pointer()
                    .when(current == index, |el| {
                        el.border_b_4().border_color(rgb(0xffffff))
                    })
                    .hover(|el| el.border_b_4().border_color(rgb(BLUE)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if v.report.release == release {
                            v.slot = jump;
                            v.anchor = v.report.anchor(jump);
                            cx.notify();
                        }
                    })),
            );
        }
        let affected = self.axis.pages.iter().map(|p| p.affected).sum::<usize>();
        let unit = match (release, affected) {
            (true, 1) => "turn",
            (true, _) => "turns",
            (false, 1) => "frame",
            (false, _) => "frames",
        };
        row()
            .child(text(
                format!(
                    "{}:{:02}   ·   {affected} affected {unit}",
                    self.slot / MINUTE,
                    (self.slot % MINUTE) / 50
                ),
                MUTED,
            ))
            .child(strip)
            .when(!self.report.has_delay(), |el| {
                el.child(text(
                    if span == PAGE {
                        "Jump by 3 s"
                    } else {
                        "6 s blocks"
                    },
                    BLUE,
                ))
            })
            .when(self.report.has_delay(), |el| {
                let span = self.report.overlap();
                let overlap = if release {
                    &self.axis.overlap
                } else {
                    &self.other_axis.overlap
                };
                let tip = overlap.tip();
                let faults = overlap.faults;
                let result = match faults {
                    0 => overlap.closest.map_or_else(
                        || "no turns".into(),
                        |(us, _)| format!("min {:.3} ms spare", us as f64 / 1000.),
                    ),
                    1 => "1 affected turn".into(),
                    n => format!("{n} affected turns"),
                };
                let edge = if release && self.slot == span.start {
                    "end"
                } else {
                    "start"
                };
                el.child(
                    text(
                        format!(
                            "F   All lanes {:.2} s · {result} · {edge} ›",
                            span.len() as f64 / 50.
                        ),
                        if faults == 0 { BLUE } else { AMBER },
                    )
                    .id("overlap")
                    .tooltip(move |_, cx| cx.new(|_| super::TimelineTip(tip.clone())).into())
                    .cursor_pointer()
                    .bg(rgb(PANEL))
                    .px_2()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(|v, _, _, cx| v.jump_overlap(cx))),
                )
            })
    }
    fn jump_overlap(&mut self, cx: &mut Context<Self>) {
        if !self.report.has_delay() {
            return;
        }
        let span = self.report.overlap();
        let end = self.report.release && self.slot == span.start;
        if !self.report.release {
            self.toggle(cx);
        }
        self.slot = if end { span.end - 1 } else { span.start };
        self.anchor = 5;
        cx.notify();
    }
    fn toggle(&mut self, cx: &mut Context<Self>) {
        // Keep the 15k-turn scans off the operator's key path.
        (self.slot, self.anchor) = self.report.change_axis(self.slot, self.anchor);
        std::mem::swap(&mut self.axis, &mut self.other_axis);
        cx.notify();
    }
    fn jump_output(&mut self, cut: bool, cx: &mut Context<Self>) {
        let slot = if cut {
            self.report
                .next_cut(&self.output.missed_cuts, self.slot, self.anchor)
        } else {
            (self.output.longest > 0).then_some(self.output.start + self.report.delay(5))
        };
        if let Some(slot) = slot {
            self.slot = slot;
            self.anchor = 5;
            cx.notify();
        }
    }
    fn continuity(&self, cx: &Context<Self>) -> impl IntoElement {
        let c = &self.output;
        let n = self.report.grade.programme.offset_us.len();
        let label = format!("Programme: {} / {n} on time with grade", c.timely);
        let cuts = c.missed_cuts.len();
        row()
            .flex_wrap()
            .child(text(label, if c.longest == 0 { MINT } else { AMBER }))
            .when(self.report.cut_slip_us == 0 && cuts == 0, |el| {
                let r = &self.report;
                let (next, _) = self.axis.navigate(r, self.slot, self.anchor, "j").unwrap();
                let camera = r.grade.angle(next - r.delay(5));
                let count = r.cuts().count();
                el.child(
                    text(
                        format!("{count} cuts on time   ·   J   Next cut to {camera} ›"),
                        BLUE,
                    )
                    .id("next-cut")
                    .cursor_pointer()
                    .bg(rgb(PANEL))
                    .px_2()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(|v, _, _, cx| v.jump_cut(cx))),
                )
            })
            .when(c.longest > 0, |el| {
                el.child(
                    text(
                        format!(
                            "G   Longest gap {}   ›",
                            if c.longest < 50 {
                                format!("{} ms", 20 * c.longest)
                            } else {
                                format!("{} s", c.longest as f64 / 50.)
                            }
                        ),
                        AMBER,
                    )
                    .id("longest-gap")
                    .bg(rgb(PANEL))
                    .px_2()
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(|v, _, _, cx| v.jump_output(false, cx))),
                )
            })
            .when(cuts > 0, |el| {
                let r = &self.report;
                let next = r.next_cut(&c.missed_cuts, self.slot, self.anchor).unwrap() - r.delay(5);
                el.child(
                    text(
                        format!(
                            "C   {cuts} missed cut{} · {} at {next} ›",
                            if cuts == 1 { "" } else { "s" },
                            r.grade.angle(next)
                        ),
                        AMBER,
                    )
                    .id("missed-cut")
                    .bg(rgb(PANEL))
                    .px_2()
                    .cursor_pointer()
                    .hover(|el| el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(|v, _, _, cx| v.jump_output(true, cx))),
                )
            })
    }
    fn jump_insert(&mut self, cx: &mut Context<Self>) {
        if let Some(start) = self.report.replay_start {
            let first = start + self.report.delay(5);
            self.slot = if self.anchor >= 4
                && self
                    .report
                    .replayed(self.slot - self.report.delay(self.anchor))
                    .is_some()
            {
                first + self.report.grade.replay_ticks()
            } else {
                first
            };
            self.anchor = 5;
            cx.notify();
        }
    }
    fn jump_cut(&mut self, cx: &mut Context<Self>) {
        if let Some((slot, lane)) = self
            .axis
            .navigate(&self.report, self.slot, self.anchor, "j")
        {
            self.slot = slot;
            self.anchor = lane;
            cx.notify();
        }
    }
    fn strip(&self, lane: usize, height: f32, cx: &Context<Self>) -> gpui::Div {
        let r = &self.report;
        let start = self.slot / PAGE * PAGE;
        let mut plot = div().flex().w_full().h(px(height)).bg(rgb(PANEL));
        let release = r.release;
        for i in start..(start + PAGE).min(r.width()) {
            let point = r.point(lane, i);
            let source = point.as_ref().map(|_| i - r.delay(lane));
            let angle = source.filter(|_| lane >= 4).map(|s| r.grade.angle(s));
            let alternate = lane >= 4
                && source
                    .is_some_and(|s| r.grade.look.as_ref().is_some_and(|look| look.contains(s)));
            let base = r.grade.programme.first - r.programme_delay() as u64;
            let (color, h) = match &point {
                None => (0x364557, 0.1),
                Some(p) if p.fault() => (AMBER, 1.),
                Some(p) => (
                    if alternate { 0xa58adf } else { 0x409b91 },
                    (p.us.unwrap() as f32 / p.budget as f32).max(0.12),
                ),
            };
            let replay = source.filter(|_| lane >= 4).and_then(|s| r.replayed(s));
            plot = plot.child(
                div()
                    .id((NAMES[lane], i))
                    .tooltip(move |_, cx| {
                        cx.new(|_| {
                            let location = match (replay.or(source), angle) {
                                (Some(s), Some(a)) if release => {
                                    format!("Turn {i} · {a} source {s}")
                                }
                                (Some(s), Some(a)) => {
                                    format!("{a} source {s} · Grain {}", base + s as u64)
                                }
                                (Some(s), None) if release => format!("Turn {i} · Source {s}"),
                                (Some(s), None) => {
                                    format!("Source {s} · Grain {}", base + s as u64)
                                }
                                (None, _) => "Not scheduled".into(),
                            };
                            let lane = if alternate {
                                if lane == 6 {
                                    "Alternate return"
                                } else if lane == 4 {
                                    "Alternate grade"
                                } else {
                                    "Alternate programme"
                                }
                            } else {
                                NAMES[lane]
                            };
                            super::TimelineTip(if let Some(p) = &point {
                                format!("{lane} · {location} · {}", p.label())
                            } else {
                                format!("{lane} · {location}")
                            })
                        })
                        .into()
                    })
                    .w(gpui::relative(1. / PAGE as f32))
                    .flex()
                    .flex_col()
                    .justify_end()
                    .h_full()
                    .when(i == self.slot, |el| el.bg(rgb(0x355372)))
                    .when(i == self.slot, |el| {
                        el.child(div().w_full().h(px(4.)).bg(rgb(0xffffff)))
                    })
                    .child(div().w_full().h(px(h * (height - 4.))).bg(rgb(color)))
                    .when(source.is_some(), |el| {
                        el.cursor_pointer()
                            .hover(|el| el.bg(rgb(0x87caff)))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if release != v.report.release {
                                    return;
                                }
                                v.slot = i;
                                v.anchor = lane;
                                cx.notify();
                            }))
                    }),
            );
        }
        let p = r.point(lane, self.slot);
        let color = if p.as_ref().is_some_and(Point::fault) {
            AMBER
        } else {
            MUTED
        };
        let label = p.map_or_else(
            || r.unscheduled(lane, self.slot),
            |p| {
                if lane >= 4
                    && let Some(media) = r.replayed(self.slot - r.delay(lane))
                {
                    format!(
                        "{} replay {media} · {}",
                        r.grade.angle(self.slot - r.delay(lane)),
                        p.label()
                    )
                } else if lane >= 4 && r.release {
                    let source = self.slot - r.delay(lane);
                    format!(
                        "{} source {source}   ·   {}",
                        r.grade.angle(source),
                        p.label()
                    )
                } else if r.release {
                    format!("Source {}   ·   {}", self.slot - r.delay(lane), p.label())
                } else {
                    p.label()
                }
            },
        );
        let label = if lane >= 4
            && let Some(look) = &r.grade.look
            && let Some(source) = self
                .slot
                .checked_sub(r.delay(lane))
                .filter(|&s| s < r.frames - READ)
        {
            let active = if look.contains(source) {
                "Look 2"
            } else {
                "Base"
            };
            format!("{active} · {label}")
        } else {
            label
        };
        let incidents = &self.axis.incidents[lane];
        let total = incidents.total;
        let count = incidents.badge().unwrap_or_else(|| {
            let (_, us) = self.axis.peaks[lane].unwrap();
            format!("Peak {:.3} ms", us as f64 / 1000.)
        });
        let badge = text(count, if total == 0 { MINT } else { AMBER })
            .id(("lane-fault", lane))
            .when_some(r.shard_tip(lane), |el, tip| {
                el.tooltip(move |_, cx| cx.new(|_| super::TimelineTip(tip.clone())).into())
            })
            .map(|el| {
                el.cursor_pointer()
                    .hover(|el| el.bg(rgb(PANEL)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if release != v.report.release {
                            return;
                        }
                        v.anchor = lane;
                        v.slot = if total == 0 {
                            v.axis.peaks[lane].unwrap().0
                        } else {
                            v.axis.incidents[lane].next(v.slot).unwrap()
                        };
                        cx.notify();
                    }))
            });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                row()
                    .flex_wrap()
                    .child(text(
                        match lane {
                            0 if r.proxy_cpus.is_some() => "Proxy MXL · Split CPUs".to_owned(),
                            1 if r.desk.phase_us == r.desk.wait_until_us => {
                                format!("JPEG sample +{} ms", r.desk.phase_us as f64 / 1000.)
                            }
                            1 => format!(
                                "JPEG sample {}–{} ms",
                                r.desk.phase_us as f64 / 1000.,
                                r.desk.wait_until_us as f64 / 1000.
                            ),
                            2 if r.hq_offset > 0 => {
                                format!("HQ publish  +{:.2} s", r.hq_offset as f64 / 50.)
                            }
                            3 if r.has_delay() => {
                                format!("HQ capture  +{:.2} s", r.mxl_lag as f64 / 50.)
                            }
                            4 if r.grade.loan || r.grade.nice_increment != 0 => {
                                let mut s = String::from("Private grade");
                                if r.grade.loan {
                                    let loans = r.grade.loaned
                                        + r.grade.immutable.unwrap_or_default()
                                        + r.grade.early_loans.unwrap_or_default();
                                    s.push_str(&format!(" · {loans} loans"));
                                }
                                if r.grade.nice_increment != 0 {
                                    s.push_str(&format!(" · nice +{}", r.grade.nice_increment));
                                }
                                s
                            }
                            6 => r.grade.programme.monitor.as_ref().unwrap().label(),
                            _ => NAMES[lane].to_owned(),
                        },
                        if self.anchor == lane { BLUE } else { 0xf2f6fa },
                    ))
                    .child(text(label, color))
                    .child(badge),
            )
            .child(plot)
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.showing_proof {
            return self.proof_panel(window, cx);
        }
        if self.showing_return {
            self.schedule_scan(cx);
            return self.return_panel(cx).into_any_element();
        }
        let height = f32::from(window.viewport_size().height);
        let narrow = window.viewport_size().width < px(980.);
        let small = window.viewport_size().width < px(880.);
        let r = &self.report;
        let p = &r.grade.programme;
        let i = self.slot;
        let start = i / PAGE * PAGE;
        let n = r.width();
        let verdict = if self.output.longest == 0
            && let Some(reason) = r.grade.recut.as_ref().and_then(recut::Receipt::problem)
        {
            text(format!("Programme intact · {reason}"), AMBER)
        } else if r.clean {
            text("All local checks passed", MINT)
        } else if self.output.longest == 0 && p.monitor.as_ref().is_some_and(|m| !m.clean) {
            if self.axis.incidents[..5].iter().any(|lane| lane.total > 0) {
                text("Programme intact · Input and return faults", AMBER)
            } else {
                text("Programme intact · Return faults", AMBER)
            }
        } else if self.output.longest == 0
            && r.retrospective_mark
                .as_ref()
                .is_some_and(held::Retrospective::automatic_hold)
            && self
                .axis
                .incidents
                .iter()
                .map(|lane| lane.total)
                .sum::<usize>()
                == 1
            && r.missing_masks.is_empty()
            && r.capture_finish_us.late.is_empty()
        {
            text("Programme intact · Automatic hold", AMBER)
        } else if self.output.longest == 0 {
            text("Programme intact · Input faults", AMBER)
        } else {
            text("Programme impaired", AMBER)
        };
        let follow = i - r.delay(self.anchor);
        let replay = if self.anchor >= 4 {
            r.replayed(follow)
        } else {
            None
        };
        let source = p.first - r.programme_delay() as u64
            + if r.release { i } else { replay.unwrap_or(i) } as u64;
        let origin = self.input_origin();
        let cut = if let Some(ref label) = origin {
            if r.release {
                format!("Turn {i} · {label}")
            } else {
                label.clone()
            }
        } else if r.release {
            format!("Turn {i}   ·   TAI tick {source}")
        } else if self.anchor < 4 && r.replayed(i).is_some() {
            "Replaced by replay".into()
        } else if i < n - READ {
            format!("{} → Programme {}", r.grade.angle(i), p.first + i as u64)
        } else {
            "No scheduled output".into()
        };
        let shards = match r.proxy_shards {
            Some(p) if p != r.shards => format!("{} HQ / {p} proxy shards", r.shards),
            _ => format!("{} shards", r.shards),
        };
        let reserve = if r.grade.reserve_us == 0 {
            String::new()
        } else {
            format!(" · Reserve {} ms", r.grade.reserve_us as f64 / 1000.)
        };
        let capture = r.capture_phase_us.unwrap_or(r.hq_phase_us);
        let hq = if r.hq_cpus.is_some() {
            "Pinned HQ"
        } else {
            "HQ"
        };
        let mut phase = if capture == r.hq_phase_us {
            format!("{hq} +{} ms", r.hq_phase_us as f64 / 1000.)
        } else {
            format!(
                "{hq} pub +{} / cap +{} ms",
                r.hq_phase_us as f64 / 1000.,
                capture as f64 / 1000.
            )
        };
        if r.hq_spread_us > 0 {
            phase.push_str(&format!(" · Spread {} ms", r.hq_spread_us as f64 / 1000.));
        }
        if r.clip_frames > 0 {
            phase = format!(
                "{} · {phase} · Delay {} s",
                if r.clip_frames == 50 {
                    "Shared · 1 s loop"
                } else if r.shared_source {
                    "Shared"
                } else {
                    "Paired"
                },
                r.programme_delay() as f64 / 50.
            );
        }
        let history_warning = r.mxl_lag - r.hq_offset > r.mxl_history.unwrap_or(4) - 2;
        // Validation proves that every late or absent grade staged black.
        // Timely results can also miss the handoff. Staging does not
        // establish publication when transport skipped a tick.
        let black = p.black_staged.len();
        // Reserve space for incident rows so the independent return and
        // navigation remain visible on a short desk display. Keep the
        // scale stable while the operator moves between pictures.
        let alerts = [history_warning, r.cut_slip_us > 0, black > 0]
            .into_iter()
            .filter(|&shown| shown)
            .count();
        let usable = height - alerts as f32 * 28.;
        let compact = usable < 850.;
        let lanes = if p.monitor.is_some() {
            LANES
        } else {
            LANES - 1
        };
        let plot_height = ((usable - 570.) / lanes as f32).floor().clamp(14., 28.);
        let anchor = if narrow {
            [
                "Proxy",
                "JPEG",
                "Publish",
                "Capture",
                "Grade",
                "Programme",
                "Return",
            ][self.anchor]
        } else {
            NAMES[self.anchor]
        };
        let selected = replay.map_or_else(
            || format!("{anchor} · Source {follow}"),
            |s| format!("{anchor} · Replay {s}"),
        );
        let counterpart = r.counterpart(i, self.anchor).filter(|_| origin.is_none());
        let axis = format!("T   {} ›", if r.release { "Source" } else { "Release" });
        let workers = if r.grade.worker_cpus.is_some() {
            "pinned"
        } else {
            "workers"
        };
        // Keep the chart hit areas stationary while moving across
        // sources with and without detailed timings.
        let config = format!(
            "Synthetic · {shards} · {phase} · {} {workers} · Quiet {} ms{reserve}",
            r.grade.workers,
            r.grade.quiet_us as f64 / 1000.
        );
        let evidence = match self.anchor {
            1 => r.desk.sampler_detail(follow, self.miss_index).or_else(|| {
                r.delayed_detail(follow).map(|(line, _)| line).or_else(|| {
                    r.desk
                        .batch_detail(follow, 8 / r.proxy_shards.unwrap_or(r.shards))
                })
            }),
            3 => r.ingest_detail(follow),
            5 | 6 => p.turn_detail(follow),
            4 => r.grade.revision_detail(follow),
            _ => None,
        };
        let setup = r.setup_us.map(|us| {
            format!(
                "Setup {:.3} s before the 75-tick preroll · Includes HQ history allocation",
                us as f64 / 1_000_000.
            )
        });
        let detail = if let Some(line) = evidence {
            let tip = setup.map_or_else(|| config.clone(), |time| format!("{config} · {time}"));
            text(format!("Synthetic · {line}"), BLUE)
                .id("timing-config")
                .tooltip(move |_, cx| cx.new(|_| super::TimelineTip(tip.clone())).into())
                .into_any_element()
        } else {
            text(config, MUTED)
                .id("timing-config")
                .when_some(setup, |el, tip| {
                    el.tooltip(move |_, cx| cx.new(|_| super::TimelineTip(tip.clone())).into())
                })
                .into_any_element()
        };
        let warning = self.link().and_then(|link| {
            let local_late = !r.desk.finish_us.late.is_empty()
                || (self.joint && self.axis.incidents[6].total > 0);
            link.selected(self.traffic).0.warning(self.rate, local_late)
        });
        let title = if let Some((id, source)) = r.omit_hq {
            format!(
                "8 cameras · Omitted HQ {} {source}",
                char::from(b'A' + id as u8)
            )
        } else if p.phase_us != 0 {
            format!("8 cameras · Output phase +{} ms", p.phase_us as f64 / 1000.)
        } else if p.cut_slip_us == 0 {
            "Eight-camera rehearsal".to_owned()
        } else {
            format!(
                "8 cameras · Output +{} ms at cuts",
                p.cut_slip_us as f64 / 1000.
            )
        };
        let mut body=div().flex().flex_col().p_4().gap_2().when(compact,|el|el.p_3().gap_1())
            .child(row().flex_wrap().child(self.recut_title(title,cx)).child(verdict.text_xl()))
            .child(self.continuity(cx))
            .when_some(r.retention_label(),|el,(line,color)|el.child(self.retention_row(line,color,cx)))
            .when(history_warning,|el| el.child(text("Legacy 4-slot ring · 3 ticks can reach the writer’s reserved slot · Retest with 5 slots", AMBER)))
            .when(r.cut_slip_us>0, |el|el.child(text(r.slip_label(follow,self.output.missed_cuts.len()),BLUE)
                .id("next-injection").cursor_pointer().bg(rgb(PANEL)).px_2()
                .hover(|el|el.bg(rgb(0x25435b)))
                .on_click(cx.listener(|v,_,_,cx|v.jump_cut(cx)))))
            .child(self.diagnosis(cx))
            .when(black>0,|el|el.child(row().flex_wrap().child(text(r.grade.black_summary(),AMBER))
                .when_some(r.grade.next_refused(follow), |el,next|el.child(
                    text(format!("{} refused at dispatch ›",r.grade.refused.as_ref().unwrap().len()),BLUE)
                    .id("next-refusal").cursor_pointer().bg(rgb(PANEL)).px_2()
                    .hover(|el|el.bg(rgb(0x25435b)))
                    .on_click(cx.listener(move|v,_,_,cx|{
                        v.anchor=5;
                        v.slot=next+v.report.delay(5);
                        cx.notify();
                    })))) ))
            .child(detail)
            .child(row().flex_wrap().child(match warning {
                Some(message) => text(message,AMBER),
                None => text(format!("JPEG: {} / {} complete",r.desk.complete_sets,r.frames),0xf2f6fa),
            })
                .children(self.proof_button(cx))
                .when_some(r.desk.slice_rechecks.filter(|n|*n>0), |el,n|el.child(text(format!("{}: {}/{n}",if small {"Rechecks"}else{"Proxy rechecks passed"},r.desk.slice_recovered.unwrap()),BLUE)))
                .child(text(if small && p.late+p.skipped==0 {
                    if black>0 {format!("MXL: {} incl. {black} black",p.read_back)}else{format!("MXL: {} on time",p.read_back)}
                }else{
                    format!("MXL transport: {} read back   ·   {} skipped   ·   {} late",p.read_back,p.skipped,p.late)
                },if p.late+p.skipped>0{AMBER}else{MUTED})))
            .when(!self.axis.pages.is_empty(),|el|el.child(self.overview(cx)))
            .child(row().flex_wrap().child(text(selected,BLUE))
                .when(self.sharing(),|el|el.child(self.shared_turn(cx)))
                .when(!self.sharing(),|el|el.when(!r.release,|el|el.child(format!("Grain {source}"))).child(text(cut,BLUE)))
                .when_some(counterpart, |el,(next,lane)|el.child(text(if lane==5 {"O  Output ›"}else{"O  Grade ›"},BLUE)
                    .id("same-picture").cursor_pointer().bg(rgb(PANEL)).px_2()
                    .hover(|el|el.bg(rgb(0x25435b))).on_click(cx.listener(move|v,_,_,cx|{
                        if v.report.counterpart(v.slot,v.anchor)==Some((next,lane)) {
                            v.slot=next;v.anchor=lane;cx.notify();
                        }
                    }))))
                .child(text(axis,BLUE).id("clock-axis").cursor_pointer().bg(rgb(PANEL)).px_2()
                .hover(|el|el.bg(rgb(0x25435b))).on_click(cx.listener(|v,_,_,cx|v.toggle(cx)))));
        for lane in 0..lanes {
            body = body.child(self.strip(lane, plot_height, cx));
        }
        let legend = text(
            r.grade.look_legend(),
            if r.grade.first_look_fault().is_some() {
                AMBER
            } else {
                MUTED
            },
        )
        .id("look-legend")
        .when_some(r.grade.decision_tip(), |el, tip| {
            el.tooltip(move |_, cx| cx.new(|_| super::TimelineTip(tip.clone())).into())
        });
        div().id("combined").size_full().overflow_y_scroll().bg(rgb(0x0e1722)).text_sm().text_color(rgb(0xf2f6fa))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move|v,e:&gpui::KeyDownEvent,_,cx|{
                if e.keystroke.key=="tab" && !e.is_held && e.keystroke.modifiers==Default::default(){v.same_turn(cx);return;}
                if e.keystroke.key=="t" && !e.is_held {v.toggle(cx);return;}
                if e.keystroke.key=="l" && !e.is_held {v.cycle_link(cx);return;}
                if e.keystroke.key=="y" && !e.is_held {v.cycle_traffic(cx);return;}
                if e.keystroke.key=="b" && !e.is_held && e.keystroke.modifiers==Default::default() {v.toggle_joint(cx);return;}
                if e.keystroke.key=="k" && !e.is_held {v.jump_link(cx);return;}
                if e.keystroke.key=="f" && !e.is_held {v.jump_overlap(cx);return;}
                if e.keystroke.key=="r" && !e.is_held && e.keystroke.modifiers==Default::default() {v.rehearse(cx);return;}
                if e.keystroke.key=="h" && !e.is_held && e.keystroke.modifiers==Default::default() {v.trace_hq(cx);return;}
                if e.keystroke.key=="i" && !e.is_held && e.keystroke.modifiers==Default::default() {v.jump_insert(cx);return;}
                if e.keystroke.key=="v" && !e.is_held && e.keystroke.modifiers==Default::default() {v.next_look(cx);return;}
                if e.keystroke.key=="space" && !e.is_held && e.keystroke.modifiers==Default::default() {v.open_return(cx);return;}
                if e.keystroke.key=="p" && !e.is_held && e.keystroke.modifiers==Default::default() {v.open_proof(cx);return;}
                if matches!(e.keystroke.key.as_str(),"o"|"j") && e.is_held {return;}
                if e.keystroke.key=="o" && v.input_origin().is_some(){return;}
                if matches!(e.keystroke.key.as_str(),"c"|"g") && !e.is_held {
                    v.jump_output(e.keystroke.key=="c",cx);return;
                }
                if let Some((slot,lane))=v.axis.navigate(&v.report,v.slot,v.anchor,&e.keystroke.key){
                    v.slot=slot;v.anchor=lane;cx.notify();
                }
            }))
            .child(body.child(row().flex_wrap().child(legend).children(self.same_turn_button(cx)).children(self.look_control(cx)).children(self.cut_action(follow,cx)))
                .child(row().flex_wrap().child(text(if r.clean {"← → inspect   ·   ↑ ↓ lane   ·   W lane peak   ·   M least spare time   ·   PgUp / PgDn"} else {"← → inspect   ·   ↑ ↓ lane   ·   W peak   ·   N next lane fault run   ·   M next fault"},BLUE))
                    .child(format!("{}–{}",start,(start+PAGE).min(n)-1)))).into_any_element()
    }
}

pub(super) fn load(path: &Path) -> Result<Report> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(REPORT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= REPORT_LIMIT, "Window report exceeds 4 MiB");
    let report: Report = serde_json::from_slice(&bytes)?;
    report.validate()?;
    Ok(report)
}

pub(super) fn open(path: &Path, bank: Option<super::sample::Bank>) -> Result<()> {
    let mut report = load(path)?;
    if let Some(bank) = &bank {
        report.check_bank(bank)?;
    }
    let output = report
        .grade
        .programme
        .continuity(|i| report.angle_change(i));
    let axis = Axis::new(&report);
    let (slot, anchor) = if output.longest > 0 {
        (
            output.missed_cuts.first().copied().unwrap_or(output.start),
            5,
        )
    } else {
        let slot = axis
            .incidents
            .iter()
            .filter_map(|events| events.runs.first().map(|r| r.start))
            .min()
            .unwrap_or(axis.closest);
        (slot, report.anchor(slot))
    };
    report.release = true;
    let other_axis = Axis::new(&report);
    report.release = false;
    Application::new().run(move |cx| {
        let bounds = Bounds::centered(None, size(px(900.), px(640.)), cx);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit()
            }
        })
        .detach();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                cx.new(|_| View {
                    scan: Default::default(),
                    joint: false,
                    showing_proof: false,
                    compare_angle: None,
                    showing_return: false,
                    trace: None,
                    bank,
                    failed_open: false,
                    miss_index: 0,
                    rate: 2,
                    traffic: 0,
                    axis,
                    other_axis,
                    anchor,
                    output,
                    report,
                    focus,
                    slot,
                })
            },
        )
        .expect("open eight-camera report");
        cx.activate(true);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_lab_uses_exact_outgoing_and_incoming_masks_and_preserves_the_probe_origin() {
        let mut r = fixture();
        assert!(r.rehearsal(13).is_err());
        r.first_grain = Some(1000);
        r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
        // At source 88 the rotation changes from G to B. A missing
        // C or an absent JPEG must not remove either production Grain.
        r.missing_masks = vec![(87, 64), (88, 2), (89, 4)];
        r.desk.missing_masks = vec![(85, 4), (89, 66)];
        r.grade.programme.black_staged = vec![87, 88];
        let setup = r.rehearsal(88).unwrap();
        assert_eq!(setup.inspect, Some(88));
        let probe = setup.probe.unwrap();
        assert_eq!(probe.first_grain, 1000);
        assert_eq!(probe.proxy_misses, 1);
        assert!(probe.label(88).contains("A: camera G · B: camera B"));
        let trace = setup.trace.as_deref().unwrap();
        assert_eq!(
            &trace[87..90],
            &[[None, Some(2)], [Some(2), None], [Some(2), Some(2)]]
        );
        let model = setup.draft.run_with(Some(trace)).unwrap();
        assert_eq!(model.misses, 2);
        // It is impossible to import a successful cut at a missing
        // incoming HQ Grain, even from an edited portable test.
        let mut altered = serde_json::to_value(probe).unwrap();
        altered["rotation"]["timely"] = true.into();
        let changed: crate::pipeline::preflight::ProbeWindow =
            serde_json::from_value(altered).unwrap();
        assert!(changed.validate(Some(trace)).is_err());
        assert!(r.rehearsal(89).is_err());
        assert!(r.rehearsal(188).is_err());
        r.capture_finish_us.samples[0] = PERIOD;
        assert!(r.rehearsal(88).is_err());
    }

    #[test]
    fn capture_attempts_can_finish_before_a_late_turn() {
        let mut r = fixture();
        assert!(r.ingest_detail(13).is_none());
        r.ingest_finish_us = Some(vec![1800; r.frames]);
        r.validate().unwrap();
        r.ingest_finish_us.as_mut().unwrap()[13] = 2001;
        assert!(r.validate().is_err());
        r.capture_finish_us.samples[13] = PERIOD + 1;
        assert!(r.ingest_detail(13).unwrap().contains("8 HQ on time"));
        assert!(r.point(3, 13).unwrap().fault());
        r.ingest_finish_us.as_mut().unwrap()[13] = PERIOD;
        assert!(r.ingest_detail(13).unwrap().contains("HQ late"));
        r.missing_masks.push((13, 1));
        assert!(r.ingest_detail(13).unwrap().contains("incomplete"));
    }

    pub(super) fn fixture() -> Report {
        let timing = || Timing {
            capture_first: false,
            slowest_shards: None,
            samples: vec![2000; 200],
            late: vec![],
        };
        Report {
            release: false,
            schema: "replay-window-1".into(),
            synthetic: true,
            shared_source: true,
            clip_frames: 8,
            frames: 200,
            shards: 4,
            proxy_shards: None,
            hq_cpus: None,
            proxy_cpus: None,
            mxl_lag: 1,
            mxl_history: None,
            first_grain: None,
            setup_us: None,
            hq_offset: 0,
            cut_slip_us: 0,
            cut_checks: vec![],
            hq_phase_us: 4000,
            hq_spread_us: 0,
            hq_distribution: None,
            capture_phase_us: None,
            delayed_reads: 376,
            partner_views: None,
            read_cycle: None,
            verified_read_bytes: None,
            held_camera_mask: None,
            retrospective_mark: None,
            mark_audit: None,
            omit_hq: None,
            replay_start: None,
            replay_source: None,
            verified_tail_slots: None,
            verified_resident_slots: None,
            retained_extra_ticks: 0,
            slots_per_input: None,
            read_drain_us: vec![],
            missing_masks: vec![],
            proxy_finish_us: timing(),
            proxy_drops: vec![],
            proxy_slip: None,
            latest_proxy: false,
            publisher_finish_us: timing(),
            capture_finish_us: timing(),
            ingest_finish_us: None,
            desk: Desk {
                delayed_proxy: None,
                with_return: None,
                slice_rechecks: None,
                slice_recovered: None,
                miss_checks: None,
                slowest_batches: None,
                payload_model: None,
                phase_us: 2000,
                wait_until_us: 12000,
                finish_us: timing(),
                missing_masks: vec![],
                complete_sets: 200,
            },
            grade: Grade {
                revision: None,
                look: None,
                process_list: None,
                camera_cycle: None,
                replay_cut: None,
                second_cut: None,
                replay_len: None,
                replay_repeats: None,
                slow_section: None,
                replay_work: None,
                shared_grades: None,
                cached_grades: None,
                repeat_copy_cpu_us: None,
                recut: None,
                verified_by_camera: None,
                slowest_jobs: None,
                loan: false,
                loaned: 0,
                immutable: None,
                early_loans: None,
                reclaimed: None,
                input_slots: 12,
                verified: 188,
                workers: 6,
                worker_cpus: None,
                nice_increment: 0,
                quiet_us: 0,
                reserve_us: 0,
                declined: vec![],
                declined_at_us: None,
                refused: None,
                budget_us: 240000,
                missing: vec![],
                late: vec![],
                finish_us: Grades {
                    samples: vec![Some(98000); 188],
                },
                programme: Programme {
                    monitor: None,
                    proof: None,
                    flow: None,
                    phase_us: 0,
                    cut_slip_us: 0,
                    turn_us: None,
                    early_copy_us: None,
                    slot_busy: None,
                    first: 1026,
                    offset_us: vec![Some(2000); 188],
                    black_staged: vec![],
                    read_back: 188,
                    skipped: 0,
                    late: 0,
                    clean: true,
                },
            },
            clean: true,
        }
    }

    #[test]
    fn cut_slip_navigation_keeps_the_source_and_never_moves_the_receivers() {
        let mut r = fixture();
        r.cut_slip_us = 30000;
        assert!(r.validate().is_err());
        r.shared_source = false;
        r.hq_offset = 100;
        r.mxl_lag = 102;
        r.first_grain = Some(899);
        assert!(r.validate().is_err());
        r.clean = false;
        r.publisher_finish_us.late = r.cuts().collect();
        r.cut_checks = r
            .cuts()
            .map(|source| CutCheck {
                source,
                camera: pair(source),
                publish_us: [34000, 35000],
                capture_us: [500, 1500],
            })
            .collect();
        for &i in &r.publisher_finish_us.late {
            r.publisher_finish_us.samples[i] = 35000;
        }
        r.validate().unwrap();
        r.release = true;
        let axis = Axis::new(&r);
        assert_eq!(axis.navigate(&r, 0, 0, "j"), Some((113, 2)));
        assert_eq!(axis.navigate(&r, 140, 5, "j"), Some((138, 2)));
        assert_eq!(axis.navigate(&r, 288, 2, "j"), Some((113, 2)));
        assert_eq!(r.counterpart(113, 2), Some((140, 5)));
        assert!(r.slip_label(13, 0).contains("7/7 cuts on time"));
        assert_eq!(r.cuts().last(), Some(163));
        assert!(r.cut_checks[0].detail(20000).contains("before publish"));
        assert!(r.cut_checks[0].detail(40000).contains("after publish"));
        r.cut_checks[0].publish_us = [43000, 44000];
        r.publisher_finish_us.samples[13] = 44000;
        assert!(r.validate().is_err());
        r.cut_checks[0].publish_us = [34000, 35000];
        r.validate().unwrap();
        r.cut_checks[0].camera = 3;
        assert!(r.validate().is_err());
        r.cut_checks[0].camera = 2;
        r.cut_checks[0].publish_us[0] = 33999;
        assert!(r.validate().is_err());
    }

    #[test]
    fn delayed_hq_keeps_original_source_across_publish_capture_grade_and_output() {
        let mut r = fixture();
        r.hq_offset = 100;
        r.mxl_lag = 101;
        assert!(r.validate().is_err());
        r.shared_source = false;
        r.first_grain = Some(1000);
        assert!(r.validate().is_err());
        r.first_grain = Some(900);
        r.validate().unwrap();
        r.proxy_shards = Some(8);
        r.proxy_cpus = Some(vec![0, 1, 2, 3]);
        assert!(r.validate().is_err());
        r.proxy_cpus = Some((0..8).collect());
        r.validate().unwrap();
        r.proxy_cpus = None;
        r.proxy_shards = Some(2);
        assert!(r.validate().is_err());
        r.proxy_shards = None;
        r.publisher_finish_us.samples[50] = 15000;
        assert_eq!(r.change_axis(50, 2), (150, 2));
        assert!(r.point(2, 99).is_none());
        assert_eq!(r.unscheduled(2, 99), "Starts in 0.02 s");
        assert_eq!(r.unscheduled(3, 301), "Ended at turn 300");
        assert_eq!(r.unscheduled(4, 301), "Ended at turn 300");
        assert_eq!(Axis::new(&r).peaks[2], Some((150, 15000)));
        assert_eq!(r.counterpart(150, 2), Some((176, 5)));
        assert_eq!(r.overlap(), 126..200);
        assert_eq!(
            r.overlap().collect::<Vec<_>>(),
            (0..r.width())
                .filter(|&i| (0..6).all(|l| r.point(l, i).is_some()))
                .collect::<Vec<_>>()
        );
        for (lane, turn) in [(0, 50), (1, 50), (2, 150), (3, 151), (4, 163), (5, 176)] {
            assert_eq!(r.change_axis(turn, lane), (50, lane));
            assert_eq!(r.change_axis(50, lane), (turn, lane));
        }
        for i in 0..r.width() {
            assert!(r.point(r.anchor(i), i).is_some());
        }
        r.mxl_lag = 100;
        assert!(r.validate().is_err());
        r.hq_offset = u64::MAX;
        assert!(r.validate().is_err());
    }

    #[test]
    fn simultaneous_faults_count_once_excluding_lead_in_and_tail() {
        let mut r = fixture();
        r.hq_offset = 100;
        r.mxl_lag = 101;
        r.release = true;
        r.proxy_finish_us.samples[125] = 20000;
        r.proxy_finish_us.samples[126] = 20000;
        r.publisher_finish_us.samples[26] = 20000;
        r.publisher_finish_us.samples[99] = 20000;
        r.publisher_finish_us.samples[100] = 20000;
        r.proxy_finish_us.samples[127] = 19_000;
        r.publisher_finish_us.samples[27] = 19_500;
        r.publisher_finish_us.samples[28] = 15_000;
        let overlap = Axis::new(&r).overlap;
        assert_eq!(overlap.faults, 2);
        assert_eq!(overlap.tight, 1);
        assert_eq!(overlap.closest, Some((500, 127)));
    }

    #[test]
    fn inspection_tracks_the_chosen_camera_stage_until_it_is_unscheduled() {
        let mut r = fixture();
        r.capture_finish_us.samples[51] = 21000;
        r.release = true;
        let axis = Axis::new(&r);
        assert_eq!(r.point(3, 52).unwrap().label(), "21.000 ms · 1.000 ms over");
        assert_eq!(axis.navigate(&r, 50, 2, "down"), Some((50, 3)));
        assert_eq!(axis.navigate(&r, 50, 3, "w"), Some((52, 3)));
        assert_eq!(axis.navigate(&r, 52, 3, "left"), Some((51, 3)));
        assert_eq!(axis.navigate(&r, 51, 3, "home"), Some((0, r.anchor(0))));
        let last = r.width() - 1;
        assert_eq!(axis.navigate(&r, 51, 3, "end"), Some((last, 5)));
        assert_eq!(axis.navigate(&r, last, 5, "up"), None);
    }

    #[test]
    fn transfer_breakdown_requires_same_peak_and_valid_shard() {
        let mut r = fixture();
        let t = &mut r.capture_finish_us;
        t.samples[51] = 19_999;
        t.slowest_shards = Some(
            std::iter::once(51)
                .chain(0..31)
                .map(|i| Transfer {
                    read_start_us: if i == 51 {
                        [Some(1000), Some(12000)]
                    } else {
                        [None, None]
                    },
                    source: i,
                    first_camera: 4,
                    start_us: 500,
                    through_us: vec![1500, t.samples[i]],
                    step_cpu_us: None,
                    step_runqueue_us: None,
                    step_faults: None,
                })
                .collect(),
        );
        t.check_transfers(2, Some(&[])).unwrap();
        assert!(t.check_transfers(2, Some(&[(39, 16)])).is_err());
        assert!(t.check_transfers(2, None).is_err());
        assert!(t.detail(51, "Capture").unwrap().contains("read 7.999 ms"));
        assert!(t.detail(51, "Capture").unwrap().contains("F 18.499 ms"));
        assert!(t.detail(32, "Capture").is_none());
        t.slowest_shards.as_mut().unwrap()[0].step_cpu_us = Some(vec![900, 8100]);
        t.slowest_shards.as_mut().unwrap()[0].step_faults = Some(vec![None]);
        assert!(t.check_transfers(2, Some(&[])).is_err());
        t.slowest_shards.as_mut().unwrap()[0].step_faults = Some(vec![None, Some([52, 3])]);
        assert!(
            t.detail(51, "Capture")
                .unwrap()
                .contains("52 minor / 3 major")
        );
        t.slowest_shards.as_mut().unwrap()[0].step_faults = Some(vec![Some([52, 3]), None]);
        assert!(!t.detail(51, "Capture").unwrap().contains("page faults"));
        t.slowest_shards.as_mut().unwrap()[0].step_faults = None;
        t.check_transfers(2, Some(&[])).unwrap();
        assert!(t.detail(51, "Capture").unwrap().contains("8.100 ms CPU"));
        t.slowest_shards.as_mut().unwrap()[0].step_runqueue_us = Some(vec![None, Some(9900)]);
        t.check_transfers(2, Some(&[])).unwrap();
        assert!(
            t.detail(51, "Capture")
                .unwrap()
                .contains("Run queue 9.900 ms")
        );
        t.slowest_shards.as_mut().unwrap()[0].step_runqueue_us = Some(vec![Some(300), None]);
        assert!(t.check_transfers(2, Some(&[])).is_err());
        t.slowest_shards.as_mut().unwrap()[0].step_runqueue_us = None;
        t.slowest_shards.as_mut().unwrap()[0].step_cpu_us = Some(vec![1100, 8100]);
        assert!(t.check_transfers(2, Some(&[])).is_err());
        let peak = &mut t.slowest_shards.as_mut().unwrap()[0];
        peak.step_cpu_us = None;
        peak.through_us[1] -= 1;
        assert!(t.check_transfers(2, Some(&[])).is_err());
        let peak = &mut t.slowest_shards.as_mut().unwrap()[0];
        peak.through_us[1] += 1;
        peak.first_camera = 5;
        assert!(t.check_transfers(2, Some(&[])).is_err());
    }

    #[test]
    fn capture_first_times_both_ingests_before_either_partner_read() {
        let mut r = fixture();
        let n = r.frames;
        r.ingest_finish_us = Some(vec![1800; n]);
        let t = &mut r.capture_finish_us;
        t.capture_first = true;
        t.samples.fill(3000);
        t.samples[51] = 19000;
        t.slowest_shards = Some(
            t.slowest()
                .into_iter()
                .map(|i| Transfer {
                    source: i,
                    first_camera: 4,
                    start_us: 500,
                    through_us: vec![1200, 1800, 2500, t.samples[i]],
                    read_start_us: if i == 51 {
                        [Some(1850), Some(2600)]
                    } else {
                        [None, None]
                    },
                    step_cpu_us: Some(vec![400, 400, 200, 200]),
                    step_runqueue_us: None,
                    step_faults: Some(vec![None, None, Some([10, 0]), Some([0, 0])]),
                })
                .collect(),
        );
        t.check_transfers(2, Some(&[])).unwrap();
        assert!(t.check_transfers(4, Some(&[])).is_err());
        assert!(t.check_transfers(2, None).is_err());
        let detail = t.detail(51, "Capture").unwrap();
        assert!(detail.contains("No page faults"));
        assert!(detail.contains("dispatch F 16.500 ms") && detail.contains("read 16.400 ms"));
        t.slowest_shards.as_mut().unwrap()[0].read_start_us[0] = Some(1000);
        assert!(t.check_transfers(2, Some(&[])).is_err());
        t.slowest_shards.as_mut().unwrap()[0].read_start_us[0] = Some(1850);
        assert!(r.valid_capture_order());
        r.ingest_finish_us.as_mut().unwrap()[51] = 1799;
        assert!(!r.valid_capture_order());
    }

    #[test]
    fn longer_private_lead_moves_only_programme_and_retains_last_grain() {
        let mut r = fixture();
        r.grade.input_slots = 50;
        assert!(r.validate().is_err());
        r.grade.budget_us = 1_000_000;
        r.grade.programme.first = 1064;
        r.grade.finish_us.samples[187] = Some(999_999);
        r.validate().unwrap();
        assert_eq!(r.change_axis(187, 5), (251, 5));
        assert_eq!(r.width(), 252);
        assert_eq!(r.delay(4), 13);
        assert_eq!(r.point(4, 200).unwrap().budget, 1_000_000);
        assert_eq!(r.change_axis(251, 5), (187, 5));
        r.grade.input_slots = 51;
        r.grade.budget_us = 1_020_000;
        assert!(r.validate().is_err());
    }

    #[test]
    fn jpeg_breakdown_must_match_actual_shard_width_and_ranked_local_completion() {
        let mut r = fixture();
        r.desk.phase_us = 100;
        r.desk.finish_us.samples[90] = 17_000;
        r.desk.slowest_batches = Some(
            r.desk
                .finish_us
                .slowest()
                .into_iter()
                .map(|i| {
                    (
                        i,
                        Batch {
                            sample_runqueue_us: Some(20),
                            encode_runqueue_us: Some(300),
                            first: 4,
                            check_us: 100,
                            encode_us: 200,
                            encode_cpu_us: 100,
                        },
                    )
                })
                .collect(),
        );
        assert!(r.desk.valid_batches(2));
        let line = r.desk.batch_detail(90, 2).unwrap();
        assert!(line.contains("E–F") && line.contains("Encode 16.800"));
        assert!(line.contains("0.020 queued") && line.contains("0.300 queued"));
        r.desk.missing_masks = vec![(90, 16)];
        assert!(r.desk.batch_detail(90, 2).unwrap().contains("Encode 1/2:"));
        r.desk.missing_masks = vec![(90, 48)];
        let empty = r.desk.batch_detail(90, 2).unwrap();
        assert!(empty.contains("No image to encode") && !empty.contains("16.800"));
        r.desk.missing_masks.clear();
        r.desk.slowest_batches.as_mut().unwrap()[0]
            .1
            .encode_runqueue_us = Some(16_800);
        assert!(!r.desk.valid_batches(2));
        r.desk.slowest_batches.as_mut().unwrap()[0]
            .1
            .encode_runqueue_us = None;
        let rows = r.desk.slowest_batches.as_mut().unwrap();
        rows[0].1.first = 5;
        assert!(!r.desk.valid_batches(2));
        assert!(r.desk.valid_batches(1));
        r.desk.slowest_batches.as_mut().unwrap().swap(1, 2);
        assert!(!r.desk.valid_batches(1));
        let rows = r.desk.slowest_batches.as_mut().unwrap();
        rows.swap(1, 2);
        rows[0].1.encode_cpu_us = 17_000;
        assert!(!r.desk.valid_batches(1));
    }

    #[test]
    fn sample_wait_limit_is_distinct_from_the_delivery_deadline() {
        let mut desk = fixture().desk;
        desk.phase_us = 2000;
        desk.wait_until_us = 14000;
        assert_eq!(desk.sample_window(2100), "11.90 ms to wait limit");
        assert_eq!(desk.sample_window(14000), "At wait limit");
        assert_eq!(
            desk.sample_window(16864),
            "Read started 2.86 ms past wait limit"
        );
        desk.wait_until_us = desk.phase_us;
        assert_eq!(desk.sample_window(16864), "Single check");
    }

    #[test]
    fn failed_proxy_checks_match_camera_order_and_their_own_lane_clocks() {
        let mut r = fixture();
        r.clean = false;
        r.desk.missing_masks = vec![(25, 0b10000100)];
        r.desk.complete_sets -= 1;
        let miss = |camera| ProxyMiss {
            sampler: None,
            status: None,
            source: 25,
            camera,
            render_start_us: Some(100),
            render_cpu_us: Some(1710),
            render_wait_us: Some(40),
            publish_start_us: Some(1850),
            published_us: Some(1900),
            check_us: 1500,
            miss_us: 1800,
        };
        r.desk.miss_checks = Some(vec![miss(2), miss(7)]);
        r.validate().unwrap();
        r.desk.phase_us = 1000;
        r.desk.slowest_batches = Some(
            (0..32)
                .map(|i| {
                    (
                        i,
                        Batch {
                            sample_runqueue_us: None,
                            encode_runqueue_us: None,
                            first: 2,
                            check_us: 1500,
                            encode_us: 1800,
                            encode_cpu_us: 100,
                        },
                    )
                })
                .collect(),
        );
        r.validate().unwrap();
        // The same shard cannot start encoding before its failed read
        // returns. Another group's interval is independent.
        r.desk.slowest_batches.as_mut().unwrap()[25].1.encode_us = 1799;
        assert!(r.validate().is_err());
        r.desk.slowest_batches.as_mut().unwrap()[25].1.first = 4;
        r.validate().unwrap();
        r.desk.miss_checks.as_mut().unwrap()[0].render_wait_us = Some(50);
        assert!(r.validate().is_err());
        r.desk.miss_checks.as_mut().unwrap()[0].render_wait_us = None;
        r.desk.miss_checks.as_mut().unwrap()[0].render_cpu_us = Some(2000);
        assert!(r.validate().is_err());
        r.desk.miss_checks.as_mut().unwrap()[0].render_cpu_us = None;
        r.validate().unwrap();
        r.desk.miss_checks.as_mut().unwrap().swap(0, 1);
        assert!(r.validate().is_err());
        let rows = r.desk.miss_checks.as_mut().unwrap();
        rows.swap(0, 1);
        rows[1].published_us = Some(2001);
        assert!(r.validate().is_err());
        r.desk.miss_checks = None;
        r.validate().unwrap();
    }

    #[test]
    fn surviving_history_is_checked_per_cell_even_when_one_camera_has_gaps() {
        let mut r = fixture();
        r.clean = false;
        r.missing_masks = vec![(183, 0x02), (184, 0x02), (199, 3)];
        r.verified_tail_slots = Some(125);
        r.validate().unwrap();
        r.slots_per_input = Some(16);
        r.verified_resident_slots = Some([15, 14, 16, 16, 16, 16, 16, 16]);
        r.validate().unwrap();
        r.ingest_finish_us = Some(vec![1000; 200]);
        assert!(
            r.ingest_detail(199)
                .unwrap()
                .contains("125/128 slots verified")
        );
        assert!(!r.ingest_detail(198).unwrap().contains("Final RAM"));
        r.ingest_finish_us = None;
        r.validate().unwrap();
        r.verified_resident_slots.as_mut().unwrap().swap(0, 1);
        assert!(r.validate().is_err());
        r.verified_resident_slots = None;
        r.verified_tail_slots = Some(124);
        assert!(r.validate().is_err());
        r.verified_tail_slots = Some(128);
        assert!(r.validate().is_err());
    }

    #[test]
    fn indexed_inventory_reuses_a_failed_slot_before_evicting_again() {
        let mut r = fixture();
        r.slots_per_input = Some(16);
        r.held_camera_mask = Some(0);
        r.missing_masks = (0..200)
            .map(|i| {
                (
                    i,
                    if i < 195 {
                        4
                    } else if i == 199 {
                        3
                    } else {
                        1
                    },
                )
            })
            .collect();
        r.verified_tail_slots = Some(0);
        r.verified_resident_slots = Some([15, 15, 5, 16, 16, 16, 16, 16]);
        assert!(r.valid_resident_slots());
        r.verified_resident_slots.as_mut().unwrap()[0] = 11;
        assert!(!r.valid_resident_slots());
        r.verified_resident_slots.as_mut().unwrap()[0] = 16;
        assert!(!r.valid_resident_slots());
    }

    #[test]
    fn long_index_keeps_grade_and_output_tail_distinct_in_release_time() {
        for n in [5 * MINUTE, MAX_FRAMES] {
            check_long_index(n);
        }
    }

    fn check_long_index(n: usize) {
        let mut r = fixture();
        r.frames = n;
        r.delayed_reads = 2 * (n - READ);
        r.desk.complete_sets = n - 1;
        r.desk.missing_masks.push((301, 0x10));
        for lane in [
            &mut r.desk.finish_us,
            &mut r.proxy_finish_us,
            &mut r.publisher_finish_us,
            &mut r.capture_finish_us,
        ] {
            lane.samples.resize(n, 2000);
        }
        r.capture_finish_us.samples[41] = 19_999;
        r.grade.verified = n - READ;
        r.grade.finish_us.samples.resize(n - READ, Some(120_000));
        r.grade.programme.offset_us.resize(n - READ, Some(1000));
        r.grade.programme.read_back = n - READ;
        let last = n - READ - 1;
        r.grade.finish_us.samples[last] = Some(240_001);
        r.grade.late.push(last);
        r.grade.programme.black_staged.push(last);
        r.grade.programme.clean = false;
        r.clean = false;
        r.validate().unwrap();
        let pages = Axis::new(&r).pages;
        assert_eq!(pages.len(), 100);
        assert_eq!(pages[0].jump, 41);
        assert_eq!(pages[301 / r.overview_span()].jump, 301);
        assert_eq!(pages[99].jump, last);
        assert_eq!(pages.iter().map(|p| p.affected).sum::<usize>(), 2);
        r.release = true;
        let pages = Axis::new(&r).pages;
        assert_eq!(pages.len(), 101);
        assert_eq!(pages[0].jump, 42);
        assert_eq!(pages[100].affected, 2);
        assert_eq!(pages[100].jump, n);
        assert_eq!(r.next(n + 1), Some(n + 13));
        let axis = Axis::new(&r);
        assert_eq!(axis.next(&r, 301), n);
        assert_eq!(axis.next(&r, n), n + 13);
        assert_eq!(axis.next(&r, n + 13), 301);
        assert_eq!(r.counterpart(n, 4), Some((n + 13, 5)));
        assert_eq!(r.counterpart(n + 13, 5), Some((n, 4)));
        assert_eq!(r.counterpart(n - 1, 1), None);
    }

    #[test]
    fn slow_grade_evidence_requires_the_same_source_and_ordered_offsets() {
        let mut r = fixture();
        r.grade.slowest_jobs = Some(
            (0..32)
                .map(|source| GradeJob {
                    alternate: None,
                    camera: None,
                    source,
                    worker: 3,
                    submitted_us: 8000,
                    started_us: 18000,
                    rendered_us: 97000,
                    finish_us: 98000,
                    render_cpu_us: 64000,
                    sleep_us: 0,
                })
                .collect(),
        );
        r.validate().unwrap();
        let jobs = r.grade.slowest_jobs.as_mut().unwrap();
        assert!(jobs[0].detail().contains("Queue 10.00 · Render 79.00"));
        jobs.swap(0, 1);
        assert!(!r.grade.valid_jobs());
        let jobs = r.grade.slowest_jobs.as_mut().unwrap();
        jobs.swap(0, 1);
        jobs[0].started_us = 7900;
        assert!(!r.grade.valid_jobs());
        let job = &mut r.grade.slowest_jobs.as_mut().unwrap()[0];
        job.started_us = 18000;
        job.render_cpu_us = 80000;
        assert!(!r.grade.valid_jobs());
        r.grade.slowest_jobs = None;
        r.validate().unwrap();
    }

    #[test]
    fn report_rejects_impossible_worker_priority_or_wait_window() {
        let mut r = fixture();
        r.grade.nice_increment = 19;
        r.desk.wait_until_us = r.desk.phase_us;
        r.validate().unwrap();
        r.grade.nice_increment = 20;
        assert!(r.validate().is_err());
        r.grade.nice_increment = 0;
        r.desk.wait_until_us -= 1;
        assert!(r.validate().is_err());
        r.desk.wait_until_us = PERIOD;
        assert!(r.validate().is_err());
    }

    #[test]
    fn release_clock_groups_concurrent_faults_and_keeps_the_output_tail() {
        let mut r = fixture();
        r.desk.missing_masks.push((151, 2));
        r.capture_finish_us.samples[150] = 21_000;
        assert_eq!(r.next(0), Some(150));
        assert_eq!(r.change_axis(150, 3), (151, 3));
        assert_eq!(r.next(0), Some(151));
        assert_eq!(r.next(152), Some(151));
        assert_eq!(Axis::new(&r).peaks[3], Some((151, 21_000)));
        assert!(r.point(1, 151).unwrap().fault());
        assert_eq!(r.width(), 214);
        assert!(r.point(4, 12).is_none());
        assert!(r.point(4, 13).is_some());
        assert!(r.point(5, 25).is_none());
        assert!(r.point(5, 26).is_some());
        assert!(r.point(0, 213).is_none());
        assert_eq!(r.anchor(213), 5);
        assert_eq!(r.change_axis(213, 5), (187, 5));
        assert_eq!(r.change_axis(187, 5), (213, 5));
        assert_eq!(r.change_axis(151, 3), (150, 3));
    }

    #[test]
    fn overlapping_faults_count_once_and_first_longest_run_wins() {
        let mut r = fixture();
        let p = &mut r.grade.programme;
        p.black_staged = vec![12, 13, 38, 39, 40];
        p.offset_us[13] = None;
        p.offset_us[14] = Some(PERIOD);
        let c = p.continuity(is_cut);
        assert_eq!(
            (c.timely, &c.missed_cuts[..], c.start, c.longest),
            (182, &[13, 38][..], 12, 3)
        );
        assert_eq!(r.next_cut(&c.missed_cuts, 13, 5), Some(38));
        assert_eq!(r.next_cut(&c.missed_cuts, 38, 5), Some(13));
        assert!(r.output_fault(13).unwrap().contains("Skipped"));
        r.grade.finish_us.samples[38] = Some(253820);
        let label = r.output_fault(38).unwrap();
        assert!(label.contains("Cut C → E") && label.contains("13.820 ms over budget"));
        assert!(!label.contains("Deadline passed"));
        r.release = true;
        assert_eq!(r.next_cut(&c.missed_cuts, 0, 0), Some(39));
        assert_eq!(r.next_cut(&c.missed_cuts, 39, 5), Some(64));
        // Same source 13 on the grade and proxy lanes. The first
        // missed return is still ahead on the wall clock, but not in source time.
        assert_eq!(r.next_cut(&c.missed_cuts, 13 + r.delay(4), 4), Some(64));
        assert_eq!(r.next_cut(&c.missed_cuts, 13, 0), Some(64));
        assert_eq!(r.output_fault(64), Some(label));
        r.grade.slowest_jobs = Some(vec![GradeJob {
            alternate: None,
            camera: None,
            source: 38,
            worker: 0,
            submitted_us: 8000,
            started_us: 240000,
            rendered_us: 252000,
            finish_us: 253820,
            render_cpu_us: 10000,
            sleep_us: 0,
        }]);
        assert!(
            r.output_fault(64)
                .unwrap()
                .ends_with("Deadline passed in queue")
        );
        r.grade.slowest_jobs.as_mut().unwrap()[0].started_us = 239999;
        assert!(
            r.output_fault(64)
                .unwrap()
                .ends_with("Deadline passed during render")
        );
    }

    #[test]
    fn rejected_work_cannot_be_counted_as_verified_or_hide_an_input_gap() {
        let mut r = fixture();
        r.grade.reserve_us = 80000;
        r.grade.declined.push(0);
        assert!(r.validate().is_err());
        r.grade.missing.push(0);
        r.grade.finish_us.samples[0] = None;
        r.grade.verified -= 1;
        r.grade.programme.black_staged.push(0);
        r.grade.programme.clean = false;
        r.clean = false;
        r.validate().unwrap();
        assert!(r.point(4, 0).unwrap().declined);
        let cutoff = r.grade.budget_us - r.grade.reserve_us;
        r.grade.declined_at_us = Some(vec![cutoff - 1]);
        assert!(r.validate().is_err());
        r.grade.declined_at_us = Some(vec![cutoff]);
        r.validate().unwrap();
        assert!(
            r.output_fault(r.delay(5))
                .unwrap()
                .contains("+80.000 ms left")
        );
        r.grade.declined_at_us = None;
        r.grade.loan = true;
        r.grade.loaned = r.grade.verified;
        assert!(r.validate().is_err());
        r.grade.loaned += 1;
        r.validate().unwrap();
        r.grade.refused = Some(vec![(0, Refusal::InputsHeld)]);
        assert!(r.validate().is_err());
        r.grade.declined.clear();
        r.grade.loaned -= 1;
        r.validate().unwrap();
        assert_eq!(r.grade.next_refused(0), Some(0));
        assert_eq!(r.grade.black_summary(), "1 black staged");
        assert!(
            r.output_fault(r.delay(5))
                .unwrap()
                .contains("No free grade input")
        );
        r.missing_masks.push((0, 1));
        r.delayed_reads -= 1;
        assert!(r.validate().is_err());
        r.grade.refused = Some(vec![]);
        r.validate().unwrap();
        assert_eq!(r.grade.next_refused(0), None);
        assert!(r.grade.black_summary().contains("1 HQ missing"));
        r.grade.declined.push(0);
        r.grade.loaned += 1;
        assert!(r.validate().is_err());
    }

    #[test]
    fn a_single_grade_incident_follows_both_release_clocks() {
        let mut r = fixture();
        for source in 148..152 {
            r.grade.finish_us.samples[source] = Some(260000);
            r.grade.late.push(source);
            r.grade.programme.black_staged.push(source);
        }
        r.clean = false;
        r.grade.programme.clean = false;
        r.validate().unwrap();
        let source = Axis::new(&r);
        assert_eq!(
            source.incidents[4].badge().as_deref(),
            Some("4 faults · 148–151 ›")
        );
        assert_eq!(source.incidents[4].runs, source.incidents[5].runs);
        r.release = true;
        let turns = Axis::new(&r);
        assert_eq!(turns.navigate(&r, 0, 4, "n"), Some((161, 4)));
        assert_eq!(turns.navigate(&r, 161, 5, "n"), Some((174, 5)));
        assert_eq!(turns.navigate(&r, 161, 4, "o"), Some((174, 5)));
        assert_eq!(turns.navigate(&r, 174, 5, "o"), Some((161, 4)));
        assert_eq!(turns.navigate(&r, 149, 3, "o"), Some((174, 5)));
        assert_eq!(turns.navigate(&r, 199, 0, "o"), None);
        assert_eq!(
            turns.incidents[5].badge().as_deref(),
            Some("4 faults · 174–177 ›")
        );
    }

    #[test]
    fn a_report_cannot_assign_multiple_workers_to_one_pinned_cpu() {
        let mut r = fixture();
        r.hq_cpus = Some(vec![0, 8, 1, 9, 4, 12, 5, 13]);
        r.proxy_cpus = Some(vec![2, 3, 6, 7]);
        r.validate().unwrap();
        r.proxy_cpus = Some(vec![1, 3, 6, 7]);
        assert!(r.validate().is_err());
        r.proxy_cpus = None;
        r.hq_cpus.as_mut().unwrap()[7] = 0;
        assert!(r.validate().is_err());
        r.hq_cpus = None;
        r.grade.worker_cpus = Some(vec![1, 2, 3, 5, 6, 7]);
        r.validate().unwrap();
        r.grade.worker_cpus.as_mut().unwrap()[5] = 1;
        assert!(r.validate().is_err());
        r.grade.worker_cpus.as_mut().unwrap().pop();
        assert!(r.validate().is_err());
    }

    #[test]
    fn return_margin_uses_its_own_grade_even_when_another_job_is_running() {
        let mut r = fixture();
        r.release = true;
        r.grade.finish_us.samples[0] = Some(239_999);
        r.grade.programme.offset_us[0] = Some(19_987);
        let turn = r.delay(5);
        assert_eq!(r.point(4, turn).unwrap().us, Some(98_000));
        let label = r.picture_margin(turn - r.delay(5)).unwrap();
        assert!(label.contains("Grade 0.001 ms early"));
        assert!(label.contains("Programme 0.013 ms before deadline"));
        r.grade.programme.black_staged.push(0);
        assert!(r.picture_margin(0).is_none());
        assert!(r.picture_margin(188).is_none());
    }

    #[test]
    fn passing_run_selects_least_spare_time_not_longest_grade() {
        let mut r = fixture();
        r.grade.finish_us.samples[4] = Some(239900);
        r.desk.finish_us.samples[6] = 19999;
        r.validate().unwrap();
        assert_eq!(Axis::new(&r).closest, 6);
        assert_eq!(Axis::new(&r).peaks[4], Some((4, 239900)));
        assert_eq!(r.point(1, 6).unwrap().label(), "19.999 ms");
    }

    #[test]
    fn late_grade_requires_black_even_when_every_mxl_read_succeeded() {
        let mut r = fixture();
        r.validate().unwrap();
        r.grade.finish_us.samples[13] = Some(240000);
        r.grade.late.push(13);
        r.clean = false;
        assert!(r.validate().is_err());
        r.grade.programme.black_staged.push(13);
        r.grade.programme.clean = false;
        r.validate().unwrap();
        assert_eq!(r.next(0), Some(13));
        assert!(r.point(5, 13).unwrap().label().contains("Black"));
        r.grade.programme.offset_us[13] = None;
        assert!(r.validate().is_err());
        r.grade.programme.read_back -= 1;
        r.grade.programme.skipped = 1;
        r.validate().unwrap();
        assert!(r.point(5, 13).unwrap().label().contains("Skipped"));
    }

    #[test]
    fn camera_misses_cross_pages_without_inventing_a_programme_fault() {
        let mut r = fixture();
        r.desk.missing_masks = vec![(149, 0x82), (150, 0x80), (199, 1)];
        r.desk.complete_sets -= 3;
        assert!(r.validate().is_err());
        r.clean = false;
        r.validate().unwrap();
        assert_eq!(r.next(150), Some(150));
        let incidents = &Axis::new(&r).incidents[1];
        assert_eq!(incidents.runs, [149..151, 199..200]);
        assert_eq!(incidents.next(149), Some(199));
        assert_eq!(incidents.next(199), Some(149));
        assert!(r.point(1, 149).unwrap().label().contains("BH"));
        assert!(!r.point(5, 149).unwrap().fault());
        assert!(r.point(5, 199).is_none());
        r.desk.missing_masks.reverse();
        assert!(r.validate().is_err());
    }

    fn retained_fixture() -> Report {
        let mut r = fixture();
        r.shared_source = false;
        r.schema = "replay-window-3".into();
        r.mxl_history = Some(5);
        r.first_grain = Some(1000);
        r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
        r.grade.verified_by_camera = Some([13, 25, 25, 25, 25, 25, 25, 25]);
        r.retained_extra_ticks = 48;
        r.slots_per_input = Some(64);
        r.verified_tail_slots = Some(512);
        r.read_drain_us = vec![5000; 48];
        r.grade.loan = true;
        r.grade.loaned = 140;
        r.grade.programme.first += 48;
        r
    }

    #[test]
    fn replay_uses_only_complete_angles_and_returns_to_the_running_clock() {
        let mut r = retained_fixture();
        r.replay_start = Some(447);
        r.held_camera_mask = Some(253);
        r.missing_masks = vec![(13, 2), (450, 4), (472, 8)];
        assert_eq!(r.replayed(446), None);
        assert_eq!(r.replayed(447), Some(0));
        assert_eq!(r.read_mask(450), 2);
        assert_eq!(r.replayed(471), Some(24));
        assert_eq!(r.replayed(472), None);
        assert_eq!(r.read_mask(472), 8);
        assert!(!r.valid_retention());
    }

    #[test]
    fn long_replay_cut_navigation_skips_the_replaced_rotation() {
        let mut r = retained_fixture();
        r.frames = 927;
        r.grade
            .programme
            .offset_us
            .resize(r.frames - READ, Some(2000));
        r.replay_source = Some(127);
        r.grade.replay_len = Some(50);
        r.grade.replay_repeats = Some(4);
        r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
        for start in 550..600 {
            r.replay_start = Some(start);
            for (a, b) in [(1, 5), (7, 0), (3, 7), (2, 4)] {
                for change in [1, 50, 197, 199] {
                    r.grade.replay_cut = Some((start, a, start + change, b));
                    assert!(
                        r.cuts()
                            .eq((1..r.frames - READ).filter(|&i| r.angle_change(i)))
                    );
                }
            }
        }
        let label = r.retention_label().unwrap().0;
        assert!(label.contains("¼× 4.00 s"));
        assert!(label.contains("s old at entry"));
    }

    #[test]
    fn protected_history_needs_complete_early_pictures_and_separate_tail_evidence() {
        let mut r = retained_fixture();
        r.schema = "replay-window-4".into();
        r.read_cycle = r.grade.camera_cycle;
        r.verified_read_bytes = Some(376 * replay_processing::v210::FRAME_BYTES as u64);
        r.held_camera_mask = Some(255);
        r.grade.loaned = 138;
        assert!(r.validate().is_err());
        r.verified_tail_slots = Some(496);
        r.validate().unwrap();
        r.missing_masks.push((1, 4));
        r.clean = false;
        assert!(r.validate().is_err());
        r.held_camera_mask = Some(251);
        r.validate().unwrap();
        assert_eq!(r.retention_label().unwrap().1, AMBER);
        r.schema = "replay-window-3".into();
        assert!(r.validate().is_err());
    }

    #[test]
    fn fixed_pair_checks_the_actual_rotation_and_both_read_members() {
        let mut r = retained_fixture();
        let gh = [6, 7, 6, 7, 6, 7, 6, 7];
        r.grade.camera_cycle = Some(gh);
        r.grade.verified_by_camera = Some([0, 0, 0, 0, 0, 0, 88, 100]);
        assert!(r.validate().is_err());
        r.read_cycle = Some([0, 1, 0, 1, 0, 1, 0, 1]);
        assert!(r.validate().is_err());
        r.read_cycle = Some(gh);
        r.validate().unwrap();
        assert_eq!(r.grade.angle(13), 'H');
        assert_eq!(r.grade.angle(38), 'G');
        let setup = r.rehearsal(13).unwrap();
        let saved = serde_json::to_value(setup.probe.unwrap()).unwrap();
        assert_eq!(saved["rotation"]["retained_extra_ticks"], 48);
        assert_eq!(saved["rotation"]["fixed_pair"], "G");
        for (key, value) in [
            ("retained_extra_ticks", 0.into()),
            ("retained_extra_ticks", 49.into()),
            ("fixed_pair", "A".into()),
            ("fixed_pair", "H".into()),
            ("output_ticks", 73.into()),
        ] {
            let mut altered = saved.clone();
            altered["rotation"][key] = value;
            let probe: crate::pipeline::preflight::ProbeWindow =
                serde_json::from_value(altered).unwrap();
            assert!(probe.validate(setup.trace.as_deref()).is_err());
        }
        let probe: crate::pipeline::preflight::ProbeWindow = serde_json::from_value(saved).unwrap();
        probe.validate(setup.trace.as_deref()).unwrap();
        assert_eq!(probe.rotation.unwrap().cameras, ['G', 'H']);
        assert_eq!(
            r.rehearsal(38)
                .unwrap()
                .probe
                .unwrap()
                .rotation
                .unwrap()
                .cameras,
            ['H', 'G']
        );
        assert!(r.retention_label().unwrap().0.contains("Fixed GH"));
        // Only G is absent at source 13. Programme uses H here.
        r.missing_masks.push((13, 64));
        r.clean = false;
        assert!(r.validate().is_err());
        r.delayed_reads -= 1;
        r.validate().unwrap();
        r.missing_masks[0].1 = 128;
        assert!(r.validate().is_err());
        assert_eq!(fixed_pair([usize::MAX; 8]), None);
    }

    #[test]
    fn shared_motion_can_borrow_across_shards_but_cannot_retime_publication() {
        let mut r = retained_fixture();
        r.shared_source = true;
        r.proxy_shards = Some(8);
        r.validate().unwrap();
        r.clip_frames = 50;
        r.validate().unwrap();
        r.shared_source = false;
        assert!(r.validate().is_err());
        r.shared_source = true;
        r.clip_frames = 49;
        assert!(r.validate().is_err());
        r.clip_frames = 50;
        r.first_grain = None;
        assert!(r.validate().is_err());
        r.first_grain = Some(1000);
        r.hq_offset = 1;
        assert!(!r.valid_retention());
        r.hq_offset = 0;
        r.clip_frames = 0;
        assert!(!r.valid_retention());
    }

    #[test]
    fn earlier_replay_loans_are_bounded_by_scheduled_reads() {
        let mut r = retained_fixture();
        r.replay_start = Some(90);
        r.replay_source = Some(45);
        r.held_camera_mask = Some(255);
        r.grade.immutable = Some(98);
        r.grade.early_loans = Some(45);
        r.grade.reclaimed = Some(41);
        assert!(r.valid_immutable(188));
        r.grade.reclaimed = Some(46);
        assert!(!r.valid_immutable(188));
        r.grade.reclaimed = Some(41);
        r.grade.early_loans = Some(44);
        assert!(!r.valid_immutable(188));
        r.grade.early_loans = Some(45);
        r.grade.immutable = None;
        assert!(!r.valid_immutable(188));
    }

    #[test]
    fn retained_history_moves_grade_and_checks_dispatch_after_capture_ends() {
        let mut r = retained_fixture();
        r.grade.programme.first -= 48;
        assert!(r.validate().is_err());
        r.grade.programme.first += 48;
        r.validate().unwrap();
        assert!(r.retention_label().unwrap().0.contains("Stamp checks"));
        r.rehearsal(13).unwrap();
        let total = 376 * replay_processing::v210::FRAME_BYTES as u64;
        r.verified_read_bytes = Some(total - 1);
        assert!(r.validate().is_err());
        r.verified_read_bytes = Some(total);
        r.validate().unwrap();
        assert!(r.retention_label().unwrap().0.contains("Full read checks"));
        r.partner_views = Some(187);
        assert!(r.validate().is_err());
        r.partner_views = Some(188);
        r.validate().unwrap();
        assert_eq!(r.release_delay(3), 1);
        assert_eq!(r.release_delay(4), 61);
        assert_eq!(r.release_delay(5), 74);
        assert_eq!(r.point(4, 139).unwrap().drain, None);
        assert_eq!(r.point(4, 140).unwrap().drain, Some(5000));
        r.grade.immutable = Some(48);
        r.validate().unwrap();
        r.grade.immutable = Some(49);
        assert!(r.validate().is_err());
        r.grade.immutable = None;
        r.read_drain_us[47] = 19999;
        assert_eq!(Axis::new(&r).closest, 187);
        assert_eq!(r.anchor(187), 4);
        r.read_drain_us[47] = 20000;
        assert!(r.validate().is_err());
        r.clean = false;
        r.validate().unwrap();
        assert_eq!(r.next(0), Some(187));
        r.release = true;
        assert_eq!(r.next(0), Some(248));
        assert!(!r.point(5, 261).unwrap().fault());
        r.grade.loaned = 188;
        assert!(r.validate().is_err());
        r.grade.loaned = 140;
        r.verified_tail_slots = Some(128);
        assert!(r.validate().is_err());
        r.verified_tail_slots = Some(512);
        r.read_drain_us.pop();
        assert!(r.validate().is_err());
    }

    #[test]
    fn second_visit_uses_the_other_angle_without_changing_the_pair_read() {
        let mut r = fixture();
        assert_eq!(r.grade.angle(88), 'A');
        r.grade.camera_cycle = Some([0, 2, 4, 6, 1, 3, 5, 7]);
        r.grade.verified_by_camera = Some([13, 25, 25, 25, 25, 25, 25, 25]);
        assert!(r.validate().is_err());
        r.schema = "replay-window-2".into();
        r.mxl_history = Some(5);
        r.validate().unwrap();
        assert_eq!(
            r.cuts().map(|i| r.grade.angle(i)).collect::<String>(),
            "CEGBDFH"
        );
        let axis = Axis::new(&r);
        assert_eq!(axis.navigate(&r, 63, 5, "j"), Some((88, 5)));
        r.release = true;
        assert_eq!(
            axis.navigate(&r, 63 + r.delay(4), 4, "j"),
            Some((88 + r.delay(5), 5))
        );
        r.clean = false;
        r.delayed_reads -= 1;
        r.missing_masks = vec![(88, 1)];
        r.validate().unwrap();
        r.missing_masks = vec![(88, 2)];
        assert!(r.validate().is_err());
        r.grade.verified_by_camera.as_mut().unwrap()[1] -= 1;
        r.grade.finish_us.samples[88] = None;
        r.grade.verified -= 1;
        r.grade.missing.push(88);
        r.grade.programme.black_staged.push(88);
        r.grade.programme.clean = false;
        r.validate().unwrap();
        assert!(r.output_fault(88 + r.delay(5)).unwrap().contains("G → B"));
        r.grade.verified_by_camera.as_mut().unwrap().swap(0, 1);
        assert!(r.validate().is_err());
        r.grade.camera_cycle.as_mut().unwrap()[4] = usize::MAX;
        assert!(r.validate().is_err());
    }

    #[test]
    fn slice_recheck_counts_respect_misses_and_wait_mode() {
        let mut r = fixture();
        r.desk.slice_rechecks = Some(3);
        assert!(r.validate().is_err());
        r.desk.slice_recovered = Some(2);
        assert!(r.validate().is_err());
        r.desk.slice_recovered = Some(3);
        r.validate().unwrap();
        r.desk.wait_until_us = r.desk.phase_us;
        assert!(r.validate().is_err());
    }

    #[test]
    fn unavailable_selected_camera_cannot_generate_a_verified_grade() {
        let mut r = fixture();
        r.clean = false;
        // At source 13 the read turn is 25 and the selected pair is C/D.
        r.missing_masks = vec![(13, 8)];
        r.delayed_reads -= 1;
        r.validate().unwrap();
        r.missing_masks = vec![(13, 4)];
        assert!(r.validate().is_err());
        r.grade.finish_us.samples[13] = None;
        r.grade.missing.push(13);
        r.grade.verified -= 1;
        r.grade.programme.black_staged.push(13);
        r.grade.programme.clean = false;
        r.validate().unwrap();
    }
}
