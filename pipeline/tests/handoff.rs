use replay_engine::residency::{Requirement, Residency, Window};
use replay_pipeline::{Budget, Decision, Pair, Refusal};

const A: Pair = Pair {
    source: 1,
    proxy: 2,
    production: 3,
};
const CUT: Decision = Decision {
    source: 1,
    timestamp: 100,
    presentation: 600,
    transform: 7,
    revision: 4,
};
const BUDGET: Budget = Budget {
    read: 2,
    process: 3,
    publish: 1,
    eager: 2,
};

#[test]
fn read_ahead_is_bounded_even_with_ten_seconds_of_delay() {
    let plan = BUDGET.plan(101, A, CUT).unwrap();
    assert_eq!(plan.proxy.timestamp, plan.production.timestamp);
    assert_eq!((plan.proxy.flow, plan.production.flow), (2, 3));
    let mut store = Residency::new(16);
    let write = store.capture(plan.production.timestamp).unwrap();
    store.complete(write.buffer, true);
    store
        .replace(&[Requirement {
            source: plan.production.timestamp,
            window: Window {
                earliest: plan.earliest,
                deadline: Some(plan.delivery),
                expiry: plan.expiry,
            },
        }])
        .unwrap();
    store.advance_to(591);
    assert!(store.prefetch().is_none());
    store.advance_to(592);
    let read = store.prefetch().unwrap();
    store.advance_to(596);
    assert_eq!(store.backlog().due, 1);
    store.complete(read.buffer, true);
    store.advance_to(598);
    assert_eq!(store.ready(100), Some(read.buffer));
    store.advance_to(599);
    assert_eq!(store.ready(100), None);
    assert_eq!(plan.render_by, CUT.presentation - 1);
    store.assert_consistent();
}

#[test]
fn last_safe_edit_gets_no_speculative_lead() {
    let last = BUDGET.plan(594, A, CUT).unwrap();
    assert_eq!(last.earliest, last.latest_dispatch);
    assert_eq!(BUDGET.plan(595, A, CUT), Err(Refusal::Late));
    assert_eq!(
        BUDGET.plan(
            0,
            A,
            Decision {
                presentation: 5,
                ..CUT
            }
        ),
        Err(Refusal::Late)
    );
    assert_eq!(
        BUDGET.plan(0, Pair { production: 2, ..A }, CUT),
        Err(Refusal::Identity)
    );
    assert_eq!(
        BUDGET.plan(0, A, Decision { source: 9, ..CUT }),
        Err(Refusal::Identity)
    );
}
