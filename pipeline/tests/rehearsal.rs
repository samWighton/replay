use replay_pipeline::{
    Refusal,
    rehearsal::{CUT, Change, FRAMES, Scenario, TraceInputs},
};

#[test]
fn externally_paced_reads_respect_flow_order_and_release_consumed_slots() {
    let scenario = Scenario::default();
    let report = scenario.run().unwrap();
    let plans: Vec<_> = report.frames.iter().map(|f| f.plan).collect();
    let first = plans[0].earliest;
    let mut trace = [[Some(0); 2]; FRAMES];
    trace[0][0] = Some(u16::try_from(first + 1).unwrap());
    trace[2][0] = None;
    let mut inputs = TraceInputs::new(&trace);
    assert_eq!(inputs.recorded(plans[1].production), Some(first + 1));
    assert_eq!(inputs.recorded(plans[CUT].production), Some(CUT as u64));
    let mut started = [false; FRAMES];
    for tick in first..=first + 2 {
        inputs.advance(tick).unwrap();
        assert_eq!(inputs.ready(plans[0].production), tick == first + 2);
        assert!(!inputs.ready(plans[0].proxy));
        started[0] = tick == first + 2;
        inputs.submit(&plans, &started).unwrap();
    }
    assert!(!inputs.ready(plans[0].production));
    assert!(inputs.ready(plans[1].production));
    assert_eq!(inputs.advance(first + 4), Err(Refusal::Budget));
    inputs.advance(first + 3).unwrap();
    assert!(!inputs.ready(plans[2].production));
}

#[test]
fn short_insert_preserves_the_eager_return_even_when_b_is_missing_there() {
    let code = "DMFP3:10:50:1:20:100:0:cut-grade:100:8:2:103";
    let s: Scenario = code.parse().unwrap();
    assert_eq!(s.to_string(), code);
    let mut arrivals = [[Some(0); 2]; FRAMES];
    arrivals[103][1] = None;
    let report = s.run_with(Some(&arrivals)).unwrap();
    assert_eq!(report.invalidated, 3);
    assert_eq!(report.misses, 0);
    for (i, frame) in report.frames.iter().enumerate() {
        let revised = (100..103).contains(&i);
        assert_eq!(frame.revised_output(), revised.then_some(Change::GradedCut));
        assert_eq!(frame.plan.production.flow, if revised { 6 } else { 3 });
        assert_eq!(
            frame.superseded.map(|(_, grain)| grain.flow),
            revised.then_some(3)
        );
    }
    let edit = report.frames[100].plan.decision.presentation - 8;
    assert!(report.frames[103].finished.unwrap() < edit);
    let mut returned = report.frames[103];
    assert_eq!(
        returned.picture(),
        Some(replay_pipeline::rehearsal::Picture::Original)
    );
    returned.plan.production.flow = report.frames[102].plan.production.flow;
    assert_eq!(returned.picture(), None);
    for end in [99, 100, 200, 201] {
        assert!(
            format!("{}:{end}", code.rsplit_once(':').unwrap().0)
                .parse::<Scenario>()
                .is_err()
        );
    }
}

#[test]
fn a_grade_can_require_a_second_read_just_as_render_capacity_stalls() {
    let s: Scenario = "DMFP3:10:50:8:20:57:9:grade:73:15:5:101".parse().unwrap();
    let report = s.run().unwrap();
    let f = &report.frames[s.at];
    let (old_start, input) = f.superseded.unwrap();
    assert_eq!(input, f.plan.production);
    assert!(old_start < f.plan.earliest);
    assert_eq!(f.resident, Some(566));
    assert_eq!((f.capacity_wait, f.pool_wait), (2, 0));
    assert!(f.started.is_none());
    let next = &report.frames[s.at + 1];
    assert_eq!(next.resident, None);
    assert_eq!((next.capacity_wait, next.pool_wait), (0, 0));
    let shorter = Scenario { ahead: 18, ..s }.run().unwrap();
    assert_eq!(shorter.frames[s.at].superseded, None);
    assert_eq!(shorter.misses, 0);
}

#[test]
fn retained_processor_inputs_are_fifo_and_cannot_cross_flows_or_waive_notice() {
    let code = "DMFP4:10:50:8:20:57:9:grade:73:15:5:101:2";
    let s: Scenario = code.parse().unwrap();
    assert_eq!(s.to_string(), code);
    for reuse in [0, 1, 2] {
        let report = Scenario { reuse, ..s }.run().unwrap();
        assert_eq!(report.misses, usize::from(2 - reuse));
        assert_eq!(report.invalidated, 2);
        for (i, frame) in report.frames.iter().enumerate() {
            assert_eq!(frame.reused, (75 - usize::from(reuse)..75).contains(&i));
            if frame.reused {
                assert_eq!(frame.started, Some(558));
                assert_eq!(frame.finished, Some(563));
                assert_eq!(frame.revised_output(), Some(Change::Grade));
            }
        }
    }
    let mut trace = [[Some(0); 2]; FRAMES];
    trace[73][1] = None;
    let cut = Scenario {
        change: Change::GradedCut,
        ..s
    }
    .run_with(Some(&trace))
    .unwrap();
    assert!(cut.frames.iter().all(|f| !f.reused));
    assert_eq!(cut.frames[73].picture(), None);
    assert_eq!(
        Scenario { notice: 13, ..s }.run().unwrap_err(),
        Refusal::Late
    );
    for reuse in [0, 17] {
        assert!(
            format!("DMFP4:10:50:8:20:57:9:grade:73:15:5:101:{reuse}")
                .parse::<Scenario>()
                .is_err()
        );
    }
}

#[test]
fn portable_edits_apply_exactly_at_both_edges_and_inside_a_stall() {
    for at in [0, 35, 199] {
        let s = Scenario {
            at,
            notice: 60,
            ..Scenario::default()
        };
        let parsed = format!("{}\n", s).parse::<Scenario>().unwrap();
        assert_eq!(parsed, s);
        for (index, frame) in parsed.run().unwrap().frames.iter().enumerate() {
            assert_eq!(frame.plan.production.flow, if index < at { 3 } else { 6 });
            assert_eq!(frame.plan.decision.presentation, index as u64 + 500);
        }
    }
    let late: Scenario = "DMFP1:10:50:1:20:84:12:grade:75:2".parse().unwrap();
    assert_eq!(late.run().unwrap_err(), Refusal::Late);
    for invalid in [
        "DMFP1:10:50:1:20:84:12:grade:200:2",
        "DMFP1:10:50:0:20:84:12:cut:1:2",
        "DMFP1:10:50:1:20:84:12:cut:1:2:extra",
        "DMFP2:10:50:1:20:84:12:cut:1:2",
        "DMFP1:10:50:1:20:84:12:cut:1:2\nstop",
    ] {
        assert!(invalid.parse::<Scenario>().is_err());
    }
}

#[test]
fn spare_capacity_rebuilds_lead_between_stalls_without_speeding_up_output() {
    let two = Scenario::default();
    let one = Scenario {
        capacity_fps: 50,
        ..two
    };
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
        assert_eq!(frame.revised_output(), (i >= CUT).then_some(Change::Angle));
        assert!(frame.finished.unwrap() <= frame.plan.render_by);
    }
}

#[test]
fn hq_burst_blocks_only_its_own_flow_and_declared_loss_does_not_stall() {
    let mut trace = [[Some(0); 2]; FRAMES];
    trace[CUT][1] = Some(450);
    trace[CUT + 10][1] = None;
    let s = Scenario {
        stall: 0,
        ..Scenario::default()
    };
    let report = s.run_with(Some(&trace)).unwrap();
    let missed: Vec<_> = report
        .frames
        .iter()
        .enumerate()
        .filter_map(|(i, f)| f.finished.is_none().then_some(i))
        .collect();
    assert_eq!(missed, [100, 101, 102, 110]);
    assert_eq!(report.frames[103].recorded, Some(600));
    assert_eq!(report.frames[103].plan.latest_dispatch, 600);
    assert_eq!(report.frames[110].recorded, None);
    assert_eq!(report.frames[111].recorded, Some(600));
    assert!(report.frames[111].finished.is_some());
    let grade = Scenario {
        change: Change::Grade,
        ..s
    }
    .run_with(Some(&trace))
    .unwrap();
    assert_eq!(grade.misses, 0);
    assert_eq!(grade.frames[CUT].recorded, Some(150));
    let delayed = Scenario {
        delay_seconds: 11,
        ..s
    }
    .run_with(Some(&trace))
    .unwrap();
    assert_eq!(delayed.misses, 1);
    assert_eq!(delayed.frames[110].revised_output(), None);
}

#[test]
fn graded_cut_changes_both_flows_and_transform_at_one_boundary() {
    let code = "DMFP2:10:50:1:20:50:0:cut-grade:100:6:4";
    let s: Scenario = code.parse().unwrap();
    assert_eq!(s.to_string(), code);
    let report = s.run().unwrap();
    let before = report.frames[CUT - 1].plan;
    let mut after = report.frames[CUT];
    assert_eq!(after.revised_output(), Some(Change::GradedCut));
    assert_ne!(after.plan.decision.source, before.decision.source);
    assert_ne!(after.plan.production.flow, before.production.flow);
    assert_ne!(after.plan.proxy.flow, before.proxy.flow);
    assert_ne!(after.plan.decision.transform, before.decision.transform);
    after.plan.proxy.flow = before.proxy.flow;
    assert_eq!(after.revised_output(), None);
}

#[test]
fn pipelined_latency_changes_notice_without_reducing_throughput() {
    let s: Scenario = "DMFP2:10:50:1:20:50:0:grade:100:6:4".parse().unwrap();
    assert_eq!(s.to_string(), "DMFP2:10:50:1:20:50:0:grade:100:6:4");
    assert_eq!(s.minimum_notice(), 6);
    assert_eq!(
        Scenario { notice: 5, ..s }.run().unwrap_err(),
        Refusal::Late
    );
    let r = s.run().unwrap();
    assert_eq!(r.misses, 0);
    assert!(r.invalidated >= 16);
    assert_eq!(r.frames[CUT].started, Some(595));
    assert_eq!(r.frames[CUT].finished, Some(599));
    assert_eq!(r.frames[CUT].revised_output(), Some(Change::Grade));
    let mut wrong = r.frames[CUT];
    wrong.plan.production = wrong.plan.proxy;
    assert_eq!(wrong.revised_output(), None);
    for (i, f) in r.frames.iter().enumerate() {
        assert_eq!(f.finished.unwrap() - f.started.unwrap(), 4);
        assert_eq!(f.plan.decision.revision, u64::from(i >= CUT));
    }
    let late = Scenario { arrival: 495, ..s }.run().unwrap();
    assert_eq!(late.misses, FRAMES);
    assert_eq!(late.frames[CUT].revised_output(), None);
    assert!(late.frames.iter().all(|f| f.started.is_none()));
}

#[test]
fn changing_notice_before_any_read_cannot_shift_render_capacity() {
    let early = Scenario {
        at: 0,
        capacity_fps: 57,
        notice: 60,
        ..Scenario::default()
    };
    let later = Scenario {
        notice: 43,
        ..early
    };
    let a = early.run().unwrap();
    let b = later.run().unwrap();
    assert_eq!(a.frames, b.frames);
}

#[test]
fn fractional_recovery_cannot_bank_unused_starts_during_stalls() {
    let run = |capacity_fps| {
        Scenario {
            capacity_fps,
            ..Scenario::default()
        }
        .run()
        .unwrap()
    };
    let slow = run(57);
    let faster = run(84);
    assert!((2..=3).contains(&slow.misses));
    assert_eq!(faster.misses, 0);
    let serial = run(16);
    assert!(serial.misses > 120);
    assert!(serial.peak_ready <= 20);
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
            assert!(frame.started.unwrap() >= 590);
            assert!(frame.resident.unwrap() <= frame.started.unwrap());
        }
    }
    // Re-read the already rendered cut; a later Grain in the same Flow
    // can finish its original read exactly when the grade changes.
    assert!(report.frames[CUT].started.unwrap() > 590);
    assert!(report.frames[CUT..].iter().any(|f| f.started == Some(590)));
    assert_eq!(
        Scenario { notice: 2, ..grade }.run().unwrap_err(),
        Refusal::Late
    );
}

#[test]
fn read_slots_limit_delivery_even_when_the_renderer_is_idle() {
    let s = Scenario {
        read_ticks: 8,
        ahead: 0,
        notice: 30,
        stall: 0,
        ..Scenario::default()
    };
    let fits = s.run().unwrap();
    assert_eq!((fits.pressure_ticks, fits.misses), (0, 0));
    let full = Scenario { read_ticks: 9, ..s }.run().unwrap();
    assert!(full.pressure_ticks > 0);
    assert!(full.misses > 0);
    assert_eq!(
        full.frames.iter().position(|f| f.finished.is_none()),
        Some(8)
    );
    assert!(
        full.frames
            .iter()
            .filter(|f| f.finished.is_none())
            .all(|f| f.resident.is_none())
    );
    assert_eq!(
        Scenario {
            read_ticks: 9,
            notice: 10,
            ..s
        }
        .run()
        .unwrap_err(),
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
