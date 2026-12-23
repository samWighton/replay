//! Private processing experiment. Swap one selected read into a bounded
//! worker pool. Neither storage nor the desk waits for a grade to finish.
use super::{BYTES, CAMERAS, Camera, DELAY, Mode};
use anyhow::{Context, Result, ensure};
use replay_mxl::publication_offset_us;
use replay_processing::{clf, v210::ROW_BYTES};
use std::{
    path::Path,
    sync::{
        Arc, Mutex, OnceLock, TryLockError,
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
};

#[path = "../common/loopback.rs"]
mod loopback;
#[path = "proof.rs"]
mod proof;
#[path = "quiet.rs"]
mod quiet;
#[path = "reference_plan.rs"]
mod reference_plan;
#[path = "repeats.rs"]
mod repeats;
#[path = "return_feed.rs"]
mod return_feed;
#[path = "revision.rs"]
mod revision;
use revision::{Decision, Revision};

struct Slot {
    // Source first, then revision: final wins regardless of which
    // render finishes first. A draft is never eligible for handoff.
    key: Option<(usize, bool)>,
    pixels: Vec<u8>,
}

impl Slot {
    fn replace(&mut self, source: usize, draft: bool, output: &mut Vec<u8>) {
        let key = (source, !draft);
        if self.key.is_none_or(|old| old < key) {
            std::mem::swap(&mut self.pixels, output);
            self.key = Some(key);
        }
    }

    fn handoff(&mut self, source: usize) -> Option<&mut Vec<u8>> {
        (self.key == Some((source, true))).then_some(&mut self.pixels)
    }
}

#[test]
fn superseded_look_cannot_win_by_finishing_first_last_or_after_wrap() {
    let mut slot = Slot {
        key: None,
        pixels: vec![0],
    };
    slot.replace(5, true, &mut vec![1]);
    assert!(slot.handoff(5).is_none());
    slot.replace(5, false, &mut vec![2]);
    slot.replace(5, true, &mut vec![3]);
    assert_eq!(slot.handoff(5).unwrap(), &[2]);
    slot.replace(21, true, &mut vec![4]);
    slot.replace(5, false, &mut vec![5]);
    assert!(slot.handoff(5).is_none() && slot.handoff(21).is_none());
}

struct Results(Vec<Mutex<Slot>>);

impl Results {
    fn new(lead: usize) -> Self {
        Self(
            (0..=lead)
                .map(|_| {
                    Mutex::new(Slot {
                        key: None,
                        pixels: vec![0xff; BYTES],
                    })
                })
                .collect(),
        )
    }

    fn offer(&self, job: &Job, output: &mut Vec<u8>) -> Result<u64> {
        let mut slot = self.0[job.source % self.0.len()].lock().unwrap();
        let us = publication_offset_us(job.released)?;
        if us < (self.0.len() - 1) as u64 * 20_000 {
            slot.replace(job.source, job.draft, output);
        }
        Ok(us)
    }

    fn play(
        &self,
        mut output: loopback::Loopback,
        count: usize,
        timing: super::OutputTiming,
        proof: Option<&mut proof::Proof>,
        monitor: Option<(return_feed::Ready, &Looks)>,
    ) -> Result<serde_json::Value> {
        let frames = count - DELAY;
        return_feed::watch(&mut output, monitor, frames, |output, monitor| {
            self.present(output, frames, timing, proof, monitor)
        })
    }

    fn present(
        &self,
        output: &mut loopback::Loopback,
        frames: usize,
        timing: super::OutputTiming,
        mut proof: Option<&mut proof::Proof>,
        monitor: Option<&return_feed::Monitor>,
    ) -> Result<serde_json::Value> {
        let (phase_us, slip_us) = match timing {
            super::OutputTiming::Phase(us) => (us, 0),
            super::OutputTiming::CutSlip(us) => (0, us),
        };
        let mut turns = Vec::with_capacity(frames);
        let mut busy = Vec::with_capacity(frames);
        output.prepare_early =
            std::env::var_os("REPLAY_WINDOW_EARLY_OUTPUT").as_deref() == Some("1".as_ref());
        thread::sleep(
            output
                .start
                .saturating_duration_since(std::time::Instant::now()),
        );
        for i in 0..frames {
            let handoff = output.first - 1 + i as u64;
            super::wake(handoff, 0)?;
            {
                // Never wait for a processor, including at the deadline.
                let mut slot = match self.0[i % self.0.len()].try_lock() {
                    Ok(slot) => Some(slot),
                    Err(TryLockError::WouldBlock) => {
                        busy.push(i);
                        None
                    }
                    Err(TryLockError::Poisoned(_)) => anyhow::bail!("grade result slot poisoned"),
                };
                let pixels = slot.as_mut().and_then(|s| s.handoff(i));
                if let Some(m) = monitor {
                    m.mark(i, pixels.is_none());
                }
                output.stage(i, pixels)?;
            }
            let staged = publication_offset_us(handoff)?;
            // Delay only this output decision. Do not move the presentation
            // clock, extend grade eligibility or replay expired pictures.
            output.target_us = if (i + DELAY).is_multiple_of(super::CUT_INTERVAL) {
                phase_us + slip_us
            } else {
                phase_us
            };
            let (attempt, checked) = match &mut proof {
                Some(p) => p.publish(output, i)?,
                None => output.publish(i)?,
            };
            turns.push((staged, attempt, checked));
        }
        let mut report = output.report();
        report["phase_us"] = serde_json::json!(phase_us);
        report["cut_slip_us"] = serde_json::json!(slip_us);
        report["turn_us"] = serde_json::json!(turns);
        report["slot_busy"] = serde_json::json!(busy);
        Ok(report)
    }
}

#[derive(Clone)]
struct Job {
    // A non-wrapping picture still consumes one pool slot. Drafts and
    // revisions share the permit until the last job releases its input.
    _permit: Option<Arc<Vec<u8>>>,
    draft: bool,
    source: usize,
    released: u64,
    submitted_us: u64,
    angle: usize,
    pixels: Arc<Vec<u8>>,
}

#[derive(Clone)]
pub(super) struct SendGrade {
    pub gate: Option<Arc<super::recut::Gate>>,
    revision: Option<Arc<Revision>>,
    jobs: SyncSender<Job>,
    free: Arc<Mutex<Vec<Arc<Vec<u8>>>>>,
    refusals: Arc<[OnceLock<Refusal>]>,
    pub loan: bool,
    // Only this range can use a replacement that returns at wrap.
    loans: std::ops::Range<usize>,
    // First ordinary output whose dispatch follows the mark decision.
    hold_known: usize,
    before_hold: BeforeHold,
    replay: Option<replay_pipeline::Insert>,
}

#[derive(Clone, Copy)]
enum BeforeHold {
    Planned,
    Copy,
    Rolling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Refusal {
    DecisionLate,
    PoolBusy,
    InputsHeld,
    QueueFull,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Delivery {
    Copy,
    Replace,
    Early,
    Immutable,
}

impl SendGrade {
    // Preflight both outcomes of mark admission before allocating any
    // camera copy destinations. Unheld insert reads never reach dispatch.
    pub fn needs_copy(&self) -> bool {
        (0..self.refusals.len()).any(|i| {
            let insert = self.replay.is_some_and(|r| r.timestamp(i as u64).is_some());
            self.delivery(i, true) == Delivery::Copy
                || (!insert && self.delivery(i, false) == Delivery::Copy)
        })
    }

    fn routes(&self, mask: u8, rotation: super::Rotation) -> impl Fn(usize) -> Delivery + use<> {
        let (loan, loans, replay, known) =
            (self.loan, self.loans.clone(), self.replay, self.hold_known);
        let before_hold = self.before_hold;
        move |i| {
            Self::route(
                loan,
                before_hold,
                &loans,
                replay,
                known,
                i,
                mask & (1 << rotation.camera(i + DELAY)) != 0,
            )
        }
    }
    fn refuse(&self, source: usize, cause: Refusal) -> Result<()> {
        ensure!(
            self.refusals[source].set(cause).is_ok(),
            "duplicate grade refusal"
        );
        Ok(())
    }

    fn enqueue(&self, job: Job) -> Result<()> {
        // A disconnected worker reports its original error at join.
        if let Err(TrySendError::Full(job)) = self.jobs.try_send(job) {
            self.refuse(job.source, Refusal::QueueFull)?;
        }
        Ok(())
    }

    pub fn delivery(&self, source: usize, marked: bool) -> Delivery {
        Self::route(
            self.loan,
            self.before_hold,
            &self.loans,
            self.replay,
            self.hold_known,
            source,
            marked,
        )
    }

    fn route(
        loan: bool,
        before_hold: BeforeHold,
        loans: &std::ops::Range<usize>,
        replay: Option<replay_pipeline::Insert>,
        known: usize,
        source: usize,
        marked: bool,
    ) -> Delivery {
        if !loan {
            return Delivery::Copy;
        }
        // Neither retrospective policy may use the future mark range.
        // A rolling loan reserves its spare until wrap or reclamation,
        // even if its slot is subsequently held.
        if source < known {
            match before_hold {
                BeforeHold::Copy => return Delivery::Copy,
                BeforeHold::Rolling => return Delivery::Early,
                BeforeHold::Planned => {}
            }
        }
        if source >= loans.end {
            // No further writes on this camera during the final drain.
            return Delivery::Immutable;
        }
        if let Some(r) = replay {
            if source < known && r.recorded().contains(&(source as u64)) {
                // The last mark picture has not arrived yet. A rotating
                // reservation could become pinned by a subsequent hold.
                return Delivery::Copy;
            }
            if r.timestamp(source as u64).is_some() && !marked {
                // Such requests are rejected before submission.
                return Delivery::Copy;
            }
            if !marked || (source as u64) < r.recorded().start {
                // Without a hold, the extra cells rotate too. Spare
                // capacity cannot depend on waiting for that longer wrap.
                return Delivery::Early;
            }
            if r.timestamp(source as u64).is_some() || r.recorded().contains(&(source as u64)) {
                return Delivery::Immutable;
            }
        }
        if loans.contains(&source) {
            Delivery::Replace
        } else {
            Delivery::Copy
        }
    }

    #[cfg(test)]
    fn submit(&self, camera: &mut Camera, tick: usize, released: u64) -> Result<()> {
        self.submit_at(
            camera,
            tick,
            released,
            (tick - DELAY) % camera.ring.len(),
            self.delivery(tick - DELAY, false),
        )
    }

    pub fn submit_at(
        &self,
        camera: &mut Camera,
        tick: usize,
        released: u64,
        slot: usize,
        delivery: Delivery,
    ) -> Result<()> {
        if camera.id != camera.rotation.camera(tick) {
            return Ok(());
        }
        let source = tick - DELAY;
        // A missed submission is a missing result, never a licence to
        // hold up capture. One camera is selected on each turn.
        let Ok(mut pool) = self.free.try_lock() else {
            return self.refuse(source, Refusal::PoolBusy);
        };
        // A newly protected cell may never wrap. Continue checking for
        // unused early spares when the camera changes delivery mode.
        camera.reclaim(&mut pool);
        let Some((index, spare)) = pool
            .iter_mut()
            .enumerate()
            .find(|(_, s)| Arc::strong_count(s) == 1)
        else {
            return self.refuse(source, Refusal::InputsHeld);
        };
        let pixels = match delivery {
            Delivery::Replace | Delivery::Early => {
                camera.lend(slot, index, spare, delivery == Delivery::Early);
                spare.clone()
            }
            Delivery::Copy => {
                std::mem::swap(Arc::get_mut(spare).unwrap(), &mut camera.output);
                spare.clone()
            }
            Delivery::Immutable => camera.ring[slot].clone(),
        };
        let permit = (delivery == Delivery::Immutable).then(|| spare.clone());
        drop(pool);
        let job = Job {
            _permit: permit,
            draft: false,
            source,
            released,
            submitted_us: publication_offset_us(released)?,
            angle: camera.id,
            pixels,
        };
        match &self.revision {
            Some(r) => r.submit(self, job),
            None => self.enqueue(job),
        }
    }
}

struct Reference {
    gate: Option<Arc<super::recut::Gate>>,
    replay: Option<replay_pipeline::Insert>,
    rotation: super::Rotation,
    transform: clf::Transform,
    outputs: reference_plan::Pictures,
}

// Looks follow output ordinals. A replay can grade the same original
// timestamp differently without changing its recorded bytes.
struct Looks {
    groups: Option<repeats::Groups>,
    base: Reference,
    insert: Option<(std::ops::Range<usize>, Reference)>,
}

impl Looks {
    fn new(
        mode: Mode<'_>,
        frames: usize,
        config: &super::GradeConfig<'_>,
        phase: super::Phase<'_>,
    ) -> Result<Self> {
        if let Some((range, _)) = &config.look {
            ensure!(
                range.end < frames,
                "look return must have a scheduled picture"
            );
        }
        let base = Reference::new(
            mode,
            config.path,
            phase,
            0..frames,
            phase
                .proposal
                .map(|p| super::recut::Gate::configured(p, phase.replay))
                .transpose()?
                .map(Arc::new),
        )?;
        let insert = if let Some((range, path)) = &config.look {
            let other = Reference::new(mode, path, phase, range.clone(), base.gate.clone())?;
            ensure!(
                base.transform.id != other.transform.id,
                "expected distinct look ProcessList IDs"
            );
            Some((range.clone(), other))
        } else {
            None
        };
        Ok(Self {
            base,
            insert,
            groups: phase
                .replay
                .filter(|_| phase.share_grades)
                .and_then(repeats::Groups::new)
                .map(|g| g.keep_last(phase.keep_last_grade)),
        })
    }

    fn select(&self, source: usize) -> (&Reference, bool) {
        match &self.insert {
            Some((range, look)) if range.contains(&source) => (look, true),
            _ => (&self.base, false),
        }
    }

    // Check the requested ProcessList before making a result available
    // for staging, independently of the renderer's chosen reference.
    fn verify(&self, job: &Job, output: &[u8], alternate: bool) -> Result<()> {
        let expected = self.insert.as_ref().and_then(|(range, look)| {
            (job.source >= range.start && job.source < range.end).then_some(look)
        });
        ensure!(
            alternate == expected.is_some(),
            "wrong look at source {}",
            job.source
        );
        expected.unwrap_or(&self.base).check(job, output)
    }

    fn report(&self, verified: usize) -> Option<serde_json::Value> {
        let (range, look) = self.insert.as_ref()?;
        Some(serde_json::json!({"start":range.start,"end":range.end,
            "process_list":look.transform.id,"verified":verified}))
    }
}

#[test]
fn protected_inputs_and_tail_do_not_require_wrap_to_release_a_permit() {
    let replay = replay_pipeline::Insert::new(127..152, 574);
    let route = |i, marked| {
        SendGrade::route(
            true,
            BeforeHold::Planned,
            &(152..692),
            replay,
            116,
            i,
            marked,
        )
    };
    for i in [127, 151, 574, 598] {
        assert_eq!(route(i, true), Delivery::Immutable);
        assert_eq!(
            route(i, false),
            if i < 574 {
                Delivery::Early
            } else {
                Delivery::Copy
            }
        );
    }
    for i in [152, 573, 599, 691] {
        assert_eq!(route(i, true), Delivery::Replace);
        assert_eq!(route(i, false), Delivery::Early);
    }
    assert_eq!(route(126, true), Delivery::Early);
    assert_eq!(route(692, false), Delivery::Immutable);
    assert_eq!(
        SendGrade::route(
            false,
            BeforeHold::Planned,
            &(152..692),
            replay,
            116,
            692,
            true
        ),
        Delivery::Copy
    );
}

#[test]
fn incomplete_prefix_cannot_reserve_a_spare_that_may_be_held() {
    let replay = replay_pipeline::Insert::new(127..177, 574);
    let route =
        |i, held| SendGrade::route(true, BeforeHold::Planned, &(177..692), replay, 141, i, held);
    assert_eq!(route(126, false), Delivery::Early);
    for i in 127..141 {
        assert_eq!(route(i, false), Delivery::Copy);
        assert_eq!(route(i, true), Delivery::Copy);
    }
    assert_eq!(route(141, false), Delivery::Early);
    assert_eq!(route(141, true), Delivery::Immutable);
    assert_eq!(route(623, true), Delivery::Immutable);
    assert_eq!(route(624, true), Delivery::Replace);
}

#[test]
fn retrospective_delivery_is_independent_of_the_future_mark() {
    let replay = replay_pipeline::Insert::new(100..125, 547);
    for known in [90, 128] {
        let route =
            |i, held| SendGrade::route(true, BeforeHold::Copy, &(125..765), replay, known, i, held);
        for i in 0..known {
            for held in [false, true] {
                assert_eq!(
                    SendGrade::route(
                        true,
                        BeforeHold::Rolling,
                        &(125..765),
                        replay,
                        known,
                        i,
                        held
                    ),
                    Delivery::Early
                );
            }
            assert_eq!(route(i, false), Delivery::Copy);
            assert_eq!(route(i, true), Delivery::Copy);
        }
        assert_eq!(route(known, false), Delivery::Early);
        assert_eq!(
            route(known, true),
            if known == 90 {
                Delivery::Early
            } else {
                Delivery::Replace
            }
        );
        assert_eq!(route(547, true), Delivery::Immutable);
    }
}

#[test]
fn only_an_all_loan_programme_can_omit_the_camera_copy_buffer() {
    let (jobs, _) = sync_channel(1);
    let mut tx = SendGrade {
        gate: None,
        revision: None,
        jobs,
        refusals: (0..788).map(|_| OnceLock::new()).collect(),
        free: Arc::new(Mutex::new(Vec::new())),
        loan: true,
        loans: 125..765,
        hold_known: 128,
        before_hold: BeforeHold::Rolling,
        replay: replay_pipeline::Insert::new(100..125, 547),
    };
    assert!(!tx.needs_copy());
    assert_eq!(tx.delivery(547, false), Delivery::Copy);
    tx.before_hold = BeforeHold::Copy;
    assert!(tx.needs_copy());
    tx.before_hold = BeforeHold::Planned;
    tx.hold_known = 110;
    assert!(tx.needs_copy());
    tx.hold_known = 90;
    assert!(!tx.needs_copy());
    tx.loan = false;
    assert!(tx.needs_copy());
}

#[test]
fn a_rolling_loan_on_a_held_picture_releases_its_spare_during_normal_delivery() {
    let mut c = Camera::new(0);
    let (jobs, rx) = sync_channel(2);
    let tx = SendGrade {
        gate: None,
        revision: None,
        jobs,
        refusals: (0..4).map(|_| OnceLock::new()).collect(),
        free: Arc::new(Mutex::new(
            (0..2).map(|_| Arc::new(vec![0xff; BYTES])).collect(),
        )),
        loan: true,
        loans: 2..765,
        hold_known: 2,
        before_hold: BeforeHold::Rolling,
        replay: replay_pipeline::Insert::new(0..2, 547),
    };
    let submit = |c: &mut Camera, i: usize| {
        c.copy(i);
        let delivery = tx.delivery(i, i >= 2);
        c.select(i + DELAY, true, None);
        tx.submit_at(c, i + DELAY, 100 + i as u64, i, delivery)
            .unwrap();
        rx.try_recv().unwrap()
    };
    let worker = submit(&mut c, 0);
    let original = worker.pixels.as_ptr();
    drop(submit(&mut c, 1));
    assert_eq!(c.early_pending, 2);
    drop(submit(&mut c, 2));
    assert_eq!(c.early_pending, 1);
    assert_eq!(worker.pixels[..4], Camera::tag(0, 0));
    drop(worker);
    drop(submit(&mut c, 3));
    assert_eq!((c.reclaimed, c.early_pending), (2, 0));
    assert_eq!(original, c.ring[0].as_ptr());
    assert_eq!(c.ring[0][..4], Camera::tag(0, 0));
    assert!(c.replacements[..2].iter().all(Option::is_none));
    assert!(c.replacements[2..4].iter().all(Option::is_some));
}

#[test]
fn drain_borrows_without_pinning_spares_when_capture_stops_wrapping() {
    let mut c = Camera::with_history(0, 4);
    let (jobs, rx) = sync_channel(1);
    let tx = SendGrade {
        gate: None,
        revision: None,
        jobs,
        refusals: Arc::new(std::array::from_fn::<_, 4, _>(|_| OnceLock::new())),
        free: Arc::new(Mutex::new(vec![Arc::new(vec![0xff; BYTES])])),
        loan: true,
        loans: 0..0,
        hold_known: 0,
        before_hold: BeforeHold::Planned,
        replay: None,
    };
    for i in 0..4 {
        c.copy(i);
        c.select(i + DELAY, tx.delivery(i, false) != Delivery::Copy, None);
        tx.submit(&mut c, i + DELAY, 100 + i as u64).unwrap();
        let job = rx.try_recv().unwrap();
        assert!(Arc::ptr_eq(&job.pixels, &c.ring[i]));
        let revision = job.clone();
        drop(job);
        assert_eq!(Arc::strong_count(&tx.free.lock().unwrap()[0]), 2);
        drop(revision);
        assert_eq!(Arc::strong_count(&tx.free.lock().unwrap()[0]), 1);
        assert!(c.replacements[i].is_none());
    }
}

#[test]
fn marked_prefix_reclaims_completed_loans_but_preserves_active_ones() {
    let replay = replay_pipeline::Insert::new(1..51, 547).unwrap();
    let (jobs, rx) = sync_channel(1);
    let tx = SendGrade {
        gate: None,
        revision: None,
        jobs,
        refusals: Arc::new(std::array::from_fn::<_, 3, _>(|_| OnceLock::new())),
        free: Arc::new(Mutex::new(vec![Arc::new(vec![0xff; BYTES])])),
        loan: true,
        loans: 51..865,
        hold_known: 15,
        before_hold: BeforeHold::Planned,
        replay: Some(replay),
    };
    let mut c = Camera::new(0);
    for i in 0..3 {
        c.copy(i);
    }
    assert_eq!(tx.delivery(0, false), Delivery::Early);
    assert_eq!(tx.delivery(1, false), Delivery::Copy);
    tx.submit(&mut c, DELAY, 100).unwrap();
    let loan = rx.try_recv().unwrap();
    let ptr = loan.pixels.as_ptr();
    c.select(DELAY + 1, false, None);
    tx.submit(&mut c, DELAY + 1, 101).unwrap();
    assert_eq!(tx.refusals[1].get(), Some(&Refusal::InputsHeld));
    assert_eq!(c.reclaimed, 0);
    drop(loan);
    c.select(DELAY + 2, false, None);
    tx.submit(&mut c, DELAY + 2, 102).unwrap();
    let copied = rx.try_recv().unwrap();
    assert_eq!(copied.pixels[..4], Camera::tag(2, 0));
    assert_eq!(c.reclaimed, 1);
    assert_eq!(c.ring[0].as_ptr(), ptr);
    assert_eq!(c.ring[0][..4], Camera::tag(0, 0));
    assert!(c.replacements[0].is_none());
}

#[test]
fn leased_grain_survives_wrap_and_cannot_be_reused_until_both_owners_release() {
    let mut c = Camera::new(0);
    c.copy(0);
    c.copy(1);
    let (jobs, rx) = sync_channel(1);
    let tx = SendGrade {
        gate: None,
        revision: None,
        jobs,
        refusals: Arc::new(std::array::from_fn::<_, 3, _>(|_| OnceLock::new())),
        free: Arc::new(Mutex::new(vec![Arc::new(vec![0xff; BYTES])])),
        loan: true,
        loans: 0..usize::MAX,
        hold_known: 0,
        before_hold: BeforeHold::Planned,
        replay: None,
    };
    let original = c.ring[0].as_ptr();
    tx.submit(&mut c, DELAY, 100).unwrap();
    let job = rx.try_recv().unwrap();
    assert_eq!(job.pixels.as_ptr(), original);
    assert_eq!(c.ring[0].as_ptr(), original);
    c.destination(0).fill(7);
    assert_ne!(c.ring[0].as_ptr(), original);
    assert_eq!(job.pixels[..4], Camera::tag(0, 0));
    tx.submit(&mut c, DELAY + 1, 101).unwrap();
    assert!(rx.try_recv().is_err());
    assert_eq!(tx.refusals[1].get(), Some(&Refusal::InputsHeld));
    drop(job);
    tx.submit(&mut c, DELAY + 1, 101).unwrap();
    drop(rx.try_recv().unwrap());
    // Completed before eviction: the second picture is still in history.
    tx.submit(&mut c, DELAY + 2, 102).unwrap();
    assert!(rx.try_recv().is_err());
    assert_eq!(tx.refusals[2].get(), Some(&Refusal::InputsHeld));
    assert_eq!(c.destination(1).as_ptr(), original);
    tx.submit(&mut c, DELAY + 2, 102).unwrap();
    assert_eq!(rx.try_recv().unwrap().source, 2);
}

impl Reference {
    fn rotation(&self) -> super::Rotation {
        self.gate.as_ref().map_or(self.rotation, |g| g.rotation())
    }
    fn new(
        mode: Mode<'_>,
        path: &Path,
        phase: super::Phase<'_>,
        range: std::ops::Range<usize>,
        gate: Option<Arc<super::recut::Gate>>,
    ) -> Result<Self> {
        let transform = clf::load(path)?;
        let outputs = reference_plan::Pictures::new(mode, phase, range, &transform)?;
        Ok(Self {
            transform,
            outputs,
            rotation: phase.rotation,
            gate,
            replay: phase.replay,
        })
    }

    fn check(&self, j: &Job, output: &[u8]) -> Result<()> {
        let visit = (j.source + DELAY) / super::CUT_INTERVAL;
        let expected_camera = match self.rotation() {
            super::Rotation::Edited(cut)
                if self
                    .replay
                    .is_some_and(|r| r.presentation().contains(&(j.source as u64))) =>
            {
                cut.angles()[usize::from(j.source as u64 >= cut.change())]
            }
            super::Rotation::Sequence(seq)
                if self
                    .replay
                    .is_some_and(|r| r.presentation().contains(&(j.source as u64))) =>
            {
                let [(at, b), (next, c)] = *seq.changes();
                if (j.source as u64) < at {
                    seq.first()
                } else if (j.source as u64) < next {
                    b
                } else {
                    c
                }
            }
            super::Rotation::All | super::Rotation::Edited(_) | super::Rotation::Sequence(_) => {
                (visit % 4) * 2 + (visit / 4) % 2
            }
            super::Rotation::Ab => visit % 2,
            super::Rotation::Cd => 2 + visit % 2,
            super::Rotation::Ef => 4 + visit % 2,
            super::Rotation::Gh => 6 + visit % 2,
        };
        ensure!(j.angle == expected_camera, "wrong camera at cut");
        let media = self
            .replay
            .and_then(|r| r.timestamp(j.source as u64))
            .map(usize::try_from)
            .transpose()?
            .unwrap_or(j.source);
        let (_, expected) = self.outputs.get(expected_camera, media)?;
        ensure!(
            crate::rows::matches(output, expected, ROW_BYTES),
            "graded body mismatch"
        );
        // The synthetic time stamp changes the edge rows on every turn.
        let mut edge = [0; ROW_BYTES];
        for start in [0, BYTES - ROW_BYTES] {
            let range = start..start + ROW_BYTES;
            self.transform.row(&j.pixels[range.clone()], &mut edge)?;
            ensure!(output[range] == edge, "graded edge mismatch");
        }
        Ok(())
    }
}

/// Offsets from this picture's scheduled delayed read. A single
/// observation includes queueing, render and verification/handoff.
#[derive(serde::Serialize)]
struct Completion {
    #[serde(skip)]
    cached: bool,
    #[serde(skip)]
    shared_from: Option<usize>,
    #[serde(skip)]
    copy_cpu_us: u64,
    alternate: bool,
    source: usize,
    camera: usize,
    worker: usize,
    submitted_us: u64,
    started_us: u64,
    rendered_us: u64,
    finish_us: u64,
    render_cpu_us: u64,
    sleep_us: u64,
}

struct Completions {
    drafts: Vec<revision::Draft>,
    graded: Vec<Completion>,
    declined: Vec<(usize, u64)>,
}
impl Completions {
    fn finish_draft(
        &mut self,
        job: &Job,
        output: &mut Vec<u8>,
        worker: &Worker<'_>,
        rows: usize,
        rendered_us: u64,
        cpu_us: u64,
    ) -> Result<()> {
        let finish_us = if rows < BYTES / ROW_BYTES {
            ensure!(worker.cancel.is_some(), "incomplete draft");
            rendered_us
        } else {
            worker.reference.base.check(job, output)?;
            worker.offer(job, output)?
        };
        self.drafts.push(revision::Draft {
            source: job.source,
            finish_us,
            rows,
            cpu_us,
        });
        Ok(())
    }
    fn process(
        &mut self,
        job: &Job,
        output: &mut Vec<u8>,
        quiet: &mut quiet::Quiet,
        worker: &Worker<'_>,
        batch: &mut repeats::Batch,
    ) -> Result<()> {
        let started_us = publication_offset_us(job.released)?;
        // Admission applies to the final request once, never to the old
        // draft as well. Its deadline and missing result stand.
        if !job.draft && worker.decline(started_us) {
            self.declined.push((job.source, started_us));
            return Ok(());
        }
        let (reference, alternate) = if job.draft {
            (&worker.reference.base, false)
        } else {
            worker.reference.select(job.source)
        };
        let leader = match worker
            .reference
            .groups
            .as_ref()
            .map(|groups| groups.admit(job, alternate))
        {
            Some(repeats::Admission::Joined) => return Ok(()),
            Some(repeats::Admission::Saved(from, pixels)) => {
                return batch.reuse(job, from, pixels, output, worker, self);
            }
            Some(repeats::Admission::Lead(leader)) => Some(leader),
            _ => None,
        };
        let before = quiet.elapsed;
        let cpu = super::thread_us();
        let rows = quiet.render(
            &reference.transform,
            &job.pixels,
            output,
            worker.quiet_us,
            job.released,
            if job.draft { worker.cancel } else { None },
        )?;
        let render_cpu_us = super::thread_us().saturating_sub(cpu);
        let rendered_us = publication_offset_us(job.released)?;
        if job.draft {
            return self.finish_draft(job, output, worker, rows, rendered_us, render_cpu_us);
        }
        ensure!(rows == BYTES / ROW_BYTES, "incomplete final render");
        worker.reference.verify(job, output, alternate)?;
        let copy_cpu_us = leader.map_or(0, |lead| batch.save(lead, output));
        let finish_us = worker.offer(job, output)?;
        ensure!(
            job.submitted_us <= started_us && started_us <= rendered_us && rendered_us <= finish_us,
            "TAI moved backwards during grade"
        );
        self.graded.push(Completion {
            cached: false,
            shared_from: None,
            copy_cpu_us,
            alternate,
            source: job.source,
            camera: job.angle,
            worker: worker.lane,
            submitted_us: job.submitted_us,
            started_us,
            rendered_us,
            finish_us,
            render_cpu_us,
            sleep_us: u64::try_from(quiet.elapsed.saturating_sub(before).as_micros())?,
        });
        batch.finish(job.source, output, worker, self)
    }
    fn start(count: usize, inherited: i32, nice: i32, cpu: Option<usize>) -> Result<Self> {
        super::pin(cpu)?;
        // Linux nice is per thread. Only reduce priority here, never
        // in the thread that creates capture and publication workers.
        if nice != 0 {
            rustix::process::nice(nice)?;
            ensure!(
                rustix::process::getpriority_process(None)? == inherited + nice,
                "unexpected grade priority"
            );
        }
        Ok(Self {
            drafts: Vec::with_capacity(super::super::MAX_GRADE_LEAD),
            graded: Vec::with_capacity(count),
            declined: Vec::with_capacity(count),
        })
    }
}
struct Worker<'a> {
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
    lane: usize,
    budget_us: u64,
    reserve_us: u64,
    quiet_us: u64,
    reference: &'a Looks,
    results: Option<&'a Results>,
}

impl Worker<'_> {
    fn offer(&self, job: &Job, output: &mut Vec<u8>) -> Result<u64> {
        match self.results {
            Some(slots) => slots.offer(job, output),
            None => publication_offset_us(job.released),
        }
    }
    fn decline(&self, started_us: u64) -> bool {
        self.reserve_us != 0 && started_us >= self.budget_us - self.reserve_us
    }
}
pub(super) struct Pool {
    recut: Option<super::recut::Receipt>,
    monitor: Option<return_feed::Ready>,
    output: Option<loopback::Ready>,
    proof: Option<proof::Proof>,
    decision: Option<Decision>,
    cpus: Option<Vec<usize>>,
    lead: usize,
    nice: i32,
    pub submit: SendGrade,
    workers: Vec<GradeThread>,
    quiet_us: u64,
    reserve_us: u64,
    reference: Arc<Looks>,
    results: Option<(Arc<Results>, super::OutputTiming)>,
    programme: Option<serde_json::Value>,
}

impl super::GradeConfig<'_> {
    fn monitor(
        &self,
        mode: Mode<'_>,
        frames: usize,
        replay: Option<replay_pipeline::Insert>,
    ) -> Result<Option<return_feed::Ready>> {
        let images = replay.filter(|_| self.proof.is_some());
        self.return_us
            .map(|us| return_feed::Ready::new(mode, us, frames, images))
            .transpose()
    }
    fn inherited_priority(&self) -> Result<i32> {
        let inherited = rustix::process::getpriority_process(None)?;
        super::check_cpus(self.cpus.as_deref())?;
        ensure!(
            inherited + self.nice <= 19,
            "grade nice increment exceeds Linux limit"
        );
        Ok(inherited)
    }
}

impl Looks {
    fn replay_report(&self, rows: &[Completion]) -> serde_json::Value {
        let replay = self.base.replay;
        let slow = replay.filter(|r| r.speed().repeats() > 1);
        let work = slow.map(|r| {
            let mut work = rows
                .iter()
                .filter(|row| r.presentation().contains(&(row.source as u64)))
                .map(|row| (row.source, row.render_cpu_us))
                .collect::<Vec<_>>();
            work.sort_unstable();
            work
        });
        serde_json::json!({
            "replay_len":replay.map(|r|super::recorded(r).len()),
            "replay_repeats":slow.map(|r|r.speed().repeats()),
            "slow_section":slow.and_then(replay_pipeline::Insert::section),
            "replay_work":work,
            "shared_grades":self.groups.as_ref().map(|_|repeats::receipts(rows)),
            "cached_grades":self.groups.as_ref().and_then(|g|g.cached(rows)),
            "repeat_copy_cpu_us":self.groups.as_ref().map(|_|rows.iter().map(|row|row.copy_cpu_us).sum::<u64>()),
            "replay_cut":replay.zip(self.base.rotation().edit()).map(|(r,(a,t,b))|(r.presentation().start,a,t,b)),
            "second_cut":self.base.rotation().second_cut(),
        })
    }
}

type GradeThread = JoinHandle<Result<(Completions, quiet::Quiet)>>;

impl Pool {
    pub fn new(
        mode: Mode<'_>,
        count: usize,
        config: super::GradeConfig<'_>,
        phase: super::Phase<'_>,
    ) -> Result<Self> {
        let (lead, quiet_us, reserve_us, nice) =
            (config.lead, config.quiet_us, config.reserve_us, config.nice);
        let inherited = config.inherited_priority()?;
        let monitor = config.monitor(mode, count - DELAY, phase.replay)?;
        let output = config
            .programme
            .map(|_| loopback::Ready::new(count - DELAY, phase.prefault_hq))
            .transpose()?;
        let proof = config
            .proof
            .map(|i| proof::Proof::new(i, count - DELAY))
            .transpose()?;
        let revision = Revision::new(&config)?.map(Arc::new);
        let results = config.programme.map(|_| Arc::new(Results::new(lead)));
        let reference = Arc::new(Looks::new(mode, count - DELAY, &config, phase)?);
        let (jobs, rx) = sync_channel::<Job>(lead);
        let free = (0..lead).map(|_| Arc::new(vec![0xff; BYTES])).collect();
        let workers = Self::start_workers(
            &config, count, inherited, rx, &reference, &results, &revision,
        )?;
        Ok(Self {
            output,
            monitor,
            proof,
            decision: None,
            recut: None,
            cpus: config.cpus,
            lead,
            nice,
            submit: SendGrade {
                gate: reference.base.gate.clone(),
                revision,
                loan: config.loan,
                loans: phase.mark().end..count - DELAY - phase.extra,
                hold_known: (phase.mark().end + phase.mark_after)
                    .saturating_sub(1 + DELAY + phase.extra),
                before_hold: if phase.rolling_loans {
                    BeforeHold::Rolling
                } else if phase.mark_after > 0 {
                    BeforeHold::Copy
                } else {
                    BeforeHold::Planned
                },
                replay: phase.replay,
                jobs,
                refusals: (DELAY..count).map(|_| OnceLock::new()).collect(),
                free: Arc::new(Mutex::new(free)),
            },
            workers,
            quiet_us,
            reserve_us,
            reference,
            results: results.zip(config.programme),
            programme: None,
        })
    }

    fn start_workers(
        config: &super::GradeConfig<'_>,
        count: usize,
        inherited: i32,
        rx: std::sync::mpsc::Receiver<Job>,
        reference: &Arc<Looks>,
        results: &Option<Arc<Results>>,
        revision: &Option<Arc<Revision>>,
    ) -> Result<Vec<GradeThread>> {
        let (lead, quiet_us, reserve_us, nice) =
            (config.lead, config.quiet_us, config.reserve_us, config.nice);
        let rx = Arc::new(Mutex::new(rx));
        let mut workers = Vec::new();
        let (ready, started) = sync_channel(config.lanes);
        for lane in 0..config.lanes {
            let ready = ready.clone();
            let cpu = config.cpus.as_ref().map(|ids| ids[lane]);
            let rx = rx.clone();
            let reference = reference.clone();
            let results = results.clone();
            let revision = revision.clone();
            workers.push(thread::spawn(move || -> Result<_> {
                let mut completed = match Completions::start(count, inherited, nice, cpu) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ready.send(Err(e.context(format!("grade worker {lane}"))));
                        anyhow::bail!("grade startup failed");
                    }
                };
                let mut output = vec![0xff; BYTES];
                let mut quiet = quiet::Quiet::default();
                let mut batch = repeats::Batch::new(reference.groups.is_some());
                // Report readiness before taking the shared job receiver.
                // An affinity or priority error must prevent epoch selection.
                ready
                    .send(Ok(()))
                    .map_err(|_| anyhow::anyhow!("grade startup cancelled"))?;
                drop(ready);
                let worker = Worker {
                    cancel: revision.as_ref().and_then(|r| r.cancel_flag()),
                    lane,
                    budget_us: lead as u64 * 20_000,
                    reserve_us,
                    quiet_us,
                    reference: &reference,
                    results: results.as_deref(),
                };
                loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok(job) = job else { break };
                    completed.process(&job, &mut output, &mut quiet, &worker, &mut batch)?;
                }
                Ok((completed, quiet))
            }));
        }
        drop(ready);
        for _ in &workers {
            started
                .recv()
                .context("grade worker failed during setup")??;
        }
        Ok(workers)
    }

    pub fn play(&mut self, base: u64, lag: u64, count: usize) -> Result<()> {
        if let Some((r, timing)) = &self.results {
            let preroll = lag + (DELAY + r.0.len() - 1) as u64;
            let output = self
                .output
                .take()
                .context("programme already started")?
                .start(preroll, Some(base))?;
            let tx = &self.submit;
            let output_base = output.first;
            thread::scope(|s| -> Result<()> {
                let choice = tx
                    .gate
                    .as_ref()
                    .map(|g| s.spawn(move || g.decide(base + lag + DELAY as u64, output_base)));
                let edit = tx.revision.as_ref().map(|revision| {
                    s.spawn(move || revision.decide(tx, base + lag + DELAY as u64))
                });
                let monitor = self.monitor.take().map(|m| (m, self.reference.as_ref()));
                self.programme =
                    Some(r.play(output, count, *timing, self.proof.as_mut(), monitor)?);
                if let Some(edit) = edit {
                    self.decision = Some(
                        edit.join()
                            .map_err(|_| anyhow::anyhow!("revision panicked"))??,
                    );
                }
                if let Some(choice) = choice {
                    self.recut = Some(
                        choice
                            .join()
                            .map_err(|_| anyhow::anyhow!("recut panicked"))??,
                    );
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn finish(
        mut self,
        count: usize,
        loan_mask: u8,
        reclaimed: usize,
    ) -> Result<(bool, serde_json::Value)> {
        let budget = self.lead as u64 * 20_000;
        let rotation = self.reference.base.rotation();
        let routes = self.submit.routes(loan_mask, rotation);
        drop(self.submit.jobs);
        let mut results = vec![None; count - DELAY];
        let lanes = self.workers.len();
        let mut sleeps = 0;
        let mut paused_us = 0;
        let mut declined = Vec::new();
        let mut slowest = Vec::with_capacity(results.len());
        let mut verified_by_camera = [0usize; CAMERAS];
        let mut alternate = 0;
        let mut drafts = Vec::new();
        for worker in self.workers {
            let (completed, quiet) = worker
                .join()
                .map_err(|_| anyhow::anyhow!("grade panicked"))??;
            sleeps += quiet.sleeps;
            paused_us += quiet.elapsed.as_micros();
            declined.extend(completed.declined);
            drafts.extend(completed.drafts);
            for row in completed.graded {
                alternate += usize::from(row.alternate);
                verified_by_camera[row.camera] += 1;
                ensure!(
                    results[row.source].replace(row.finish_us).is_none(),
                    "duplicate grade"
                );
                slowest.push(row);
            }
        }
        proof::attach(self.proof, self.programme.as_mut())?;
        declined.sort_unstable();
        let (declined, declined_at_us): (Vec<_>, Vec<_>) = declined.into_iter().unzip();
        drafts.sort_unstable_by_key(|r| r.source);
        let revision = self
            .decision
            .map(|d| d.report(&drafts, &results))
            .transpose()?;
        let refused = refused_jobs(&self.submit.refusals);
        let count = |kind| submitted(&results, &declined, &drafts, |i| routes(i) == kind);
        let mut replay = self.reference.replay_report(&slowest);
        slowest.sort_unstable_by_key(|r| (std::cmp::Reverse(r.finish_us), r.source));
        slowest.truncate(32);
        let (missing, late) = failed_jobs(&results, budget);
        let n = results.len() - missing.len();
        let timely = output_timely(self.recut.as_ref(), self.programme.as_ref());
        let mut report = serde_json::json!({
            "process_list":self.reference.base.transform.id,"workers":lanes,"input_slots":self.lead,
            "look":self.reference.report(alternate),
            "reference_pictures":[self.reference.base.outputs.count,self.reference.insert.as_ref().map_or(0,|(_,look)|look.outputs.count)],
            "revision":revision,
            "worker_cpus":self.cpus,
            "refused":refused,
            "camera_cycle":rotation.cycle(),"recut":self.recut,
            "verified_by_camera":verified_by_camera,
            "slowest_jobs":slowest,
            "loan":self.submit.loan,"loaned":count(Delivery::Replace),"immutable":count(Delivery::Immutable),
            "early_loans":count(Delivery::Early),"reclaimed":reclaimed,
            "quiet_us":self.quiet_us,"worker_sleeps":sleeps,"total_sleep_us":paused_us,
            "reserve_us":self.reserve_us,"declined":declined,"nice_increment":self.nice,
            "declined_at_us":declined_at_us,
            "verified":n,"budget_us":budget,"missing":missing,"late":late,"programme":self.programme,
            "finish_us":finish_times(&results)
        });
        report
            .as_object_mut()
            .unwrap()
            .append(replay.as_object_mut().unwrap());
        Ok((missing.is_empty() && late.is_empty() && timely, report))
    }
}

fn output_timely(
    recut: Option<&super::recut::Receipt>,
    programme: Option<&serde_json::Value>,
) -> bool {
    recut.is_none_or(super::recut::Receipt::timely) && programme.is_none_or(return_feed::clean)
}

fn finish_times(results: &[Option<u64>]) -> serde_json::Value {
    let mut times: Vec<_> = results.iter().flatten().copied().collect();
    times.sort_unstable();
    let n = times.len();
    serde_json::json!({"median":times.get(n/2),"p95":times.get((95*n).div_ceil(100).saturating_sub(1)),"max":times.last(),"samples":results})
}

fn submitted(
    results: &[Option<u64>],
    declined: &[usize],
    drafts: &[revision::Draft],
    lent: impl Fn(usize) -> bool,
) -> usize {
    results
        .iter()
        .enumerate()
        .filter(|(i, _)| lent(*i))
        .filter(|(i, t)| {
            t.is_some()
                || declined.binary_search(i).is_ok()
                || drafts.binary_search_by_key(i, |r| r.source).is_ok()
        })
        .count()
}

fn refused_jobs(refusals: &[OnceLock<Refusal>]) -> Vec<(usize, Refusal)> {
    refusals
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.get().copied().map(|cause| (i, cause)))
        .collect()
}

fn failed_jobs(results: &[Option<u64>], budget: u64) -> (Vec<usize>, Vec<usize>) {
    let mut missing = Vec::new();
    let mut late = Vec::new();
    for (i, t) in results.iter().enumerate() {
        match t {
            Some(v) if *v >= budget => late.push(i),
            None => missing.push(i),
            _ => (),
        }
    }
    (missing, late)
}
