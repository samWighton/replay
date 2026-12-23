//! Independent paced MXL publishers and capture shards. Each endpoint
//! stays on its creating thread. A miss invalidates that slot immediately.
use super::{BYTES, CAMERAS, CUT_INTERVAL, Camera, DELAY, Rotation, SLOTS, rows};
use anyhow::{Context, Result, ensure};
use replay_mxl::{ProxyPair, Reader, now, publication_offset_us, until};
#[path = "borrowed.rs"]
mod borrowed;
#[path = "fixture_reader.rs"]
mod fixture_reader;
#[path = "handoff.rs"]
mod handoff;
pub(super) use handoff::Slip;
use handoff::{Loss, Split};
#[path = "grade.rs"]
mod grade;
#[path = "history.rs"]
mod history;
use history::Index;
pub(super) use history::MAX_CLIP;
#[path = "link.rs"]
mod link;
#[path = "mark_audit.rs"]
mod mark_audit;
#[path = "mark_command.rs"]
mod mark_command;
#[path = "memory.rs"]
mod memory;
#[path = "page_faults.rs"]
mod page_faults;
#[path = "phasing.rs"]
mod phasing;
#[path = "proxies.rs"]
mod proxies;
#[path = "recut.rs"]
mod recut;
#[path = "report_size.rs"]
mod report_size;
#[path = "runqueue.rs"]
mod runqueue;
#[path = "samples.rs"]
mod samples;
use runqueue::RunQueue;
use std::{
    fs::File,
    path::Path,
    sync::{
        Arc,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::Instant,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode<'a> {
    Hq,
    Independent,
    Shared,
    Clips(&'a Path),
    Rows(&'a Path),
    PairedClips(&'a Path),
}
type Source = Vec<Arc<Vec<u8>>>;

impl Mode<'_> {
    pub(super) fn shared_motion(self) -> bool {
        matches!(self, Self::Clips(_) | Self::Rows(_))
    }
    pub(super) fn motion(self) -> bool {
        self.shared_motion() || matches!(self, Self::PairedClips(_))
    }
    fn feeds(self, sources: &[Source], width: usize, latest: bool) -> (Split, Vec<proxies::Feed>) {
        if self.shared() {
            handoff::channels(sources[0].len() / width, latest)
        } else if matches!(self, Self::PairedClips(_)) {
            // The delayed partner must not pin the live bank for
            // seconds. Clone the eight fixture frames before start,
            // then stamp identical pictures on independent clocks.
            let feeds = (0..sources[0].len())
                .step_by(width)
                .map(|first| {
                    let banks = sources
                        .iter()
                        .map(|s| {
                            s[first..first + width]
                                .iter()
                                .map(|v| Arc::new((**v).clone()))
                                .collect()
                        })
                        .collect();
                    proxies::Feed::Clips(banks)
                })
                .collect();
            (vec![], feeds)
        } else if self == Self::Hq {
            (vec![], vec![])
        } else {
            (vec![], vec![proxies::Feed::Bars])
        }
    }
    fn shared(self) -> bool {
        self == Self::Shared || self.shared_motion()
    }
    fn sources(self, first: usize, width: usize) -> Result<Vec<Source>> {
        let mut banks: Vec<_> = (0..self.bank_count())
            .map(|_| Vec::with_capacity(width))
            .collect();
        for id in first..first + width {
            let reader = self.fixture_reader(id)?;
            for (index, bank) in banks.iter_mut().enumerate() {
                let mut frame = vec![0; self.picture_bytes()];
                reader.picture(index, &mut frame)?;
                bank.push(Arc::new(frame));
            }
        }
        Ok(banks)
    }
}

#[test]
fn split_proxy_banks_keep_camera_and_time_order_without_borrowing_hq() {
    let mut sources: Vec<_> = (0..3u8)
        .map(|i| vec![Arc::new(vec![i, 0]), Arc::new(vec![i, 1])])
        .collect();
    let (split, feeds) = Mode::PairedClips(Path::new(".")).feeds(&sources, 1, false);
    assert!(split.is_empty());
    assert_eq!(feeds.len(), 2);
    for frame in sources.iter_mut().flatten() {
        Arc::get_mut(frame).unwrap().clear();
    }
    for (camera, feed) in [0u8, 1].into_iter().zip(feeds) {
        let proxies::Feed::Clips(banks) = feed else {
            panic!("expected proxy clips")
        };
        assert_eq!(banks.len(), 3);
        for (i, bank) in (0..3u8).zip(banks) {
            assert_eq!(bank.len(), 1);
            assert_eq!(*bank[0], [i, camera]);
        }
    }
}

struct Publisher {
    signal: Option<Arc<mark_command::Signal>>,
    scratch: Option<rows::Scratch>,
    grade: Option<grade::SendGrade>,
    sources: Vec<Source>,
    go: Start,
    split: Split,
}

impl Publisher {
    fn publish(
        &mut self,
        first: usize,
        base: u64,
        phase: Phase<'_>,
        outputs: &mut [replay_mxl::Writer],
        published: &mut [Transfer],
        losses: &mut [Loss],
    ) -> Result<()> {
        let count = published.len();
        let mut edges = [0; 2 * replay_processing::v210::ROW_BYTES];
        let accounting = page_faults::Accounting::open();
        for (tick, finish) in published.iter_mut().enumerate() {
            let index = base + tick as u64;
            let release = index + phase.offset;
            let us = phase.publish_at(first, outputs.len(), tick, count);
            let (source, leased, loss) = self.prepare(
                first,
                tick,
                release + us / 20_000,
                us % 20_000,
                &mut losses[..tick],
            )?;
            losses[tick] = loss;
            *finish = Transfer::begin(first, release)?;
            for (local, (frame, writer)) in source.iter().zip(&mut *outputs).enumerate() {
                let start = accounting.begin();
                // The paired proxy was offered in prepare(). Omit only
                // this HQ Grain; let the real reader discover the hole.
                if phase.omit_hq == Some((first + local, tick)) {
                    finish.mark(local, release, &accounting, start)?;
                    continue;
                }
                if leased & (1 << (first + local)) == 0 {
                    writer.publish(index, frame)?;
                } else {
                    writer.publish_bands(
                        index,
                        borrowed::bands(frame, tick, first + local, &mut edges),
                    )?;
                }
                finish.mark(local, release, &accounting, start)?;
            }
        }
        self.split.clear();
        Ok(())
    }

    // Stamp the synthetic input once. Never overwrite a borrowed bank
    // or wait for a slow reader to free a handoff slot.
    fn prepare(
        &mut self,
        first: usize,
        tick: usize,
        index: u64,
        phase: u64,
        previous: &mut [Loss],
    ) -> Result<(&Source, u8, Loss)> {
        let bank = tick % self.sources.len();
        // Expand the next synthetic picture during the preceding
        // interval. Each proxy sees the same full picture as HQ.
        let source = match &mut self.scratch {
            Some(pool) => pool.prepare(&self.sources[bank])?,
            None => &mut self.sources[bank],
        };
        wake(index, if self.split.is_empty() { phase } else { 0 })?;
        let mut leased = 0;
        for (i, frame) in source.iter_mut().enumerate() {
            if let Some(dst) = Arc::get_mut(frame) {
                Camera::stamp(dst, tick, first + i)
            } else {
                leased |= 1 << (first + i);
            }
        }
        let loss = handoff::send(&self.split, index, first, source, leased, previous)?;
        if !self.split.is_empty() && phase > 0 {
            wake(index, phase)?;
        }
        Ok((source, leased, loss))
    }
}

fn id(i: usize) -> String {
    format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7b{i}")
}

fn identities(i: usize) -> [String; 3] {
    [
        format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7a{i}"),
        id(i),
        format!("a9aae60a-6ae2-44c2-aa53-038d0ca6e7c{i}"),
    ]
}

fn pair(i: usize) -> Result<ProxyPair> {
    let [source, production, proxy] = identities(i);
    ProxyPair::new(&source, &production, &proxy)
}

struct Input {
    view_partner: bool,
    replay: Option<replay_pipeline::Insert>,
    reference: Vec<Arc<Vec<u8>>>,
    camera: Camera,
    reader: Reader,
    index: Index,
}

impl Input {
    fn open_shard(
        domain: &Path,
        first: usize,
        phase: Phase<'_>,
        references: Vec<Vec<Arc<Vec<u8>>>>,
        grade: Option<&grade::SendGrade>,
    ) -> Result<Vec<Self>> {
        let copy_output = !phase.view_partner || grade.is_none_or(grade::SendGrade::needs_copy);
        references
            .into_iter()
            .enumerate()
            .map(|(i, reference)| Self::open(domain, first + i, phase, reference, copy_output))
            .collect()
    }

    fn open(
        domain: &Path,
        i: usize,
        phase: Phase<'_>,
        reference: Vec<Arc<Vec<u8>>>,
        copy_output: bool,
    ) -> Result<Self> {
        let reader = Reader::new(domain, &id(i))?;
        ensure!(reader.history() == 5, "expected five-Grain history");
        ensure!(
            replay_mxl::publication_offset(reader.definition())? == phase.offset,
            "wrong HQ publication offset"
        );
        // This reader supplies the picture. Only the standalone copy
        // experiment needs a synthetic input on each capture camera.
        let mut camera = Camera::with_input(i, phase.slots() - SLOTS, Vec::new(), copy_output);
        camera.rotation = phase.rotation;
        Ok(Self {
            view_partner: phase.view_partner,
            replay: phase.replay,
            camera,
            reference,
            reader,
            index: Index::new(phase.slots(), phase.mark(), phase.mark_after),
        })
    }

    fn receive(&mut self, tick: usize, index: u64) -> Result<bool> {
        let c = &mut self.camera;
        let id = c.id;
        self.index.capture(tick, |slot| {
            let frame = c.destination(slot);
            let ok = self.reader.try_read(index, frame)?;
            if ok {
                let stamp = Camera::tag(tick, id);
                let n = stamp.len();
                ensure!(
                    frame[..n] == stamp && frame[BYTES - n..] == stamp,
                    "wrong MXL input stamp"
                );
            }
            Ok(ok)
        })
    }

    // `tick` follows the camera cut schedule. `now` is the actual ring
    // clock; an insert changes only which stored picture is requested.
    fn dispatch(
        &mut self,
        tick: usize,
        now: usize,
        release: u64,
        grade: Option<&grade::SendGrade>,
        transfer: &mut Transfer,
    ) -> Result<()> {
        let c = &mut self.camera;
        if !c.selected(tick) {
            return Ok(());
        }
        let ordinal = tick - DELAY;
        let replay = self.replay.and_then(|r| r.timestamp(ordinal as u64));
        if replay.is_some() && !self.index.marked() {
            return Ok(());
        }
        let source = replay.map(usize::try_from).transpose()?.unwrap_or(ordinal);
        let programme = c.id == c.rotation.camera(tick);
        // The rehearsal's second reader consumes the full picture
        // synchronously. No reference escapes the residency callback.
        let partner_view = self.view_partner && !programme;
        let delivery = grade
            .filter(|_| programme)
            .map_or(grade::Delivery::Copy, |g| {
                g.delivery(ordinal, self.index.marked())
            });
        self.index.read(source, now, |slot| {
            transfer.read_start[c.id % 2] = Some(publication_offset_us(release)?);
            c.select_at(
                source,
                slot,
                partner_view || delivery != grade::Delivery::Copy,
                (!self.reference.is_empty())
                    .then(|| self.reference[source % self.reference.len()].as_slice()),
            );
            ensure!(
                c.invalid == 0,
                "retained HQ mismatch: camera {} source {}",
                c.id,
                source
            );
            if partner_view {
                c.partner_views += 1;
            } else if let Some(tx) = grade {
                tx.submit_at(c, tick, release, slot, delivery)?;
            }
            Ok(())
        })?;
        Ok(())
    }
}

// Preserve one complete shard observation per turn, not maxima of
// unrelated stages. All offsets share the same scheduled boundary.
#[derive(Clone, Copy, Default)]
struct Transfer {
    first: usize,
    start: u64,
    through: [u64; CAMERAS],
    cpu: [u64; CAMERAS],
    wait: [Option<u32>; CAMERAS],
    faults: [Option<[u32; 2]>; CAMERAS],
    // Only the two members of the selected pair perform delayed reads.
    read_start: [Option<u64>; 2],
}

// CPU time excludes periods when this thread was off core. Keep the
// CPU interval inside the wall interval, including the delayed read.
fn thread_us() -> u64 {
    use rustix::time::{ClockId, clock_gettime};
    let t = clock_gettime(ClockId::ThreadCPUTime);
    t.tv_sec.cast_unsigned() * 1_000_000 + t.tv_nsec.cast_unsigned() / 1_000
}

impl Transfer {
    fn begin(first: usize, index: u64) -> Result<Self> {
        Ok(Self {
            first,
            start: publication_offset_us(index)?,
            ..Self::default()
        })
    }
    fn mark(
        &mut self,
        local: usize,
        index: u64,
        accounting: &page_faults::Accounting,
        start: page_faults::Start,
    ) -> Result<()> {
        (self.cpu[local], self.wait[local], self.faults[local]) = accounting.finish(start);
        self.through[local] = publication_offset_us(index)?;
        Ok(())
    }
    fn finish(&self) -> u64 {
        self.through
            .iter()
            .rev()
            .copied()
            .find(|&v| v != 0)
            .unwrap_or(0)
    }
}

fn transfers(rows: Vec<Transfer>, width: usize) -> serde_json::Value {
    let mut times = timing(rows.iter().map(Transfer::finish).collect());
    let mut order = (0..rows.len()).collect::<Vec<_>>();
    order.sort_unstable_by_key(|&i| (std::cmp::Reverse(rows[i].finish()), i));
    times["slowest_shards"] = order
        .into_iter()
        .take(32)
        .map(|i| {
            let t = &rows[i];
            serde_json::json!({"source":i,"first_camera":t.first,"start_us":t.start,
            "through_us":&t.through[..width],"step_cpu_us":&t.cpu[..width],
            "step_runqueue_us":&t.wait[..width],
            "step_faults":&t.faults[..width],
            "read_start_us":t.read_start})
        })
        .collect::<Vec<_>>()
        .into();
    times
}

#[test]
fn peak_transfer_preserves_the_winning_shards_own_start_and_camera_order() {
    let mut all = Shard::empty(40);
    for first in [0, 2] {
        let mut s = Shard::empty(40);
        for (i, t) in s.captured.iter_mut().enumerate() {
            t.first = first;
            t.start = if first == 0 { 8_000 } else { 4_000 };
            t.through[0] = t.start + 3_000;
            t.through[1] = 19_960 + i as u64 + first as u64;
            s.ingest[i] = if first == 0 { 19_000 } else { 16_000 };
            t.cpu[1] = 2000 + first as u64;
            t.wait[1] = Some(1000 + u32::try_from(first).unwrap());
        }
        all.merge(s, 2, Phase::default());
    }
    assert_eq!(all.ingest, vec![19_000; 40]);
    let report = transfers(all.captured, 2);
    assert_eq!(report["late"], serde_json::json!([38, 39]));
    let slow = report["slowest_shards"].as_array().unwrap();
    assert_eq!(slow.len(), 32);
    assert_eq!(
        slow[0],
        serde_json::json!({"first_camera":2,"source":39,"start_us":4000,"through_us":[7000,20001],"step_cpu_us":[0,2002],"step_runqueue_us":[null,1002],"step_faults":[null,null],"read_start_us":[null,null]})
    );
    assert_eq!(slow[31]["source"], 8);
}

#[derive(serde::Serialize)]
struct CutCheck {
    source: usize,
    camera: usize,
    publish_us: [u64; 2],
    capture_us: [u64; 2],
}

impl Transfer {
    fn interval(&self, local: usize) -> [u64; 2] {
        let start = if local == 0 {
            self.start
        } else {
            self.through[local - 1]
        };
        [start, self.through[local]]
    }
}

struct Shard {
    signal: Option<Arc<mark_command::Signal>>,
    command: Option<mark_command::Receipt>,
    audits: mark_audit::Checks,
    mark_us: [Option<u64>; CAMERAS],
    partner_views: usize,
    // Latest completion of a capture attempt, before its own delayed
    // read. A different shard can finish the overall turn last.
    ingest: Vec<u64>,
    losses: Vec<Loss>,
    held: u8,
    distribution: Vec<phasing::Distribution>,
    cuts: Vec<CutCheck>,
    checked: usize,
    resident: [usize; CAMERAS],
    grade: Option<(bool, serde_json::Value)>,
    published: Vec<Transfer>,
    captured: Vec<Transfer>,
    drain: Vec<u64>,
    gaps: Vec<u8>,
    reads: usize,
}

impl Shard {
    fn capture_input(
        &mut self,
        input: &mut Input,
        tick: usize,
        (index, release): (u64, u64),
        phase: Phase<'_>,
        grade: Option<&grade::SendGrade>,
        decision: bool,
    ) -> Result<()> {
        let id = input.camera.id;
        let gate = grade.and_then(|tx| tx.gate.as_ref());
        if decision && self.signal.is_some() {
            input.index.select_now(tick);
        }
        if !input.receive(tick, index)? {
            self.gaps[tick] |= 1 << id;
            if let Some(pair) = gate.and_then(|g| g.comparison.as_ref()) {
                pair.missing(id, tick);
            }
        }
        if decision && phase.mark_after > 0 {
            self.mark_us[id] = Some(publication_offset_us(release)?);
            if let Some(signal) = &self.signal {
                signal.recorded(id, input.index.marked());
            }
        }
        if let Some(gate) = gate {
            if phase.audit.is_none() && decision && input.index.marked() {
                gate.confirm(id);
            }
            if tick as u64 == gate.first_change() + (phase.extra + DELAY) as u64 {
                input.camera.rotation = gate.freeze();
            }
        }
        Ok(())
    }

    fn capture_turn(
        &mut self,
        inputs: &mut [Input],
        tick: usize,
        (index, release): (u64, u64),
        phase: Phase<'_>,
        grade: Option<&grade::SendGrade>,
        accounting: &page_faults::Accounting,
    ) -> Result<()> {
        wake(release, phase.capture)?;
        let mut transfer = Transfer::begin(inputs[0].camera.id, release)?;
        let decision = self.signal.as_ref().map_or_else(
            || phase.replay.is_some() && tick + 1 == phase.mark().end + phase.mark_after,
            |s| s.capture(tick),
        );
        let width = inputs.len();
        for (local, input) in inputs.iter_mut().enumerate() {
            let start = accounting.begin();
            if tick < self.gaps.len() {
                self.capture_input(input, tick, (index, release), phase, grade, decision)?;
                if local + 1 == width && !phase.capture_first {
                    self.ingest[tick] = publication_offset_us(release)?;
                }
            }
            if !phase.capture_first
                && let Some(read) = tick.checked_sub(phase.extra)
            {
                input.dispatch(read, tick, release, grade, &mut transfer)?;
            }
            if !phase.capture_first
                && let Some(plan) = phase.audit
            {
                self.audits.check(plan, input, tick, release, grade)?;
            }
            transfer.mark(local, release, accounting, start)?;
        }
        if phase.capture_first {
            // Two capture steps followed by two delivery steps. Keep a
            // step even for a gap or unselected camera to preserve order.
            if let Some(attempt) = self.ingest.get_mut(tick) {
                *attempt = transfer.through[width - 1];
            }
            for (local, input) in inputs.iter_mut().enumerate() {
                let start = accounting.begin();
                if let Some(read) = tick.checked_sub(phase.extra) {
                    input.dispatch(read, tick, release, grade, &mut transfer)?;
                }
                if let Some(plan) = phase.audit {
                    self.audits.check(plan, input, tick, release, grade)?;
                }
                transfer.mark(width + local, release, accounting, start)?;
            }
        }
        if let Some(row) = self.captured.get_mut(tick) {
            *row = transfer;
        } else {
            self.drain.push(transfer.finish());
        }
        Ok(())
    }
    fn join(
        &mut self,
        task: thread::ScopedJoinHandle<'_, Result<(Self, History)>>,
        width: usize,
        phase: Phase<'_>,
    ) -> Result<History> {
        let (shard, history) = task
            .join()
            .map_err(|_| anyhow::anyhow!("publisher panicked"))??;
        self.merge(shard, width, phase);
        Ok(history)
    }
    fn empty(count: usize) -> Self {
        Self {
            signal: None,
            command: None,
            audits: mark_audit::Checks::default(),
            mark_us: [None; CAMERAS],
            partner_views: 0,
            ingest: vec![0; count],
            losses: vec![Loss::default(); count],
            held: 0,
            distribution: Vec::new(),
            cuts: Vec::new(),
            checked: 0,
            resident: [0; CAMERAS],
            grade: None,
            published: vec![Transfer::default(); count],
            captured: vec![Transfer::default(); count],
            drain: Vec::new(),
            gaps: vec![0; count],
            reads: 0,
        }
    }

    fn reserve(count: usize, width: usize, phase: Phase<'_>) -> Self {
        let mut result = Self::empty(count);
        if let Some(plan) = phase.audit {
            result.audits.reserve(plan, width);
        }
        result
    }
    fn merge(&mut self, s: Self, width: usize, phase: Phase<'_>) {
        self.audits.merge(s.audits);
        for (dest, stamp) in self.mark_us.iter_mut().zip(s.mark_us) {
            if let Some(stamp) = stamp {
                assert!(dest.replace(stamp).is_none());
            }
        }
        for (latest, attempt) in self.ingest.iter_mut().zip(s.ingest) {
            *latest = (*latest).max(attempt);
        }
        for (all, worker) in self.losses.iter_mut().zip(s.losses) {
            all.merge(worker);
        }
        self.distribution
            .push(phasing::Distribution::new(&s.published, &s.captured));
        // Preserve the incoming angle before the slowest-shard
        // reduction can discard its observation. No timed-path work.
        if phase.cut_slip_us != 0 {
            for source in (CUT_INTERVAL - DELAY..self.gaps.len() - DELAY).step_by(CUT_INTERVAL) {
                let camera = phase.rotation.camera(source + DELAY);
                let first = s.published[source].first;
                if (first..first + width).contains(&camera) {
                    self.cuts.push(CutCheck {
                        source,
                        camera,
                        publish_us: s.published[source].interval(camera - first),
                        capture_us: s.captured[source].interval(camera - first),
                    });
                }
            }
        }
        self.reads += s.reads;
        self.partner_views += s.partner_views;
        self.drain.resize(s.drain.len(), 0);
        for (worst, us) in self.drain.iter_mut().zip(s.drain) {
            *worst = (*worst).max(us);
        }
        for i in 0..self.gaps.len() {
            if s.published[i].finish() > self.published[i].finish() {
                self.published[i] = s.published[i];
            }
            if s.captured[i].finish() > self.captured[i].finish() {
                self.captured[i] = s.captured[i];
            }
            self.gaps[i] |= s.gaps[i];
        }
    }
    fn finish(
        &mut self,
        pool: Option<grade::Pool>,
        histories: Vec<History>,
        mut phase: Phase<'_>,
        desk: &mut Delivery,
        epoch: u64,
    ) -> Result<()> {
        if let Some(gate) = pool.as_ref().and_then(|p| p.submit.gate.as_ref()) {
            phase.rotation = gate.rotation();
        }
        let eligible = phase.loan_mask(&self.gaps);
        self.grade = pool
            .map(|p| p.finish(self.gaps.len(), eligible, History::reclaimed(&histories)))
            .transpose()?;
        let mut check = desk
            .samples
            .cross_check(self.gaps.len() - (phase.slots() - phase.mark_len()));
        self.verify_tail(histories, phase, &mut check)?;
        if let Some((_, mask)) = self.command.as_ref().and_then(|c| c.observed_hold) {
            ensure!(mask == self.held, "mark receipt disagrees with resident HQ");
        }
        check.finish(self.held, &self.gaps, &desk.rows)?;
        if let Some((_, grade)) = &mut self.grade {
            std::mem::take(&mut desk.samples).attach(phase.rotation, epoch, &desk.rows, grade)?;
        }
        Ok(())
    }
    fn verify_tail(
        &mut self,
        histories: Vec<History>,
        phase: Phase<'_>,
        proxies: &mut samples::CrossCheck<'_>,
    ) -> Result<()> {
        if let Some((id, tick)) = phase.omit_hq {
            ensure!(
                self.gaps[tick] & (1 << id) != 0,
                "unpublished HQ Grain accepted by reader"
            );
        }
        let slots = phase.slots() - phase.mark_len();
        let count = self.gaps.len();
        let expected = expected_reads(&self.gaps, phase.rotation, phase.replay);
        let views = if phase.view_partner {
            expected_views(&self.gaps, phase.rotation, phase.replay)
        } else {
            0
        };
        ensure!(
            views == self.partner_views,
            "incorrect in-place partner count"
        );
        for (camera, _) in histories.iter().flat_map(|h| &h.rings) {
            ensure!(
                camera.reads == expected[camera.id],
                "incorrect retained read count for camera {}",
                camera.id
            );
        }
        for h in histories {
            let (checked, held) = h.verify(&self.gaps, phase, &mut self.resident, proxies)?;
            self.checked += checked;
            self.held |= held;
        }
        if phase.mark_len() > 0 {
            ensure!(
                self.held == held_mask(&self.gaps[phase.mark()]),
                "protected camera mask mismatch"
            );
        }
        let absent: usize = self.gaps[count - slots..]
            .iter()
            .map(|m| m.count_ones() as usize)
            .sum();
        ensure!(
            self.checked + absent == CAMERAS * slots,
            "incorrect surviving history count"
        );
        Ok(())
    }
}

// Count scheduled deliveries independently of the dispatch loop. The final
// DELAY captures have no read; extra history changes only the release time.
fn held_mask(gaps: &[u8]) -> u8 {
    !gaps.iter().fold(0, |mask, &gap| mask | gap)
}

fn expected_views(
    gaps: &[u8],
    rotation: Rotation,
    replay: Option<replay_pipeline::Insert>,
) -> usize {
    let held = replay.map(|r| (r.presentation(), held_mask(&gaps[recorded(r)])));
    (0..gaps.len() - DELAY)
        .filter(|&i| {
            let present = held
                .as_ref()
                .filter(|(span, _)| span.contains(&(i as u64)))
                .map_or(!gaps[i], |(_, mask)| *mask);
            let partner = rotation.camera(i + DELAY) ^ 1;
            present & (1 << partner) != 0
        })
        .count()
}
fn expected_reads(
    gaps: &[u8],
    rotation: Rotation,
    replay: Option<replay_pipeline::Insert>,
) -> [usize; CAMERAS] {
    let mut counts = [0; CAMERAS];
    for (source, &mask) in gaps[..gaps.len() - DELAY].iter().enumerate() {
        let mask = if let Some(r) = replay.filter(|r| r.presentation().contains(&(source as u64))) {
            !held_mask(&gaps[recorded(r)])
        } else {
            mask
        };
        let first = rotation.camera(source + DELAY) & !1;
        for camera in [first, first + 1] {
            counts[camera] += usize::from(mask & (1 << camera) == 0);
        }
    }
    counts
}

#[test]
fn edited_pairs_omit_incomplete_marks_even_when_the_missing_picture_was_trimmed() {
    let mut gaps = [0; 727];
    let insert = replay_pipeline::Insert::new(127..152, 574).unwrap();
    let rotation = Rotation::Edited(super::angles::parse("B:7:F", insert).unwrap());
    let full = expected_reads(&gaps, rotation, Some(insert));
    gaps[151] = 1 << 1; // B is only used through 133.
    gaps[127] = 1 << 4; // E is the read partner for the last 18.
    let partial = expected_reads(&gaps, rotation, Some(insert));
    assert_eq!(expected_views(&gaps, rotation, Some(insert)), 715 - 18);
    let mut expected = expected_reads(&gaps, rotation, None);
    expected[1] -= 7;
    expected[4] -= 18;
    assert_eq!(partial, expected);
    assert_eq!(full.iter().sum::<usize>(), 1430);
    assert_eq!(partial[5], full[5]);
}

#[test]
fn incomplete_held_angle_cannot_fall_back_to_current_hq() {
    let mut gaps = [0; 600];
    gaps[13] = 1;
    gaps[450] = 2;
    let insert = replay_pipeline::Insert::new(0..25, 447);
    let phase = Phase {
        replay: insert,
        ..Phase::default()
    };
    assert_eq!(phase.loan_mask(&gaps), 254);
    let counts = expected_reads(&gaps, Rotation::Ab, insert);
    assert_eq!(counts, [562, 588, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn both_pair_members_account_for_their_own_gaps_even_after_capture_ends() {
    let mut gaps = [0u8; 200];
    gaps[12] = 1;
    gaps[13] = 1 | 8;
    gaps[187] = 128;
    gaps[188] = 255;
    assert_eq!(
        expected_reads(&gaps, Rotation::All, None),
        [37, 38, 50, 49, 50, 50, 50, 49]
    );
    assert_eq!(
        expected_reads(&gaps, Rotation::Ab, None),
        [186, 188, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        expected_reads(&gaps, Rotation::Gh, None),
        [0, 0, 0, 0, 0, 0, 188, 187]
    );
}

fn wake(tick: u64, phase: u64) -> Result<()> {
    // Measure against the next boundary so a late worker never incurs
    // another full phase delay. The finish deadline does not move.
    let remaining = std::time::Duration::from_micros(20_000 - phase);
    thread::sleep(until(tick + 1)?.saturating_sub(remaining));
    Ok(())
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Phase<'a> {
    pub proxy_history: Option<(usize, usize)>,
    pub(super) audit: Option<mark_audit::Plan>,
    pub mark_after: usize,
    pub rolling_loans: bool,
    pub share_grades: bool,
    pub prefault_hq: bool,
    pub latest_proxy: bool,
    pub capture_first: bool,
    pub proposal: Option<recut::Proposal>,
    pub omit_hq: Option<(usize, usize)>,
    pub proxy_slip: Option<Slip>,
    pub replay: Option<replay_pipeline::Insert>,
    pub hold: bool,
    pub rotation: Rotation,
    pub check_reads: bool,
    pub view_partner: bool,
    pub keep_last_grade: bool,
    pub extra: usize,
    pub spread: u64,
    pub proxy_shards: Option<usize>,
    pub proxy_cpus: Option<&'a [usize]>,
    pub cut_slip_us: u64,
    pub offset: u64,
    pub cpus: Option<&'a [usize]>,
    pub publish: u64,
    pub capture: u64,
}

fn recorded(r: replay_pipeline::Insert) -> std::ops::Range<usize> {
    let range = r.recorded();
    // Both endpoints precede the validated trial length (<= 15,000).
    usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap()
}

#[cfg(test)]
fn insert(value: &str, count: usize, delay: u64) -> Result<replay_pipeline::Insert> {
    insert_at_speed(
        value,
        count,
        delay,
        replay_pipeline::ReplaySpeed::Normal,
        None,
    )
}
fn insert_at_speed(
    value: &str,
    count: usize,
    delay: u64,
    speed: replay_pipeline::ReplaySpeed,
    section: Option<(u64, u64)>,
) -> Result<replay_pipeline::Insert> {
    let (at, first) = value.split_once(':').unwrap_or((value, "0"));
    let (first, length) = match first.split_once(':') {
        Some((first, len)) => (first, len.parse::<usize>()?),
        None => (first, history::CLIP),
    };
    ensure!((2..=MAX_CLIP).contains(&length), "expected 2–50 pictures");
    let at = at.parse::<u64>()?;
    let first = first.parse::<u64>()?;
    ensure!(
        at < count as u64 && (500..=1500).contains(&at.saturating_sub(first)),
        "expected TURN[:SOURCE[:LENGTH]] with 500–1500 ticks of replay age and a return during capture"
    );
    let (a, b) = section.unwrap_or((0, length as u64));
    let replay = replay_pipeline::Insert::with_section(
        first..first + length as u64,
        at.checked_sub(delay).context("invalid delay")?,
        speed,
        a..b,
    )
    .context("expected a nonempty speed section inside the recorded mark")?;
    ensure!(
        replay.presentation().end + delay < count as u64,
        "replay must return during capture"
    );
    Ok(replay)
}

#[test]
fn rolling_proxy_history_covers_the_oldest_mark_at_the_sampler_clock() {
    let mut phase = Phase {
        extra: 23,
        mark_after: 39,
        replay: Some(replay_pipeline::Insert::new(100..125, 547).unwrap()),
        ..Default::default()
    };
    for (lag, centre) in [(2, None), (4, Some(548)), (1, Some(547)), (2, Some(571))] {
        assert!(phase.rolling_proxies(lag, centre).is_err());
    }
    phase.rolling_proxies(2, Some(548)).unwrap();
    assert_eq!(phase.proxy_history, Some((165, 66)));
    phase.mark_after = 0;
    assert!(phase.rolling_proxies(2, Some(548)).is_err());
}

#[test]
fn section_timing_counts_only_repeated_originals() {
    let speed = replay_pipeline::ReplaySpeed::Quarter;
    let parse = |section, count| insert_at_speed("600:100:25", count, 53, speed, Some(section));
    assert!(parse((5, 20), 670).is_err());
    let clip = parse((5, 20), 671).unwrap();
    assert_eq!(clip.presentation(), 547..617);
    assert_eq!(clip.recorded(), 100..125);
    assert_eq!(
        Phase {
            replay: Some(clip),
            ..Default::default()
        }
        .schema(),
        "replay-window-12"
    );
    for bad in [(0, 26), (1, 1), (5, 4), (10, u64::MAX)] {
        assert!(parse(bad, 800).is_err());
    }
}

#[test]
fn capture_first_has_two_capture_steps_before_either_delivery() {
    let phase = Phase {
        capture_first: true,
        ..Default::default()
    };
    for width in [1, 2, 4, 8] {
        assert_eq!(phase.validate(width).is_ok(), width == 4);
    }
    let mut t = Transfer {
        first: 2,
        start: 4000,
        ..Default::default()
    };
    t.through[..4].copy_from_slice(&[5500, 7300, 8000, 20123]);
    t.faults[..4].copy_from_slice(&[Some([1, 0]), None, Some([0, 0]), Some([3, 2])]);
    t.read_start = [Some(7350), Some(8100)];
    let report = phase.capture_times(vec![t], 2);
    assert_eq!(report["samples"][0], 20123);
    assert_eq!(report["late"][0], 0);
    assert_eq!(
        report["slowest_shards"][0]["step_faults"],
        serde_json::json!([[1, 0], null, [0, 0], [3, 2]])
    );
    assert_eq!(
        report["slowest_shards"][0]["through_us"],
        serde_json::json!([5500, 7300, 8000, 20123])
    );
    assert_eq!(t.interval(1), [5500, 7300]);
}

#[test]
fn slow_motion_bounds_output_duration_without_extending_the_hold() {
    use replay_pipeline::ReplaySpeed::{Half, Quarter};
    for (speed, n) in [(Half, 25), (Quarter, 12), (Half, 50), (Quarter, 50)] {
        let timing = format!("627:127:{n}");
        let end = 627 + n * speed.repeats() as usize;
        assert!(insert_at_speed(&timing, end, 53, speed, None).is_err());
        assert!(insert_at_speed("627:127:51", 900, 53, speed, None).is_err());
        let r = insert_at_speed(&timing, end + 1, 53, speed, None).unwrap();
        let phase = Phase {
            extra: 23,
            replay: Some(r),
            ..Default::default()
        };
        assert_eq!(
            phase.schema(),
            if end > 677 {
                "replay-window-10"
            } else {
                "replay-window-9"
            }
        );
        assert_eq!(phase.slots(), 39 + n);
        assert_eq!(phase.mark(), 127..127 + n);
        assert_eq!(r.timestamp((end - 54) as u64), Some(126 + n as u64));
        assert_eq!(r.timestamp((end - 53) as u64), None);
    }
}

#[test]
fn replay_age_uses_the_original_picture_not_the_start_of_the_trial() {
    assert_eq!(
        insert("500", 600, 53).unwrap(),
        insert("500:0", 600, 53).unwrap()
    );
    let later = insert("1627:127", 1800, 53).unwrap();
    assert_eq!(later.timestamp(1574), Some(127));
    assert_eq!(later.timestamp(1598), Some(151));
    for len in [2, 25, 36, 37, 50] {
        let value = format!("627:127:{len}");
        let clip = insert(&value, 628 + len, 53).unwrap();
        assert_eq!(clip.recorded(), 127..127 + len as u64);
        assert!(insert(&value, 627 + len, 53).is_err());
    }
    for invalid in [
        "499",
        "626:127",
        "1628:127",
        "1775:275",
        "500:501",
        "500:0:1",
        "500:0:51",
        "500:0:10:20",
        "18446744073709551615:0",
        "500:18446744073709551615",
    ] {
        assert!(insert(invalid, 1800, 53).is_err());
    }
}

impl Phase<'_> {
    pub(super) fn audit_mark(&mut self) -> Result<()> {
        self.audit = Some(mark_audit::Plan::new(*self)?);
        Ok(())
    }
    fn report_experiments(
        self,
        report: &mut serde_json::Value,
        partner_views: usize,
        mark_us: [Option<u64>; CAMERAS],
        memory: memory::Setup,
        audits: mark_audit::Checks,
        held: u8,
    ) -> Result<()> {
        if let Some(plan) = self.audit {
            report["mark_audit"] = audits.report(plan, held)?;
        }
        report["prefault_hq"] = self.prefault_hq.into();
        report["partner_views"] = self.view_partner.then_some(partner_views).into();
        report["latest_proxy"] = self.latest_proxy.into();
        report["setup_memory"] = serde_json::to_value(memory)?;
        if self.mark_after > 0 {
            ensure!(
                mark_us.iter().all(Option::is_some),
                "incomplete retrospective mark evidence"
            );
            report["retrospective_mark"] = serde_json::json!({
                "after":self.mark_after,"capture":self.mark().end-1+self.mark_after,
                "finish_us":mark_us,"rolling_loans":self.rolling_loans
            });
        }
        Ok(())
    }
    fn capture_times(self, rows: Vec<Transfer>, width: usize) -> serde_json::Value {
        let steps = if self.capture_first { 2 * width } else { width };
        let mut times = transfers(rows, steps);
        times["capture_first"] = self.capture_first.into();
        times
    }

    fn schema(self) -> &'static str {
        if self.mark_after > 0 {
            return "replay-window-13";
        }
        if self.replay.is_some_and(|r| r.section().is_some()) {
            return "replay-window-12";
        }
        if self.rotation.second_cut().is_some() {
            return "replay-window-11";
        }
        if self
            .replay
            .is_some_and(|r| r.presentation().count() > MAX_CLIP)
        {
            "replay-window-10"
        } else if self.replay.is_some_and(|r| r.speed().repeats() > 1) {
            "replay-window-9"
        } else if self.replay.is_some() && self.mark_len() != history::CLIP {
            "replay-window-8"
        } else if self.rotation.edit().is_some() {
            "replay-window-7"
        } else if self.mark().start > 0 {
            "replay-window-6"
        } else if self.replay.is_some() {
            "replay-window-5"
        } else if self.hold {
            "replay-window-4"
        } else if self.extra > 0 {
            "replay-window-3"
        } else {
            "replay-window-2"
        }
    }

    pub(super) fn schedule(
        &mut self,
        value: super::angles::Schedule<'_>,
        lag: u64,
        count: usize,
        grade: Option<&GradeConfig<'_>>,
    ) -> Result<()> {
        let grade = grade
            .filter(|g| g.programme.is_some() && g.return_us.is_some())
            .context("replay requires Programme and return")?;
        ensure!(
            !self.hold && self.check_reads && (13..=23).contains(&self.extra),
            "replay needs --retain-extra 13–23 --check-reads and replaces --hold-first"
        );
        let delay = lag + (self.extra + DELAY + grade.lead + 1) as u64;
        let replay = insert_at_speed(value.timing, count, delay, value.speed, value.section)?;
        ensure!(
            value.mark_after <= SLOTS + self.extra,
            "mark would be outside rolling history"
        );
        self.mark_after = value.mark_after;
        ensure!(
            recorded(replay).len() == history::CLIP || value.cut.is_some(),
            "custom replay length requires --replay-cut"
        );
        if let Some(cut) = value.cut {
            ensure!(
                self.rotation == Rotation::All
                    && self.cut_slip_us == 0
                    && !matches!(grade.programme,Some(OutputTiming::CutSlip(us)) if us>0),
                "--replay-cut requires rotating reads and no cut slips"
            );
            self.rotation = if cut.split(':').count() > 3 {
                super::angles::sequence(cut, replay)?
            } else {
                Rotation::Edited(super::angles::parse(cut, replay)?)
            };
            self.proposal = value
                .recut
                .map(|v| recut::Proposal::parse(v, self.rotation, replay))
                .transpose()?;
            self.omit_hq = value
                .omit
                .map(|v| super::angles::omission(v, replay, count, SLOTS + self.extra))
                .transpose()?;
        }
        self.share_grades = value.share_grades;
        self.replay = Some(replay);
        Ok(())
    }

    fn slots(self) -> usize {
        SLOTS + self.extra + self.replay.map_or(0, |r| recorded(r).len())
    }
    fn loan_mask(self, gaps: &[u8]) -> u8 {
        if let Some(r) = self.replay {
            held_mask(&gaps[recorded(r)])
        } else {
            u8::MAX
        }
    }
    fn mark(self) -> std::ops::Range<usize> {
        self.replay
            .map_or(0..usize::from(self.hold) * history::MARK, recorded)
    }
    fn mark_len(self) -> usize {
        self.mark().len()
    }
    pub(super) fn rolling_proxies(&mut self, lag: u64, proof: Option<usize>) -> Result<()> {
        let replay = self.replay.context("rolling proxies require a replay")?;
        let centre = proof.context("rolling proxies require --proof")? as u64;
        let range = replay.presentation();
        ensure!(
            self.mark_after > 0 && lag <= 3 && centre > range.start && centre < range.end - 1,
            "rolling proxies require --mark-after, lag <= 3 and all three proof pictures in the insert"
        );
        let lag = usize::try_from(lag)?;
        self.proxy_history = Some((
            self.mark().end - 1 + self.mark_after + lag,
            self.slots() + lag,
        ));
        Ok(())
    }
    // Delay just the shard carrying the incoming programme angle.
    // Source indices, nominal releases and receiver clocks never move.
    fn publish_at(self, first: usize, width: usize, tick: usize, count: usize) -> u64 {
        let read = tick + DELAY;
        let incoming = self.rotation.camera(read);
        if read < count
            && read.is_multiple_of(CUT_INTERVAL)
            && (first..first + width).contains(&incoming)
        {
            self.publish + self.cut_slip_us
        } else {
            self.publish
        }
    }
}

#[test]
fn only_incoming_shard_slips_at_scheduled_cuts() {
    let p = Phase {
        publish: 4000,
        cut_slip_us: 30000,
        ..Phase::default()
    };
    for width in [1, 2, 4, 8] {
        for i in 0..213 {
            let affected = (0..8)
                .step_by(width)
                .filter(|&c| p.publish_at(c, width, i, 213) == 34000)
                .collect::<Vec<_>>();
            let camera = match i {
                13 => Some(2),
                38 => Some(4),
                63 => Some(6),
                88 => Some(1),
                113 => Some(3),
                138 => Some(5),
                163 => Some(7),
                188 => Some(0),
                _ => None,
            };
            assert_eq!(
                affected,
                camera
                    .map(|c| c / width * width)
                    .into_iter()
                    .collect::<Vec<_>>()
            );
        }
    }
    assert_eq!(p.publish_at(0, 8, 88, 100), 4000);
}

fn check_cpus(cpus: Option<&[usize]>) -> Result<()> {
    if let Some(ids) = cpus {
        let allowed = rustix::thread::sched_getaffinity(None)?;
        ensure!(
            ids.iter().all(|&id| allowed.is_set(id)),
            "CPU outside inherited affinity"
        );
    }
    Ok(())
}

fn pin(cpu: Option<usize>) -> Result<()> {
    if let Some(cpu) = cpu {
        use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
        let mut mask = CpuSet::new();
        mask.set(cpu);
        sched_setaffinity(None, &mask)?;
        let effective = sched_getaffinity(None)?;
        ensure!(
            effective.count() == 1 && effective.is_set(cpu),
            "unexpected worker affinity"
        );
    }
    Ok(())
}

// Hold only the existing banks and rings. The last selected pictures
// are still being graded and published when capture threads finish.
struct History {
    first: usize,
    sources: Vec<Source>,
    rings: Vec<(Camera, Index)>,
}

fn verify_slot(
    index: &mut Index,
    camera: &Camera,
    source: usize,
    now: usize,
    reference: &[u8],
    inspect: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<bool> {
    index.read(source, now, |slot| {
        ensure!(
            Camera::matches(&camera.ring[slot], source, camera.id, Some(reference)),
            "retained byte mismatch at {}/{source}",
            camera.id
        );
        inspect(&camera.ring[slot])
    })
}

impl History {
    fn reclaimed(histories: &[Self]) -> usize {
        histories
            .iter()
            .flat_map(|h| &h.rings)
            .map(|(c, _)| c.reclaimed)
            .sum()
    }
    fn checked(first: usize, sources: Vec<Source>, rings: Vec<(Camera, Index)>) -> Result<Self> {
        ensure!(
            rings.iter().all(|(camera, _)| camera.invalid == 0),
            "bad delayed picture"
        );
        Ok(Self {
            first,
            sources,
            rings,
        })
    }
    fn verify(
        self,
        gaps: &[u8],
        phase: Phase<'_>,
        resident: &mut [usize; CAMERAS],
        proxies: &mut samples::CrossCheck<'_>,
    ) -> Result<(usize, u8)> {
        let count = gaps.len();
        let tail = count - phase.slots() + phase.mark_len();
        let mut checked = 0;
        let mut held = 0;
        for (camera, mut index) in self.rings {
            let id = camera.id;
            let protected = index.marked();
            let mut check = |index: &mut Index, source: usize| {
                let reference = &self.sources[source % self.sources.len()][id - self.first];
                verify_slot(
                    index,
                    &camera,
                    source,
                    count + phase.extra,
                    reference,
                    |hq| {
                        if protected || source >= tail {
                            proxies.verify(source, id, hq)
                        } else {
                            Ok(())
                        }
                    },
                )
            };
            if protected {
                held |= 1 << id;
            }
            for source in index.survivors(gaps, id, phase.slots(), phase.mark()) {
                ensure!(
                    check(&mut index, source)?,
                    "lost resident picture at {id}/{source}"
                );
                resident[id] += 1;
                checked += usize::from(source >= tail);
            }
            ensure!(
                resident[id] == index.stored(),
                "unexpected resident picture at {id}"
            );
            index.finish()?;
        }
        Ok((checked, held))
    }
}

// Snapshot before any producer starts stamping. No file access, fixture
// reconstruction or reference cloning is allowed on the dispatch path.
fn reference_banks(
    sources: &[Source],
    width: usize,
    check: bool,
    scratch: bool,
) -> Vec<Vec<Arc<Vec<u8>>>> {
    (0..width)
        .map(|i| {
            if check {
                // Row fixtures are immutable: only the expanded scratch
                // picture receives stamps. Other publishers stamp the
                // bank itself and need exclusive ownership after setup.
                sources
                    .iter()
                    .map(|bank| {
                        if scratch {
                            Arc::clone(&bank[i])
                        } else {
                            Arc::new((*bank[i]).clone())
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            }
        })
        .collect()
}

#[test]
fn only_unstamped_banks_share_read_references() {
    let mut banks = vec![
        vec![Arc::new(vec![1]), Arc::new(vec![2])],
        vec![Arc::new(vec![3]), Arc::new(vec![4])],
    ];
    let frozen = reference_banks(&banks, 2, true, true);
    assert!(Arc::ptr_eq(&banks[1][0], &frozen[0][1]));
    assert!(Arc::get_mut(&mut banks[1][0]).is_none());
    drop(frozen);
    let copy = reference_banks(&banks, 2, true, false);
    Arc::get_mut(&mut banks[1][0]).unwrap()[0] = 5;
    assert_eq!(copy[0][1][0], 3);
    assert_eq!(copy[1][0][0], 2);
    assert!(
        reference_banks(&banks, 2, false, true)
            .iter()
            .all(Vec::is_empty)
    );
}

impl Publisher {
    fn references(&self, width: usize, check: bool) -> Vec<Vec<Arc<Vec<u8>>>> {
        reference_banks(&self.sources, width, check, self.scratch.is_some())
    }
}

fn shard(
    domain: &Path,
    first: usize,
    width: usize,
    count: usize,
    lag: u64,
    phase: Phase<'_>,
    mut publisher: Publisher,
) -> Result<(Shard, History)> {
    let phase = phase.for_shard(first, width);
    let mut outputs = (first..first + width)
        .map(|i| pair(i)?.delayed_writer(domain, phase.offset))
        .collect::<Result<Vec<_>>>()?;
    if phase.prefault_hq {
        for output in &mut outputs {
            output.prefault_fresh_history()?;
        }
    }
    thread::scope(|scope| -> Result<_> {
        let (ready, wait) = sync_channel(1);
        let (start, epoch) = sync_channel(1);
        let grade = publisher.grade.take();
        let references = publisher.references(width, phase.check_reads);
        let pair_start = 2 * (first / width);
        let mut result = Shard::reserve(count, width, phase);
        result.signal = publisher.signal.take();
        let mut published = std::mem::take(&mut result.published);
        let mut losses = std::mem::take(&mut result.losses);
        result.drain.reserve_exact(phase.extra);
        let consumer = scope.spawn(move || -> Result<_> {
            pin(phase.cpus.map(|ids| ids[pair_start + 1]))?;
            let mut inputs = Input::open_shard(domain, first, phase, references, grade.as_ref())?;
            let accounting = page_faults::Accounting::open();
            ready.send(())?;
            let base: u64 = epoch.recv()?;
            for tick in 0..count + phase.extra {
                let index = base + tick as u64;
                result.capture_turn(
                    &mut inputs,
                    tick,
                    (index, index + lag),
                    phase,
                    grade.as_ref(),
                    &accounting,
                )?;
            }
            let histories = inputs
                .into_iter()
                .map(|i| (i.camera, i.index))
                .collect::<Vec<_>>();
            Ok((result, histories))
        });
        // Spawn first so that the consumer inherits the original mask.
        pin(phase.cpus.map(|ids| ids[pair_start]))?;
        wait.recv()?;
        let base = publisher.go.ready()?;
        start.send(base)?;
        publisher.publish(
            first,
            base,
            phase,
            &mut outputs,
            &mut published,
            &mut losses,
        )?;
        let (mut result, histories) = consumer
            .join()
            .map_err(|_| anyhow::anyhow!("capture shard panicked"))??;
        result.reads = histories.iter().map(|(camera, _)| camera.reads).sum();
        result.partner_views = histories
            .iter()
            .map(|(camera, _)| camera.partner_views)
            .sum();
        result.losses = losses;
        result.published = published;
        let history = History::checked(first, publisher.sources, histories)?;
        Ok((result, history))
    })
}

fn timing(values: Vec<u64>) -> serde_json::Value {
    let late = values
        .iter()
        .enumerate()
        .filter_map(|(i, &t)| (t >= 20_000).then_some(i))
        .collect::<Vec<_>>();
    let mut ordered = values.clone();
    ordered.sort_unstable();
    let n = values.len();
    serde_json::json!({"late":late,"median":ordered[n/2],"p95":ordered[(95*n).div_ceil(100)-1],"max":ordered[n-1],"samples":values})
}

// The old fixed preroll could expire while the last shard was still
// allocating its history. Each endpoint returns its own clock sender
// after setup. Dropping either side releases its peer on setup failure.
struct Start(SyncSender<SyncSender<u64>>);

impl Start {
    fn new(starts: &mut Vec<Receiver<SyncSender<u64>>>) -> Self {
        let (tx, rx) = sync_channel(1);
        starts.push(rx);
        Self(tx)
    }

    fn ready(&self) -> Result<u64> {
        let (tx, rx) = sync_channel(1);
        self.0.send(tx)?;
        Ok(rx.recv()?)
    }
}

#[test]
fn failed_setup_releases_other_shards_without_a_first_grain() {
    let mut starts = vec![];
    let first = Start::new(&mut starts);
    drop(Start::new(&mut starts));
    thread::scope(|s| {
        let waiting = s.spawn(move || first.ready());
        assert!(start_clock(starts, || Ok(())).is_err());
        assert!(waiting.join().unwrap().is_err());
    });
}

#[test]
fn all_shards_receive_the_same_future_epoch_after_setup() {
    let mut starts = vec![];
    let a = Start::new(&mut starts);
    let b = Start::new(&mut starts);
    thread::scope(|s| {
        let left = s.spawn(move || a.ready().unwrap());
        let right = s.spawn(move || b.ready().unwrap());
        let earliest = now() + 75;
        let (base, ()) = start_clock(starts, || Ok(())).unwrap();
        assert!(base >= earliest);
        assert_eq!(left.join().unwrap(), base);
        assert_eq!(right.join().unwrap(), base);
    });
}

#[test]
fn admission_failure_releases_every_ready_shard_without_an_epoch() {
    let mut starts = vec![];
    let a = Start::new(&mut starts);
    let b = Start::new(&mut starts);
    thread::scope(|s| {
        let left = s.spawn(move || a.ready());
        let right = s.spawn(move || b.ready());
        let result = start_clock(starts, || -> Result<()> {
            anyhow::bail!("insufficient memory")
        });
        assert_eq!(result.unwrap_err().to_string(), "insufficient memory");
        assert!(left.join().unwrap().is_err());
        assert!(right.join().unwrap().is_err());
    });
}

fn start_clock<T>(
    starts: Vec<Receiver<SyncSender<u64>>>,
    admit: impl FnOnce() -> Result<T>,
) -> Result<(u64, T)> {
    let starts = starts
        .into_iter()
        .map(|rx| rx.recv())
        .collect::<Result<Vec<_>, _>>()?;
    let setup = admit()?;
    // Leave room for startup, every source and the programme tail.
    const REQUIRED: u64 =
        75 + super::MAX_OFFSET + 3 + (super::MAX_TURNS + DELAY + super::MAX_GRADE_LEAD) as u64 + 2;
    let clock = now();
    ensure!(
        (1..=replay_mxl::MAX_CLOCK_INDEX - REQUIRED).contains(&clock),
        "invalid MXL clock"
    );
    let base = clock + 75;
    for tx in starts {
        tx.send(base)?;
    }
    Ok((base, setup))
}

struct Delivery {
    delayed: Option<proxies::Delayed>,
    samples: samples::Samples,
    misses: Vec<proxies::Miss>,
    rows: Vec<proxies::Desk>,
    replies: Vec<link::Reply>,
}
impl Delivery {
    fn report(
        self,
        (us, end): (u64, u64),
        grade: Option<&(bool, serde_json::Value)>,
        epoch: u64,
    ) -> serde_json::Value {
        let Self {
            delayed,
            samples: _,
            rows,
            replies,
            mut misses,
        } = self;
        // Each shard retained its earliest KEEP misses. No later local
        // entry can appear in the earliest KEEP across all shards.
        misses.sort_unstable_by_key(|m| (m.source, m.camera));
        misses.truncate(proxies::KEEP);
        let gaps = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.gaps != 0)
            .map(|(i, r)| (i, r.gaps))
            .collect::<Vec<_>>();
        serde_json::json!({
            "phase_us":us,
            "delayed_proxy":delayed,
            "miss_checks":misses,
            "slowest_batches":proxies::slowest(&rows),
            "slice_rechecks":rows.iter().map(|r|r.slice_rechecks.count_ones()).sum::<u32>(),
            "slice_recovered":rows.iter().map(|r|(r.slice_rechecks & !r.gaps).count_ones()).sum::<u32>(),
            "with_return":grade.and_then(|(_,g)|link::with_return(&replies,&rows,&g["programme"],epoch)),
            "payload_model":link::estimate(replies,&rows),
            "wait_until_us":end,
            "native_jpeg":cfg!(feature="native-jpeg"),
            "missing_masks":gaps,
            "complete_sets":rows.len()-gaps.len(),
            "jpeg_bytes":rows.iter().map(|r|r.bytes).sum::<usize>(),
            "finish_us":timing(rows.iter().map(|r|r.finish).collect())
        })
    }

    fn new(count: usize, workers: usize) -> Self {
        Self {
            delayed: None,
            samples: samples::Samples::default(),
            misses: Vec::with_capacity(workers * proxies::KEEP),
            rows: vec![proxies::Desk::default(); count],
            replies: Vec::with_capacity(count * workers),
        }
    }
}
fn combine(
    times: &mut [u64],
    losses: &mut [Loss],
    desk: &mut Delivery,
    task: thread::ScopedJoinHandle<'_, Result<proxies::Evidence>>,
) -> Result<()> {
    let result = task
        .join()
        .map_err(|_| anyhow::anyhow!("proxy worker panicked"))??;
    desk.misses.extend(result.misses);
    if let Some(receipt) = result.delayed {
        ensure!(
            desk.delayed.replace(receipt).is_none(),
            "duplicate delayed proxy evidence"
        );
    }
    desk.samples.merge(result.samples);
    for (loss, expired) in losses.iter_mut().zip(result.expired) {
        loss.expired |= expired;
    }
    for (t, offset) in times.iter_mut().zip(result.offsets) {
        *t = (*t).max(offset);
    }
    for (tick, row) in result.rows.into_iter().enumerate() {
        let t = &mut desk.rows[tick];
        desk.replies.push(link::Reply::new(tick, &row));
        t.merge(row);
    }
    Ok(())
}

fn fixture(phase: Phase<'_>) -> Result<tempfile::TempDir> {
    if let Some(cpus) = phase.proxy_cpus {
        partition(cpus)?;
    }
    check_cpus(phase.cpus)?;
    let tmp = tempfile::tempdir_in("/dev/shm")?;
    let domain = tmp.path();
    // Five slots allow three ticks behind head plus the writer's slot.
    // Programme uses the separate session allowance.
    const { assert!(CAMERAS * 5 * (BYTES + replay_mxl::PROXY_BYTES) < 240 * 1024 * 1024) };
    replay_app::shm::Budget::practice(&File::open(domain)?)?.check()?;
    std::fs::write(
        domain.join("options.json"),
        r#"{"urn:x-mxl:option:history_duration/v1.0":100000000}"#,
    )?;
    Ok(tmp)
}

// This example runs one trial per process. Narrow the launcher before
// creating HQ and grade threads. Each proxy shard moves to one of the
// removed logical CPUs before it opens MXL and spawns its JPEG reader.
fn partition(cpus: &[usize]) -> Result<()> {
    use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
    check_cpus(Some(cpus))?;
    let inherited = sched_getaffinity(None)?;
    let mut remaining = CpuSet::new();
    for i in 0..CpuSet::MAX_CPU {
        if inherited.is_set(i) && !cpus.contains(&i) {
            remaining.set(i);
        }
    }
    ensure!(
        remaining.count() > 0,
        "leave CPU capacity for HQ and programme"
    );
    sched_setaffinity(None, &remaining)?;
    let effective = sched_getaffinity(None)?;
    ensure!(
        (0..CpuSet::MAX_CPU).all(|i| effective.is_set(i) == remaining.is_set(i)),
        "unexpected non-proxy affinity"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum OutputTiming {
    Phase(u64),
    CutSlip(u64),
}

pub(super) struct GradeConfig<'a> {
    pub return_us: Option<(u64, u64)>,
    pub proof: Option<usize>,
    pub cancel_drafts: bool,
    pub revise_after: Option<usize>,
    pub look: Option<super::Look<'a>>,
    pub cpus: Option<Vec<usize>>,
    pub loan: bool,
    pub lead: usize,
    pub nice: i32,
    pub lanes: usize,
    pub path: &'a Path,
    pub programme: Option<OutputTiming>,
    pub quiet_us: u64,
    pub reserve_us: u64,
}

fn sampler(
    starts: &mut Vec<Receiver<SyncSender<u64>>>,
    window: (u64, u64),
    phase: Phase<'_>,
    (proof, pool): (Option<usize>, Option<&grade::Pool>),
    (first, width): (usize, usize),
    signal: Option<Arc<mark_command::Signal>>,
) -> proxies::Sampler {
    let mut targets = samples::Samples::prepare(phase, proof, first, width);
    targets.trigger(signal, first..first + width);
    #[cfg(not(any(feature = "bridge", test)))]
    let _ = pool;
    #[cfg(any(feature = "bridge", test))]
    if let Some(pair) = pool
        .and_then(|p| p.submit.gate.as_ref())
        .and_then(|g| g.comparison.as_ref())
    {
        targets.compare(pair, first, width);
    }
    (window, Start::new(starts), targets)
}

fn publisher(
    mode: Mode<'_>,
    width: usize,
    pool: Option<&grade::Pool>,
    sources: Vec<Source>,
    go: Start,
    split: Split,
) -> Publisher {
    Publisher {
        signal: None,
        scratch: matches!(mode, Mode::Rows(_)).then(|| rows::Scratch::new(width)),
        grade: pool.map(|p| p.submit.clone()),
        sources,
        go,
        split,
    }
}

struct Trial<'a> {
    started: Instant,
    domain: &'a Path,
    workers: usize,
    count: usize,
    lag: u64,
    mode: Mode<'a>,
    phase: Phase<'a>,
    desk: Option<(u64, u64)>,
    proof: Option<usize>,
}

pub(super) fn trial(
    workers: usize,
    count: usize,
    lag: u64,
    mode: Mode,
    phase: Phase<'_>,
    desk: Option<(u64, u64)>,
    grading: Option<GradeConfig<'_>>,
) -> Result<()> {
    let started = Instant::now();
    let command = mark_command::Command::open(phase, lag)?;
    let proof = grading.as_ref().and_then(|c| c.proof);
    let tmp = fixture(phase)?;
    let domain = tmp.path();
    let proxy_count = phase.proxy_shards.unwrap_or(workers);
    let mut all = Shard::reserve(count, CAMERAS, phase);
    let mut histories = Vec::with_capacity(workers);
    let mut proxy_finish = (mode != Mode::Hq).then(|| vec![0; count]);
    let mut desk_rows = Delivery::new(if desk.is_some() { count } else { 0 }, proxy_count);
    let mut pool = grading
        .map(|config| grade::Pool::new(mode, count, config, phase))
        .transpose()?;
    let run = Trial {
        started,
        domain,
        workers,
        count,
        lag,
        mode,
        phase,
        desk,
        proof,
    };
    let (first_grain, setup_us, memory) = run.execute(
        command,
        &mut pool,
        &mut all,
        &mut histories,
        &mut desk_rows,
        &mut proxy_finish,
    )?;
    let mut phase = phase;
    if let Some(receipt) = &all.command {
        phase.mark_after = receipt.after;
        ensure!(
            desk_rows.samples.selected_at()
                == Some(phase.mark().end - 1 + receipt.after + usize::try_from(lag)?),
            "proxy and HQ mark turns disagree"
        );
    }
    all.finish(pool, histories, phase, &mut desk_rows, first_grain)?;
    report(
        mode,
        workers,
        lag,
        phase,
        (first_grain, setup_us, memory, all),
        proxy_finish,
        desk.map(|us| (us, desk_rows)),
    )
}

impl Trial<'_> {
    fn execute(
        self,
        command: Option<mark_command::Command>,
        pool: &mut Option<grade::Pool>,
        all: &mut Shard,
        histories: &mut Vec<History>,
        desk_rows: &mut Delivery,
        proxy_finish: &mut Option<Vec<u64>>,
    ) -> Result<(u64, u128, memory::Setup)> {
        let Self {
            domain,
            workers,
            count,
            lag,
            mode,
            phase,
            ..
        } = self;
        let signal = command.as_ref().map(|cmd| cmd.signal.clone());
        let width = CAMERAS / workers;
        let proxy_count = phase.proxy_shards.unwrap_or(workers);
        let proxy_width = CAMERAS / proxy_count;
        thread::scope(|scope| -> Result<_> {
            let mut tasks = Vec::new();
            let mut proxy_tasks = Vec::new();
            let mut starts =
                Vec::with_capacity(workers + proxy_count * (1 + usize::from(self.desk.is_some())));
            let (_cancel, cancelled) = std::sync::mpsc::channel();
            let listener = command.map(|cmd| {
                let start = Start::new(&mut starts);
                scope.spawn(move || cmd.listen(start, cancelled))
            });
            for i in 0..workers {
                let sources = mode.sources(i * width, width)?;
                let (split, feeds) = mode.feeds(&sources, proxy_width, phase.latest_proxy);
                for mut source in feeds {
                    source.inject(phase.proxy_slip);
                    let shard_id = proxy_tasks.len();
                    let first = shard_id * proxy_width;
                    let go = Start::new(&mut starts);
                    let review = (self.proof, pool.as_ref());
                    let cameras = (first, proxy_width);
                    let sampler = self
                        .desk
                        .map(|us| sampler(&mut starts, us, phase, review, cameras, signal.clone()));
                    proxy_tasks.push(scope.spawn(move || {
                        pin(phase.proxy_cpus.map(|ids| ids[shard_id]))?;
                        proxies::run(domain, first, proxy_width, count, go, sampler, source)
                    }));
                }
                let go = Start::new(&mut starts);
                let mut publisher = publisher(mode, width, pool.as_ref(), sources, go, split);
                publisher.signal = signal.clone();
                let first = i * width;
                let job = move || shard(domain, first, width, count, lag, phase, publisher);
                tasks.push(scope.spawn(job));
            }
            let (base, memory) = start_clock(starts, memory::Setup::sample)?;
            let setup_us = self.started.elapsed().as_micros();
            if let Some(p) = pool {
                p.play(base, lag + phase.extra as u64, count)?;
            }
            if let Some(times) = proxy_finish {
                for task in proxy_tasks {
                    combine(times, &mut all.losses, desk_rows, task)?;
                }
            }
            for task in tasks {
                histories.push(all.join(task, width, phase)?);
            }
            all.command = listener.map(mark_command::join).transpose()?;
            Ok((base, setup_us, memory))
        })
    }
}

fn missing_masks(gaps: &[u8]) -> Vec<(usize, &u8)> {
    gaps.iter().enumerate().filter(|(_, g)| **g != 0).collect()
}

fn report(
    mode: Mode,
    workers: usize,
    lag: u64,
    phase: Phase<'_>,
    (first_grain, setup_us, memory, combined): (u64, u128, memory::Setup, Shard),
    proxy_finish: Option<Vec<u64>>,
    desk: Option<((u64, u64), Delivery)>,
) -> Result<()> {
    let mut cuts = combined.cuts;
    let grade = combined.grade;
    let reads = combined.reads;
    let held = combined.held;
    cuts.sort_unstable_by_key(|c| c.source);
    let count = combined.gaps.len();
    let missing = missing_masks(&combined.gaps);
    let drops = handoff::sparse(&combined.losses);
    let clean = missing.is_empty()
        && combined
            .command
            .as_ref()
            .is_none_or(|receipt| receipt.outcome == "scheduled")
        && drops.is_empty()
        && combined.drain.iter().all(|&us| us < 20_000)
        && grade.as_ref().is_none_or(|(ok, _)| *ok)
        && desk
            .as_ref()
            .is_none_or(|(_, d)| d.rows.iter().all(|r| r.gaps == 0 && r.finish < 20_000))
        && reads == 2 * (count - DELAY)
        && proxy_finish.iter().flatten().all(|&t| t < 20_000)
        && combined
            .published
            .iter()
            .chain(&combined.captured)
            .all(|t| t.finish() < 20_000);
    let delivery = desk.map(|(phase, d)| d.report(phase, grade.as_ref(), first_grain));
    let mut report = serde_json::json!({
        "schema":phase.schema(),"verified_tail_slots":combined.checked,"synthetic":true,
        "held_camera_mask":(phase.mark_len()>0).then_some(held),
        "replay_start":phase.replay.map(|r|r.presentation().start),
        "replay_source":phase.replay.map(|r|r.recorded().start),
        "retained_extra_ticks":phase.extra,"slots_per_input":phase.slots(),"read_drain_us":combined.drain,
        "read_cycle":phase.rotation.cycle(),
        "proxy_drops":drops,
        "proxy_slip":phase.proxy_slip,"omit_hq":phase.omit_hq,
        "grade":grade.map(|(_,data)|data),"shared_source":mode.shared(),
        "clip_frames":if mode.motion(){mode.bank_count()}else{0},
        "first_grain":first_grain,"mxl_lag":lag,"hq_offset":phase.offset,
        "setup_us":setup_us,
        "cut_slip_us":phase.cut_slip_us,
        "cut_checks":cuts,
        "mxl_history":5,
        "proxy_cpus":phase.proxy_cpus,
        "proxy_shards":phase.proxy_shards,
        "hq_phase_us":phase.publish,"capture_phase_us":phase.capture,"hq_cpus":phase.cpus,
        "hq_spread_us":phase.spread,"hq_distribution":combined.distribution,
        "shards":workers,"frames":count,"missing_masks":missing,"delayed_reads":reads,
        "verified_read_bytes":if phase.check_reads {Some(reads as u64 * BYTES as u64)} else {None},
        "publisher_finish_us":transfers(combined.published,CAMERAS/workers),
        "ingest_finish_us":combined.ingest,
        "capture_finish_us":phase.capture_times(combined.captured,CAMERAS/workers),
        "proxy_finish_us":proxy_finish.map(timing),"desk":delivery,"clean":clean
    });
    report["verified_resident_slots"] = combined.resident.into();
    phase.report_experiments(
        &mut report,
        combined.partner_views,
        combined.mark_us,
        memory,
        combined.audits,
        held,
    )?;
    if let Some(receipt) = combined.command {
        report["retrospective_mark"]["command"] = serde_json::to_value(receipt)?;
    }
    println!("{}", report_size::encode(report));
    ensure!(clean, "MXL window missed media or timing");
    Ok(())
}
