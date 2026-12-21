use replay_app::schedule::{Bus, Clip, Output, Schedule, Speed};
use replay_engine::residency::READS;

fn recorded(frames: usize) -> Schedule {
    let mut s = Schedule::dual(frames);
    for tick in 0..frames as u64 {
        let write = s.storage.capture(tick).unwrap();
        s.storage.complete(write.buffer, true);
    }
    s
}

fn play(s: &mut Schedule, bus: Bus) -> Option<u64> {
    for _ in 0..READS {
        let Some(r) = s.storage.prefetch() else { break };
        s.storage.complete(r.buffer, true);
    }
    let result = match s.on(bus) {
        Output::Frame { source, .. } => Some(source),
        Output::Black => None,
        Output::Miss { source } => panic!("missing {source} at {}", s.next()),
    };
    s.advance();
    result
}

#[test]
fn second_flow_rejection_preserves_first_flow_inflight_and_ready_reads() {
    let mut pair = [recorded(8), recorded(8)];
    pair[0]
        .book(Clip {
            start: 0,
            end: 4,
            at: 0,
            speed: Speed::Normal,
        })
        .unwrap();
    pair[1]
        .book(Clip {
            start: 4,
            end: 8,
            at: 4,
            speed: Speed::Normal,
        })
        .unwrap();
    let store = &mut pair[0].storage;
    let mut reads = Vec::new();
    for _ in 0..4 {
        reads.push(store.prefetch().unwrap())
    }
    store.complete(reads[3].buffer, true);
    // Moving to tick 2 would release A2 (busy) and A3 (ready), but B
    // cannot protect six Grains and still leave four slots for capture.
    assert_eq!(
        Schedule::roll(&mut pair, Bus::Programme, 4, 2),
        Err("no room for ingest")
    );
    assert_eq!(pair[0].storage.ready(3), Some(reads[3].buffer));
    for r in &reads[..3] {
        pair[0].storage.complete(r.buffer, true);
        assert_eq!(pair[0].storage.ready(r.source), Some(r.buffer));
    }
    for t in 0..8 {
        assert_eq!(play(&mut pair[0], Bus::Programme), (t < 4).then_some(t));
        assert_eq!(play(&mut pair[1], Bus::Programme), (t >= 4).then_some(t));
    }
}

#[test]
fn roll_either_direction_preserves_mapping_and_rejects_stale_edits() {
    for bus in Bus::ALL {
        for cut in [6, 10] {
            let mut pair = [recorded(16), recorded(16)];
            pair[1]
                .book_on(
                    bus,
                    Clip {
                        start: 0,
                        end: 4,
                        at: 0,
                        speed: Speed::Half,
                    },
                )
                .unwrap();
            pair[0]
                .book_on(
                    bus,
                    Clip {
                        start: 4,
                        end: 8,
                        at: 8,
                        speed: Speed::Half,
                    },
                )
                .unwrap();
            for tick in 0..17 {
                if tick == 3 {
                    for bad in [0, 2, 7, 9, 16, u64::MAX] {
                        assert!(Schedule::roll(&mut pair, bus, 8, bad).is_err());
                    }
                    Schedule::roll(&mut pair, bus, 8, cut).unwrap();
                    assert!(Schedule::roll(&mut pair, bus, 8, 12).is_err());
                }
                assert_eq!(play(&mut pair[1], bus), (tick < cut).then_some(tick / 2));
                assert_eq!(
                    play(&mut pair[0], bus),
                    (cut..16).contains(&tick).then_some(tick / 2)
                );
            }
        }
    }
}
