//! One clocked look decision. Hold only HQ inputs already dispatched
//! inside the affected interval. Capture never waits for the edit.
use super::{Job, Refusal, SendGrade, publication_offset_us};
use anyhow::{Result, ensure};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
enum Pending {
    #[default]
    Waiting,
    Held(Job),
    Revised,
}

pub(super) struct Revision {
    cancel: bool,
    start: usize,
    after: usize,
    end: usize,
    decided: AtomicBool,
    pending: Vec<Mutex<Pending>>,
}

impl Revision {
    pub fn new(config: &super::super::GradeConfig<'_>) -> Result<Option<Self>> {
        let Some(after) = config.revise_after else {
            return Ok(None);
        };
        let Some((range, _)) = &config.look else {
            anyhow::bail!("a revision needs --look")
        };
        ensure!(
            config.programme.is_some() && (1..config.lead).contains(&after),
            "revision requires programme and 0 < after < lead"
        );
        Ok(Some(Self {
            cancel: config.cancel_drafts,
            start: range.start,
            after,
            end: range.end,
            decided: AtomicBool::new(false),
            pending: (0..after.min(range.len()))
                .map(|_| Mutex::default())
                .collect(),
        }))
    }

    pub fn cancel_flag(&self) -> Option<&AtomicBool> {
        self.cancel.then_some(&self.decided)
    }

    // A capture that reaches dispatch after its revision goes straight
    // to the final look. The decision and insertion into the queue are
    // serialised only for that source, with no waiting on the producer.
    pub fn submit(&self, tx: &SendGrade, mut job: Job) -> Result<()> {
        if !(self.start..self.end).contains(&job.source) || self.decided.load(Ordering::Acquire) {
            return tx.enqueue(job);
        }
        let Some(cell) = self.pending.get(job.source - self.start) else {
            // A source released on or after the intended edit tick must
            // not see a decision that has not actually been taken.
            return tx.refuse(job.source, Refusal::DecisionLate);
        };
        let Ok(mut state) = cell.try_lock() else {
            return tx.refuse(job.source, Refusal::PoolBusy);
        };
        if matches!(*state, Pending::Revised) {
            return tx.enqueue(job);
        }
        ensure!(matches!(*state, Pending::Waiting), "duplicate pending look");
        job.draft = true;
        let held = job.clone();
        tx.enqueue(job)?;
        if tx.refusals[held.source].get().is_none() {
            *state = Pending::Held(held);
        }
        Ok(())
    }

    pub fn decide(&self, tx: &SendGrade, read_base: u64) -> Result<Decision> {
        let tick = read_base + (self.start + self.after) as u64;
        let reused = Vec::with_capacity(self.pending.len());
        super::super::wake(tick, 0)?;
        let mut decision = Decision {
            cancel: self.cancel,
            after: self.after,
            offset_us: publication_offset_us(tick)?,
            reused,
        };
        self.decided.store(true, Ordering::Release);
        for cell in &self.pending {
            let old = std::mem::replace(&mut *cell.lock().unwrap(), Pending::Revised);
            if let Pending::Held(mut job) = old {
                job.draft = false;
                job.submitted_us = publication_offset_us(job.released)?;
                decision.reused.push((job.source, job.submitted_us));
                tx.enqueue(job)?;
            }
        }
        Ok(decision)
    }
}

pub(super) struct Decision {
    cancel: bool,
    after: usize,
    offset_us: u64,
    reused: Vec<(usize, u64)>,
}

pub(super) struct Draft {
    pub source: usize,
    pub finish_us: u64,
    pub rows: usize,
    pub cpu_us: u64,
}

impl Decision {
    pub fn report(self, drafts: &[Draft], results: &[Option<u64>]) -> Result<serde_json::Value> {
        ensure!(drafts.len() == self.reused.len(), "missing draft grade");
        let mut jobs = Vec::with_capacity(drafts.len());
        let mut work = Vec::with_capacity(drafts.len());
        for (&(source, submit), draft) in self.reused.iter().zip(drafts) {
            ensure!(
                source == draft.source && results[source].is_none_or(|t| submit <= t),
                "revision source or clock mismatch"
            );
            jobs.push((source, draft.finish_us, submit));
            work.push((source, draft.rows, draft.cpu_us));
        }
        Ok(
            serde_json::json!({"after":self.after,"offset_us":self.offset_us,"reused":jobs,
            "cancel_drafts":self.cancel,"draft_work":work}),
        )
    }
}

#[test]
fn only_the_affected_prefix_is_pinned_and_a_full_queue_does_not_retain_input() {
    use std::sync::{Arc, OnceLock, mpsc::sync_channel};
    let revision = Revision {
        cancel: true,
        start: 1,
        after: 2,
        end: 4,
        decided: AtomicBool::new(false),
        pending: vec![Mutex::default(), Mutex::default()],
    };
    let (jobs, rx) = sync_channel(1);
    let tx = SendGrade {
        gate: None,
        loans: 0..usize::MAX,
        hold_known: 0,
        before_hold: super::BeforeHold::Planned,
        replay: None,
        revision: None,
        loan: true,
        jobs,
        free: Arc::new(Mutex::default()),
        refusals: Arc::new(std::array::from_fn::<_, 5, _>(|_| OnceLock::new())),
    };
    let pixels = Arc::new(vec![7]);
    let job = |source| Job {
        _permit: None,
        draft: false,
        source,
        released: 123,
        submitted_us: 0,
        angle: 0,
        pixels: pixels.clone(),
    };
    revision.submit(&tx, job(0)).unwrap();
    assert!(!rx.recv().unwrap().draft);
    assert_eq!(Arc::strong_count(&pixels), 1);
    revision.submit(&tx, job(1)).unwrap();
    revision.submit(&tx, job(2)).unwrap();
    assert_eq!(tx.refusals[2].get(), Some(&Refusal::QueueFull));
    assert!(rx.recv().unwrap().draft);
    assert_eq!(Arc::strong_count(&pixels), 2);
    revision.submit(&tx, job(3)).unwrap();
    assert_eq!(tx.refusals[3].get(), Some(&Refusal::DecisionLate));
    revision.decided.store(true, Ordering::Release);
    revision.submit(&tx, job(4)).unwrap();
    assert!(!rx.recv().unwrap().draft);
    drop(revision);
    assert_eq!(Arc::strong_count(&pixels), 1);
}
