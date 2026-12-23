//! Re-read every protected angle after a complete ring rotation. Keep
//! these checks separate from the selected Programme and partner reads.
use super::{BYTES, CAMERAS, DELAY, Input, Phase, publication_offset_us, verify_slot};
use anyhow::{Context, Result, ensure};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Plan {
    first: usize,
    stride: usize,
    start: usize,
    length: usize,
}

impl Plan {
    pub(super) fn new(phase: Phase<'_>) -> Result<Self> {
        let insert = phase.replay.context("mark audit requires replay")?;
        let mark = phase.mark();
        let first = mark.end + phase.slots();
        let entry = insert.presentation().start;
        let limit = entry + (DELAY + phase.extra) as u64;
        let limit = phase.proposal.map_or(limit, |p| {
            limit.min((p.first_change + (DELAY + phase.extra) as u64).saturating_sub(p.notice))
        });
        // Spread across cameras where time permits. The last check must
        // finish before either the decision request or the first dispatch.
        let stride = [8, 4, 2, 1]
            .into_iter()
            .find(|&n| (first + n * mark.len()) as u64 <= limit)
            .context("no time for a full mark audit before dispatch")?;
        Ok(Self {
            first,
            stride,
            start: mark.start,
            length: mark.len(),
        })
    }

    fn source(self, tick: usize, id: usize) -> Option<usize> {
        let delta = tick.checked_sub(self.first)?;
        (delta < self.length * self.stride && delta % self.stride == id % self.stride)
            .then_some(self.start + delta / self.stride)
    }
}

#[derive(Default)]
pub(super) struct Checks(Vec<(usize, usize, u64, u64)>);

impl Checks {
    pub(super) fn reserve(&mut self, plan: Plan, width: usize) {
        self.0.reserve_exact(width * plan.length);
    }
    pub(super) fn merge(&mut self, other: Self) {
        self.0.extend(other.0);
    }
    pub(super) fn check(
        &mut self,
        plan: Plan,
        input: &mut Input,
        tick: usize,
        release: u64,
        grade: Option<&super::grade::SendGrade>,
    ) -> Result<()> {
        let id = input.camera.id;
        let Some(source) = plan.source(tick, id) else {
            return Ok(());
        };
        if !input.index.marked() {
            return Ok(());
        }
        let begin = publication_offset_us(release)?;
        let reference = &input.reference[source % input.reference.len()];
        let found = verify_slot(
            &mut input.index,
            &input.camera,
            source,
            tick,
            reference,
            |_| Ok(()),
        )?;
        ensure!(found, "protected mark disappeared at {id}/{source}");
        let finish = publication_offset_us(release)?;
        ensure!(begin <= finish, "TAI moved backwards during mark audit");
        self.0.push((tick, id, begin, finish));
        if source + 1 == plan.start + plan.length
            && let Some(gate) = grade.and_then(|g| g.gate.as_ref())
        {
            gate.confirm(id);
        }
        Ok(())
    }
    pub(super) fn report(mut self, plan: Plan, held: u8) -> Result<serde_json::Value> {
        self.0.sort_unstable();
        let mut counts = [0; CAMERAS];
        for &(tick, id, _, _) in &self.0 {
            ensure!(
                held & (1 << id) != 0 && plan.source(tick, id) == Some(plan.start + counts[id]),
                "unexpected mark audit"
            );
            counts[id] += 1;
        }
        ensure!(
            self.0.len() == plan.length * held.count_ones() as usize,
            "incomplete mark audit"
        );
        Ok(serde_json::json!({"first":plan.first,"stride":plan.stride,
            "verified_bytes":self.0.len()*BYTES,"checks":self.0}))
    }
}

#[test]
fn check_after_wrap_and_finish_before_dispatch_or_earlier_request() {
    use super::{Rotation, recut::Proposal};
    let clip = super::insert("600:100:50", 800, 53).unwrap();
    let mut phase = Phase {
        replay: Some(clip),
        extra: 23,
        ..Default::default()
    };
    let plan = Plan::new(phase).unwrap();
    assert_eq!((plan.first, plan.stride), (239, 4));
    let old = Rotation::Edited(replay_pipeline::AngleCut::new(clip, [0, 1], 10).unwrap());
    let mut proposal = Proposal::parse("C:10:B:1", old, clip).unwrap();
    // Dispatch 582. A request at 339 leaves exactly 100 turns.
    for (notice, expected) in [(243, 2), (244, 1), (250, 1)] {
        proposal.notice = notice;
        phase.proposal = Some(proposal);
        assert_eq!(Plan::new(phase).unwrap().stride, expected);
    }
    assert!(Plan::new(Phase::default()).is_err());
}

#[test]
fn sweep_visits_each_held_original_once_and_rejects_missing_or_duplicate_checks() {
    let plan = Plan {
        first: 180,
        stride: 4,
        start: 105,
        length: 25,
    };
    let mut checks = Checks::default();
    checks.reserve(plan, CAMERAS);
    for tick in 0..300 {
        for id in 0..CAMERAS {
            if let Some(source) = plan.source(tick, id) {
                assert_eq!(tick, 180 + (source - 105) * 4 + id % 4);
                if id != 3 {
                    checks.0.push((tick, id, 1000, 2000));
                }
            }
        }
    }
    assert!(Checks(checks.0.clone()).report(plan, 255).is_err());
    let mut duplicate = Checks(checks.0.clone());
    duplicate.0[1] = duplicate.0[0];
    assert!(duplicate.report(plan, 247).is_err());
    assert_eq!(
        checks.report(plan, 247).unwrap()["verified_bytes"],
        175 * BYTES
    );
}
