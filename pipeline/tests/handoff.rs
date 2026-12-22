use replay_engine::residency::{Requirement, Residency, Window};
use replay_pipeline::{Budget, Decision, Pair, Refusal};

fn held_sequence() -> (Residency, Vec<Requirement>) {
    use replay_engine::residency::{Hold, WRITES};
    let mut store = Residency::new(32 + WRITES);
    let mut requirements = vec![];
    for source in 100..132 {
        let write = store.capture(source).unwrap();
        store.complete(write.buffer, true);
        let plan = Budget {
            eager: 20,
            ..BUDGET
        }
        .plan(
            150,
            A,
            Decision {
                timestamp: source,
                presentation: source + 500,
                ..CUT
            },
        )
        .unwrap();
        requirements.push(Requirement {
            source,
            window: Window {
                earliest: plan.earliest,
                deadline: Some(plan.delivery),
                expiry: plan.expiry,
            },
        });
    }
    store
        .hold(Hold {
            start: 100,
            end: 132,
            until: 635,
        })
        .unwrap();
    store.replace(&requirements).unwrap();
    (store, requirements)
}

#[test]
fn returning_consumed_inputs_preserves_eager_lead_and_disk_recut() {
    use replay_engine::residency::READS;
    // One consumer, one Grain per tick, two ticks from dispatch to CQE.
    // The processing layer can drop a demand as soon as its private copy
    // is independent. Disk protection must survive a later grade change.
    let run = |release: bool| {
        let (mut store, requirements) = held_sequence();
        let mut pending = [None; 2];
        let mut lead = Vec::new();
        for tick in 574..=631 {
            store.advance_to(tick);
            let lane = usize::try_from(tick % 2).unwrap();
            if let Some(buffer) = pending[lane].take() {
                let read = store.complete(buffer, true);
                assert_eq!(store.ready(read.source), Some(buffer));
                lead.push(
                    read.window
                        .unwrap()
                        .deadline
                        .unwrap()
                        .checked_sub(tick)
                        .unwrap(),
                );
                if release {
                    store.replace(&requirements[lead.len()..]).unwrap();
                    assert!(store.ready(read.source).is_none());
                }
            }
            pending[lane] = store.prefetch().map(|read| read.buffer);
            // Continue rolling well beyond the available unprotected cells.
            let capture = store.capture(tick).unwrap();
            store.complete(capture.buffer, true);
            store.assert_consistent();
        }
        assert!(store.recorded(100..132));
        store
            .replace(&[Requirement {
                source: 100,
                window: Window {
                    earliest: 631,
                    deadline: Some(633),
                    expiry: 634,
                },
            }])
            .unwrap();
        let recut = store.prefetch().unwrap();
        assert_eq!(recut.source, 100);
        store.advance_to(633);
        store.complete(recut.buffer, true);
        assert_eq!(store.ready(100), Some(recut.buffer));
        store.advance_to(635);
        assert!(store.holds().is_empty());
        store.assert_consistent();
        lead
    };
    let retained = run(false);
    assert_eq!(retained.len(), 32);
    assert_eq!(&retained[..READS], &[20; READS]);
    assert_eq!(&retained[READS..], &[3; 32 - READS]);
    assert_eq!(run(true), vec![20; 32]);
}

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
