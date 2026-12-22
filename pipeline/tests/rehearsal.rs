use replay_pipeline::{
    Refusal,
    rehearsal::{CUT, Change, FRAMES, Scenario},
};

#[test]
fn spare_capacity_rebuilds_lead_between_stalls_without_speeding_up_output() {
    let two = Scenario::default();
    let one = Scenario { lanes: 1, ..two };
    let just_in_time = Scenario { ahead: 0, ..two };
    let fast = two.run().unwrap();
    assert_eq!(fast.misses, 0);
    assert_eq!(one.run().unwrap().misses, 4);
    assert_eq!(just_in_time.run().unwrap().misses, 24);
    assert_eq!(fast.peak_ready, 20);
    assert!(fast.invalidated > 0);
    assert_eq!(fast.frames.len(), FRAMES);
    for (i, frame) in fast.frames.iter().enumerate() {
        assert_eq!(frame.plan.decision.presentation, 500 + i as u64);
        assert_eq!(frame.plan.production.flow, if i < CUT { 3 } else { 6 });
        assert!(frame.finished.unwrap() <= frame.plan.render_by);
    }
}

#[test]
fn same_input_grade_change_still_discards_old_results() {
    let grade = Scenario {
        change: Change::Grade,
        ..Scenario::default()
    };
    let report = grade.run().unwrap();
    assert!(report.invalidated > 0);
    for (i, frame) in report.frames.iter().enumerate() {
        assert_eq!(frame.plan.production.flow, 3);
        assert_eq!(frame.plan.decision.transform, u128::from(i >= CUT));
        if i >= CUT {
            assert!(frame.started.unwrap() > 590);
        }
    }
    assert_eq!(
        Scenario { notice: 2, ..grade }.run().unwrap_err(),
        Refusal::Late
    );
}

#[test]
fn late_hq_cannot_be_replaced_by_the_proxy_or_rescued_by_extra_lanes() {
    let late = Scenario {
        arrival: 498,
        ..Scenario::default()
    };
    assert_eq!(late.run().unwrap().misses, FRAMES);
    assert_eq!(
        Scenario {
            delay_seconds: 20,
            ..late
        }
        .run()
        .unwrap()
        .misses,
        0
    );
}
