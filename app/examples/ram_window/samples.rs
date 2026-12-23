//! Capture desk JPEGs for the readback triplet and retained insert.
//! A late angle decision can change the selection long after sampling.
use super::{DELAY, Phase, Rotation};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use replay_processing::proxy::MAX_JPEG;
#[cfg(any(feature = "bridge", test))]
use std::sync::Arc;
use std::sync::OnceLock;

// The local controller has a 128 KiB datagram budget including Base64.
// Each sampler publishes once, without waiting for another camera.
pub(super) const PREVIEW_CAP: usize = 44 * 1024;

// Only the two original edit endpoints can be offered before a hold.
// Their samplers reserve private buffers before the epoch.
pub(super) struct Endpoints {
    keys: [(usize, usize); 2],
    pictures: [OnceLock<Vec<u8>>; 2],
}

impl Endpoints {
    pub fn new(phase: Phase<'_>) -> Self {
        let replay = phase.replay.expect("rolling mark");
        let outputs = replay.presentation();
        let keys = [outputs.start, outputs.end - 1].map(|i| {
            let source = usize::try_from(replay.timestamp(i).unwrap()).unwrap();
            (
                source,
                phase.rotation.camera(usize::try_from(i).unwrap() + DELAY),
            )
        });
        Self {
            keys,
            pictures: Default::default(),
        }
    }
    pub fn packet(&self) -> serde_json::Value {
        let images = self
            .pictures
            .each_ref()
            .map(|cell| cell.get().map(|v| STANDARD.encode(v)));
        serde_json::json!({"cameras":self.keys.map(|(_,id)|id),"jpeg_base64":images})
    }
    #[cfg(any(feature = "bridge", test))]
    fn save(&self, buffers: &mut [Option<Vec<u8>>; 2], source: usize, camera: usize, jpeg: &[u8]) {
        if let Some(i) = self.keys.iter().position(|&key| key == (source, camera))
            && (1..=PREVIEW_CAP).contains(&jpeg.len())
            && let Some(mut dst) = buffers[i].take()
        {
            dst.truncate(jpeg.len());
            dst.copy_from_slice(jpeg);
            let _ = self.pictures[i].set(dst);
        }
    }
}

pub(super) struct Comparison {
    replay: replay_pipeline::Insert,
    first_missing: [OnceLock<u64>; 8],
    pub observed: OnceLock<Observation>,
    pub insert: OnceLock<InsertReturns>,
    source: usize,
    cameras: [usize; 2],
    pictures: [OnceLock<Vec<u8>>; 2],
}

// Ordered by presentation. A time without a verified camera means
// checked black; an absent time means there was no usable return.
pub(super) struct InsertReturns {
    pub first: u64,
    pub rows: Vec<(Option<u64>, Option<usize>)>,
}

pub(super) struct Observation {
    pub grain: u64,
    pub verified: Option<(usize, usize)>,
    pub finish_us: Option<u64>,
    pub jpeg: Vec<u8>,
}

impl Comparison {
    pub fn new(p: super::recut::Proposal, insert: replay_pipeline::Insert) -> Self {
        let source = usize::try_from(insert.timestamp(p.first_change).unwrap()).unwrap();
        let read = usize::try_from(p.first_change).unwrap() + DELAY;
        Self {
            replay: insert,
            first_missing: Default::default(),
            observed: OnceLock::new(),
            insert: OnceLock::new(),
            source,
            cameras: [p.previous.camera(read), p.replacement.camera(read)],
            pictures: Default::default(),
        }
    }

    pub fn missing(&self, camera: usize, tick: usize) {
        if self.replay.recorded().contains(&(tick as u64)) {
            let _ = self.first_missing[camera].set(tick as u64);
        }
    }

    pub fn packet(&self, output_grain: u64) -> serde_json::Value {
        let images = self
            .pictures
            .each_ref()
            .map(|cell| cell.get().map(|bytes| STANDARD.encode(bytes)));
        let gaps = self.first_missing.each_ref().map(OnceLock::get);
        let mark = self.replay.recorded();
        serde_json::json!({"output_grain":output_grain,"source":self.source,"cameras":self.cameras,
            "timing":{"repeats":self.replay.speed().repeats(),"section":self.replay.section()},
            "jpeg_base64":images,"insert_returns":true,"mark":[mark.start,mark.end],"first_missing":gaps})
    }

    pub fn feedback(&self, dispatch: u64, output: u64) -> Option<serde_json::Value> {
        let o = self.observed.get()?;
        if o.grain != output {
            return None;
        }
        let image = (!o.jpeg.is_empty()).then(|| STANDARD.encode(&o.jpeg));
        let status = match (o.finish_us, o.verified) {
            (None, None) => "missing",
            (Some(_), None) => "black",
            (Some(_), Some(_)) => "verified",
            (None, Some(_)) => return None,
        };
        Some(
            serde_json::json!({"dispatch_grain":dispatch,"output_grain":output,
            "status":status,"verified":o.verified,"finish_us":o.finish_us,"jpeg_base64":image}),
        )
    }
}

#[cfg(any(feature = "bridge", test))]
struct Preview {
    pair: Arc<Comparison>,
    buffers: [Option<Vec<u8>>; 2],
}

struct Sample {
    source: usize,
    camera: usize,
    jpeg: Vec<u8>,
}

impl Sample {
    fn empty(source: usize, camera: usize) -> Self {
        let mut jpeg = vec![0xff; MAX_JPEG];
        jpeg.clear();
        Self {
            source,
            camera,
            jpeg,
        }
    }
}

#[cfg(any(feature = "bridge", test))]
struct Rolling {
    first: usize,
    width: usize,
    depth: usize,
    origin: usize,
    decision: usize,
    cells: Vec<Sample>,
}

#[cfg(any(feature = "bridge", test))]
impl Rolling {
    fn cell(&mut self, source: usize, camera: usize) -> &mut Sample {
        let index = (source - self.origin) % self.depth * self.width + (camera - self.first);
        &mut self.cells[index]
    }

    // After the mark, skip the protected interval on every rotation.
    // Move only the Vec descriptors, never the JPEG payloads. The first
    // remaining cell follows the mark, even if the mark straddled wrap.
    fn protect(&mut self, end: usize, count: usize) {
        self.cells.rotate_left(end % self.depth * self.width);
        self.origin = end;
        self.depth -= count;
    }
}

#[derive(Default)]
pub(super) struct Samples {
    signal: Option<std::sync::Arc<super::mark_command::Signal>>,
    #[cfg(any(feature = "bridge", test))]
    endpoints: [Option<Vec<u8>>; 2],
    #[cfg(any(feature = "bridge", test))]
    rolling: Option<Rolling>,
    snapshot: Option<(usize, usize)>,
    matched: Option<[usize; 8]>,
    tail: Vec<Sample>,
    tail_matches: Option<[usize; 8]>,
    edits: Option<(Rotation, Rotation)>,
    #[cfg(any(feature = "bridge", test))]
    preview: Option<Preview>,
    slots: Vec<Sample>,
    replay: Option<replay_pipeline::Insert>,
}

#[test]
fn comparison_never_infers_a_return_from_the_proposal() {
    let replay = replay_pipeline::Insert::new(127..152, 574).unwrap();
    for (sample, verified, status) in [
        (None, None, "missing"),
        (Some(20000), None, "black"),
        (Some(7400), Some((1, 127)), "verified"),
    ] {
        let old = Rotation::Edited(replay_pipeline::AngleCut::new(replay, [7, 0], 14).unwrap());
        let p = super::recut::Proposal::parse("B:7:F:1", old, replay).unwrap();
        let pair = Comparison::new(p, replay);
        assert!(pair.feedback(700, 716).is_none());
        let o = Observation {
            grain: 716,
            verified,
            finish_us: sample,
            jpeg: if sample.is_some() {
                vec![1, 2, 3]
            } else {
                vec![]
            },
        };
        assert!(pair.observed.set(o).is_ok());
        assert!(pair.feedback(700, 717).is_none());
        let packet = pair.feedback(700, 716).unwrap();
        assert_eq!(packet["status"], status);
        assert_eq!(packet["verified"], serde_json::json!(verified));
        assert_eq!(
            packet["jpeg_base64"],
            serde_json::json!(sample.map(|_| "AQID"))
        );
    }
}

#[test]
fn command_samples_the_original_edit_endpoints_even_with_repeated_outputs() {
    use replay_pipeline::{AngleCut, Insert, ReplaySpeed};
    let replay = Insert::at_speed(100..125, 547, ReplaySpeed::Quarter).unwrap();
    let rotation = Rotation::Edited(AngleCut::new(replay, [1, 5], 99).unwrap());
    let p = Endpoints::new(Phase {
        replay: Some(replay),
        rotation,
        ..Default::default()
    });
    assert_eq!(p.keys, [(100, 1), (124, 5)]);
    let mut buffers = [(); 2].map(|_| Some(vec![0xff; PREVIEW_CAP]));
    p.save(&mut buffers, 100, 5, &[1]);
    p.save(&mut buffers, 123, 5, &[1]);
    p.save(&mut buffers, 124, 5, &vec![2; PREVIEW_CAP + 1]);
    assert!(buffers.iter().all(Option::is_some));
    p.save(&mut buffers, 124, 5, &[3]);
    p.save(&mut buffers, 124, 5, &[4]);
    assert_eq!(
        p.packet(),
        serde_json::json!({"cameras":[1,5],"jpeg_base64":[null,"Aw=="]})
    );
    p.save(&mut buffers, 100, 1, &[1, 2]);
    assert_eq!(
        p.packet()["jpeg_base64"],
        serde_json::json!(["AQI=", "Aw=="])
    );
    assert!(buffers.iter().all(Option::is_none));
}

#[test]
fn decision_pairs_use_the_exact_repeat_and_keep_proof_independent() {
    use replay_pipeline::{AngleCut, Insert, ReplaySpeed};
    let replay = Insert::at_speed(100..150, 547, ReplaySpeed::Quarter).unwrap();
    let old = Rotation::Edited(AngleCut::new(replay, [1, 5], 99).unwrap());
    let proposal = super::recut::Proposal::parse("B:97:F:1", old, replay).unwrap();
    let pair = Arc::new(Comparison::new(proposal, replay));
    assert_eq!((pair.source, pair.cameras), (124, [1, 5]));
    assert_eq!(
        pair.packet(700)["timing"],
        serde_json::json!({"repeats":4,"section":null})
    );
    for (id, tick) in [(5, 99), (1, 150), (5, 100), (5, 122), (7, 149)] {
        pair.missing(id, tick);
    }
    assert_eq!(
        pair.packet(700)["first_missing"],
        serde_json::json!([null, null, null, null, null, 100, null, 149])
    );
    let phase = Phase {
        replay: Some(replay),
        rotation: old,
        proposal: Some(proposal),
        ..Default::default()
    };
    let mut a = Samples::prepare(phase, Some(644), 0, 4);
    let mut b = Samples::default();
    a.compare(&pair, 0, 4);
    b.compare(&pair, 4, 4);
    a.retain(123, 1, &mut vec![1]);
    b.retain(124, 5, &mut vec![1; PREVIEW_CAP + 1]);
    assert_eq!(
        pair.packet(700)["jpeg_base64"],
        serde_json::json!([null, null])
    );
    let mut bytes = vec![2, 3];
    a.retain(124, 1, &mut bytes);
    assert!(bytes.is_empty());
    assert_eq!(
        a.slots.iter().find(|s| s.source == 124).unwrap().jpeg,
        [2, 3]
    );
    assert_eq!(
        pair.packet(700)["jpeg_base64"],
        serde_json::json!(["AgM=", null])
    );
    b.retain(124, 5, &mut vec![4, 5]);
    b.retain(124, 5, &mut vec![6, 7]);
    assert_eq!(
        pair.packet(700)["jpeg_base64"],
        serde_json::json!(["AgM=", "BAU="])
    );
}

#[test]
fn retained_camera_proof_keeps_original_indices_across_replay_entry() {
    let phase = Phase {
        replay: replay_pipeline::Insert::new(127..152, 574),
        ..Phase::default()
    };
    let mut samples = Samples::prepare(phase, Some(574), 0, 8);
    let mut desk = vec![super::proxies::Desk::default(); 600];
    for row in &mut desk[129..152] {
        row.gaps = 255;
    }
    desk[127].gaps = 128;
    for i in [573, 128] {
        let mut jpeg = vec![i as u8];
        samples.retain(i, 7, &mut jpeg);
        assert!(jpeg.is_empty() && jpeg.capacity() >= MAX_JPEG);
    }
    let mut grade = serde_json::json!({"programme":{"proof":{"source":574}}});
    samples
        .attach(Rotation::All, 1000, &desk, &mut grade)
        .unwrap();
    let inputs = &grade["programme"]["proof"]["inputs"];
    assert_eq!(inputs["labels"][0][1], 1573);
    assert_eq!(inputs["labels"][1][1], 1127);
    assert_eq!(inputs["jpeg"], serde_json::json!([[61], null, [128]]));
}

#[test]
fn one_pool_covers_every_mark_alignment_and_remaining_tail() {
    for start in 7..14u64 {
        for after in 1..=4 {
            let replay = replay_pipeline::Insert::new(start..start + 3, 574).unwrap();
            let end = usize::try_from(start).unwrap() + 3;
            let phase = Phase {
                replay: Some(replay),
                proxy_history: Some((end - 1 + after, 7)),
                ..Default::default()
            };
            let mut shard = Samples::prepare(phase, Some(575), 2, 2);
            let mut rows = vec![super::proxies::Desk::default(); 35];
            rows[33].gaps = 4;
            rows[34].gaps = 8;
            let mut jpeg = Vec::with_capacity(MAX_JPEG);
            assert!(shard.slots.iter().all(|s| s.jpeg.capacity() == 0));
            assert!(shard.verify_snapshot(&rows).is_err());
            for (tick, row) in rows.iter().enumerate() {
                for id in 2..4 {
                    if row.gaps & (1 << id) == 0 {
                        jpeg.clear();
                        jpeg.extend([tick as u8, id as u8]);
                        shard.retain(tick, id, &mut jpeg);
                        assert!(jpeg.capacity() >= MAX_JPEG);
                    }
                }
                shard.finish_tick(tick);
                if tick >= end + 3 {
                    shard.verify_snapshot(&rows[..=tick]).unwrap();
                }
            }
            for cell in &shard.slots {
                assert_eq!(cell.jpeg, [cell.source as u8, cell.camera as u8]);
            }
            let history = shard.rolling.as_mut().unwrap();
            assert_eq!(history.depth, 4);
            assert_eq!(
                history
                    .cells
                    .iter()
                    .filter(|s| s.jpeg.capacity() != 0)
                    .count(),
                8
            );
            assert_eq!(history.cell(34, 2).jpeg, [34, 2]);
            assert_eq!(history.cell(34, 3).jpeg, [30, 3]);
            rows[34].gaps = 0;
            assert!(shard.verify_snapshot(&rows).is_err());
        }
    }
}

#[test]
fn rolling_history_freezes_all_angles_only_at_the_decision_even_if_that_sample_fails() {
    let replay = replay_pipeline::Insert::new(12..15, 574).unwrap();
    let previous = Rotation::Edited(replay_pipeline::AngleCut::new(replay, [7, 0], 2).unwrap());
    let proposal = super::recut::Proposal::parse("B:1:F:1", previous, replay).unwrap();
    let pair = Arc::new(Comparison::new(proposal, replay));
    let phase = Phase {
        replay: Some(replay),
        rotation: previous,
        proposal: Some(proposal),
        proxy_history: Some((18, 7)),
        ..Default::default()
    };
    let mut all = Samples::default();
    let mut rows = vec![super::proxies::Desk::default(); 35];
    rows[12].gaps = 128;
    rows[13].gaps = 1;
    rows[18].gaps = 255;
    for first in (0..8).step_by(2) {
        let mut shard = Samples::prepare(phase, Some(575), first, 2);
        shard.compare(&pair, first, 2);
        let mut jpeg = Vec::with_capacity(MAX_JPEG);
        for (tick, row) in rows.iter().enumerate() {
            for id in first..first + 2 {
                if row.gaps & (1 << id) == 0 {
                    jpeg.clear();
                    jpeg.extend([tick as u8, id as u8]);
                    shard.retain(tick, id, &mut jpeg);
                    assert!(jpeg.capacity() >= MAX_JPEG);
                }
            }
            if tick <= 18 {
                assert!(shard.slots.iter().all(|s| s.jpeg.is_empty()));
            }
            if first == 0 && tick <= 18 {
                assert!(pair.pictures[1].get().is_none());
            }
            shard.finish_tick(tick);
        }
        all.merge(shard);
    }
    assert!(pair.pictures[0].get().is_none());
    assert_eq!(pair.pictures[1].get().unwrap(), &[12, 1]);
    for cell in &all.slots {
        if rows[cell.source].gaps & (1 << cell.camera) == 0 {
            assert_eq!(cell.jpeg, [cell.source as u8, cell.camera as u8]);
        } else {
            assert!(cell.jpeg.is_empty());
        }
    }
    let mut grade = serde_json::json!({"programme":{"proof":{"source":575}}});
    all.attach(proposal.replacement, 1000, &rows, &mut grade)
        .unwrap();
    let proof = &grade["programme"]["proof"];
    assert_eq!(
        proof["proxy_mark"]["pictures"],
        serde_json::json!([2, 3, 3, 3, 3, 3, 3, 2])
    );
    assert_eq!(
        proof["inputs"]["jpeg"],
        serde_json::json!([[12, 1], [13, 5], [14, 5]])
    );
    assert_eq!(
        proof["other_edit"],
        serde_json::json!([[7, 1012, null], [7, 1013, "DQc="], [0, 1014, "DgA="]])
    );
}

#[test]
fn recut_keeps_both_candidate_jpegs_until_the_decision_is_known() {
    let replay = replay_pipeline::Insert::new(127..177, 574).unwrap();
    let previous = replay_pipeline::AngleCut::new(replay, [7, 0], 49).unwrap();
    let proposal =
        super::recut::Proposal::parse("B:17:F:1", Rotation::Edited(previous), replay).unwrap();
    let phase = Phase {
        replay: Some(replay),
        rotation: Rotation::Edited(previous),
        proposal: Some(proposal),
        ..Default::default()
    };
    for (choice, expected) in [
        (proposal.previous, [7, 7, 7]),
        (proposal.replacement, [1, 5, 5]),
    ] {
        let mut samples = Samples::default();
        for first in (0..8).step_by(2) {
            let mut shard = Samples::prepare(phase, Some(591), first, 2);
            for id in first..first + 2 {
                for tick in 127..177 {
                    shard.retain(tick, id, &mut vec![id as u8, tick as u8]);
                }
            }
            samples.merge(shard);
        }
        assert_eq!(samples.slots.len(), 100);
        let mut grade = serde_json::json!({"programme":{"proof":{"source":591}}});
        let rows = vec![super::proxies::Desk::default(); 177];
        samples.attach(choice, 1000, &rows, &mut grade).unwrap();
        let inputs = &grade["programme"]["proof"]["inputs"];
        let sequence = grade["programme"]["proof"]["cameras"]["samples"]
            .as_array()
            .unwrap();
        assert_eq!(sequence.len(), 50);
        for (j, sample) in sequence.iter().enumerate() {
            let angle = choice.camera(574 + j + DELAY);
            assert_eq!(sample[0], angle);
            assert_eq!(sample[1], 1127 + j);
            assert_eq!(
                STANDARD.decode(sample[2].as_str().unwrap()).unwrap(),
                [angle as u8, 127 + j as u8]
            );
        }
        for (j, id) in expected.into_iter().enumerate() {
            assert_eq!(inputs["labels"][j][0], id);
            assert_eq!(inputs["jpeg"][j], serde_json::json!([id, 143 + j]));
        }
    }
}

#[test]
fn compact_camera_sequence_changes_flows_during_one_original() {
    use replay_pipeline::{AngleCut, Insert, ReplaySpeed};
    let replay = Insert::at_speed(127..177, 574, ReplaySpeed::Quarter).unwrap();
    let rotation = Rotation::Edited(AngleCut::new(replay, [1, 5], 197).unwrap());
    let phase = Phase {
        rotation,
        replay: Some(replay),
        ..Default::default()
    };
    let mut samples = Samples::prepare(phase, Some(771), 0, 8);
    assert_eq!(samples.slots.len(), 51);
    for sample in &mut samples.slots {
        sample.jpeg.push(u8::try_from(sample.camera).unwrap());
    }
    let mut grade = serde_json::json!({"programme":{"proof":{"source":771}}});
    let rows = vec![super::proxies::Desk::default(); 177];
    samples.attach(rotation, 1000, &rows, &mut grade).unwrap();
    let proof = &grade["programme"]["proof"];
    let sequence = proof["cameras"]["samples"].as_array().unwrap();
    assert_eq!(sequence.len(), 200);
    assert_eq!(sequence[196], serde_json::json!([1, 1176, "AQ=="]));
    assert_eq!(sequence[197], serde_json::json!([5, 1176, "BQ=="]));
    assert_eq!(sequence[198], serde_json::json!([5, 1176, "="]));
    assert_eq!(proof["inputs"]["jpeg"], serde_json::json!([[1], [5], [5]]));
}

#[test]
fn proof_of_ordinary_play_and_replay_share_a_single_original_sample() {
    let replay = replay_pipeline::Insert::new(127..177, 574).unwrap();
    let original = Rotation::All.camera(127 + DELAY);
    let phase = Phase {
        replay: Some(replay),
        rotation: Rotation::Edited(
            replay_pipeline::AngleCut::new(replay, [original, original ^ 1], 49).unwrap(),
        ),
        ..Default::default()
    };
    let mut samples = Samples::prepare(phase, Some(128), 0, 8);
    assert_eq!(
        samples
            .slots
            .iter()
            .filter(|r| r.camera == original && r.source == 127)
            .count(),
        1
    );
    let mut rows = vec![super::proxies::Desk::default(); 177];
    for r in &mut rows {
        r.gaps = 255;
    }
    rows[127].gaps &= !(1 << original);
    samples.retain(127, original, &mut vec![1, 2, 3]);
    let mut grade = serde_json::json!({"programme":{"proof":{"source":128}}});
    samples
        .attach(phase.rotation, 1000, &rows, &mut grade)
        .unwrap();
    let p = &grade["programme"]["proof"];
    assert_eq!(p["inputs"]["jpeg"][0], serde_json::json!([1, 2, 3]));
    assert_eq!(p["cameras"]["samples"][0][2], "AQID");
}

#[cfg(all(feature = "bridge", test))]
#[test]
fn regenerated_proxy_checks_unused_angles_and_skips_absent_samples() {
    let hq = vec![0; super::BYTES];
    let mut small = vec![0; replay_mxl::PROXY_BYTES];
    replay_processing::v210::small_frame(&hq, &mut small).unwrap();
    let jpeg = replay_app::proxy::encode(&small, &mut Vec::new()).unwrap();
    let mut samples = Samples {
        snapshot: Some((165, 66)),
        slots: vec![
            Sample {
                camera: 7,
                source: 112,
                jpeg: jpeg.clone(),
            },
            Sample {
                camera: 3,
                source: 112,
                jpeg: jpeg.clone(),
            },
            Sample {
                camera: 7,
                source: 113,
                jpeg: Vec::new(),
            },
        ],
        ..Default::default()
    };
    let mut check = samples.cross_check(800);
    check.verify(113, 7, &hq).unwrap();
    check.verify(700, 7, &hq).unwrap();
    assert!(check.finish(128, &[], &[]).is_err());
    let mut check = samples.cross_check(800);
    check.verify(112, 7, &hq).unwrap();
    assert!(check.verify(112, 7, &hq).is_err());
    check.finish(128, &[], &[]).unwrap();
    assert_eq!(samples.matched, Some([0, 0, 0, 0, 0, 0, 0, 1]));
    samples.slots[1].jpeg[jpeg.len() / 2] ^= 1;
    assert!(samples.cross_check(800).verify(112, 7, &hq).is_err());
    samples.slots[1].jpeg = jpeg;
    assert!(
        samples
            .cross_check(800)
            .verify(112, 7, &vec![0xff; super::BYTES])
            .is_err()
    );
}

#[cfg(all(feature = "bridge", test))]
#[test]
fn rolling_checks_only_join_present_camera_and_hq_samples_in_reverse_order() {
    let hq = vec![0; super::BYTES];
    let mut small = vec![0; replay_mxl::PROXY_BYTES];
    replay_processing::v210::small_frame(&hq, &mut small).unwrap();
    let jpeg = replay_app::proxy::encode(&small, &mut Vec::new()).unwrap();
    let mut samples = Samples {
        snapshot: Some((165, 66)),
        tail: [2, 3, 4, 6]
            .into_iter()
            .map(|source| Sample {
                camera: 0,
                source,
                jpeg: jpeg.clone(),
            })
            .collect(),
        ..Default::default()
    };
    let gaps = [255, 255, 255, 254, 254, 254, 255];
    let mut rows = vec![super::proxies::Desk::default(); 7];
    rows[5].gaps = 1;
    let mut check = samples.cross_check(3);
    check.verify(5, 0, &hq).unwrap();
    check.verify(4, 0, &hq).unwrap();
    assert!(check.verify(4, 0, &hq).is_err());
    check.verify(3, 0, &hq).unwrap();
    check.verify(2, 0, &hq).unwrap();
    check.finish(0, &gaps, &rows).unwrap();
    assert_eq!(samples.tail_matches, Some([2, 0, 0, 0, 0, 0, 0, 0]));
    let mut check = samples.cross_check(3);
    check.verify(3, 0, &hq).unwrap();
    assert!(check.verify(4, 0, &hq).is_err());
    assert!(check.finish(0, &gaps, &rows).is_err());
}

// After timing, regenerate the proxy from the very same resident bytes
// being checked against the fixture. No work on the live capture path.
pub(super) struct CrossCheck<'a> {
    samples: &'a mut Samples,
    counts: [usize; 8],
    tail_counts: [usize; 8],
    tail_start: usize,
    #[cfg(feature = "bridge")]
    scratch: [Vec<u8>; 3],
    #[cfg(feature = "bridge")]
    last: [Option<usize>; 8],
    #[cfg(feature = "bridge")]
    newest_checked: [Option<usize>; 8],
}

impl CrossCheck<'_> {
    pub fn verify(&mut self, source: usize, camera: usize, hq: &[u8]) -> Result<()> {
        if self.samples.snapshot.is_none() {
            return Ok(());
        }
        let tail = source >= self.tail_start;
        let slots = if tail {
            &self.samples.tail
        } else {
            &self.samples.slots
        };
        let Ok(i) = slots.binary_search_by_key(&(source, camera), |s| (s.source, s.camera)) else {
            return Ok(());
        };
        let saved = &slots[i].jpeg;
        if saved.is_empty() {
            return Ok(());
        }
        #[cfg(feature = "bridge")]
        {
            let [small, rgb, jpeg] = &mut self.scratch;
            // Protected pictures are visited forwards, rolling pictures
            // backwards. Duplicate checks cannot hide an omitted neighbour.
            let last = if tail {
                &mut self.newest_checked[camera]
            } else {
                &mut self.last[camera]
            };
            ensure!(
                last.is_none_or(|prev| if tail { prev > source } else { prev < source }),
                "duplicate or unordered proxy check"
            );
            small.resize(replay_mxl::PROXY_BYTES, 0);
            replay_processing::v210::small_frame(hq, small)?;
            replay_app::proxy::encode_into(small, rgb, jpeg)?;
            ensure!(
                jpeg == saved,
                "camera proxy differs from retained HQ at {camera}/{source}"
            );
            *last = Some(source);
            if tail {
                self.tail_counts[camera] += 1;
            } else {
                self.counts[camera] += 1;
            }
            Ok(())
        }
        #[cfg(not(feature = "bridge"))]
        {
            let _ = hq;
            anyhow::bail!("proxy verification requires bridge")
        }
    }

    pub fn finish(self, held: u8, gaps: &[u8], rows: &[super::proxies::Desk]) -> Result<()> {
        if self.samples.snapshot.is_some() {
            let mut expected = [0; 8];
            for sample in &self.samples.slots {
                if held & (1 << sample.camera) != 0 && !sample.jpeg.is_empty() {
                    expected[sample.camera] += 1;
                }
            }
            ensure!(
                self.counts == expected,
                "incomplete held proxy verification"
            );
            self.samples.matched = Some(self.counts);
            let mut common = [0; 8];
            for t in self.tail_start..gaps.len() {
                for (id, n) in common.iter_mut().enumerate() {
                    *n += usize::from((gaps[t] | rows[t].gaps) & (1 << id) == 0);
                }
            }
            ensure!(
                self.tail_counts == common,
                "incomplete rolling proxy verification"
            );
            self.samples.tail_matches = Some(common);
        }
        Ok(())
    }
}

impl Samples {
    pub fn trigger(
        &mut self,
        signal: Option<std::sync::Arc<super::mark_command::Signal>>,
        cameras: std::ops::Range<usize>,
    ) {
        #[cfg(any(feature = "bridge", test))]
        if let Some(p) = signal.as_ref().and_then(|s| s.pictures.as_ref()) {
            self.endpoints = p
                .keys
                .map(|(_, id)| cameras.contains(&id).then(|| vec![0xff; PREVIEW_CAP]));
        }
        #[cfg(not(any(feature = "bridge", test)))]
        let _ = cameras;
        self.signal = signal;
    }
    pub fn selected_at(&self) -> Option<usize> {
        self.snapshot.map(|(tick, _)| tick)
    }
    pub fn cross_check(&mut self, tail_start: usize) -> CrossCheck<'_> {
        self.slots.sort_unstable_by_key(|r| (r.source, r.camera));
        self.tail.sort_unstable_by_key(|r| (r.source, r.camera));
        CrossCheck {
            samples: self,
            counts: [0; 8],
            tail_start,
            tail_counts: [0; 8],
            #[cfg(feature = "bridge")]
            newest_checked: Default::default(),
            #[cfg(feature = "bridge")]
            scratch: Default::default(),
            #[cfg(feature = "bridge")]
            last: Default::default(),
        }
    }
    #[cfg(any(feature = "bridge", test))]
    pub fn compare(&mut self, pair: &Arc<Comparison>, first: usize, width: usize) {
        let buffers = pair.cameras.map(|id| {
            (first..first + width)
                .contains(&id)
                .then(|| vec![0; PREVIEW_CAP])
        });
        if buffers.iter().any(Option::is_some) {
            self.preview = Some(Preview {
                pair: pair.clone(),
                buffers,
            });
        }
    }

    pub fn prepare(phase: Phase<'_>, centre: Option<usize>, first: usize, width: usize) -> Self {
        let Some(centre) = centre else {
            return Self::default();
        };
        #[cfg(any(feature = "bridge", test))]
        if let Some((decision, depth)) = phase.proxy_history {
            let mark = phase.replay.unwrap().recorded();
            let slots = mark
                .flat_map(|source| {
                    (first..first + width).map(move |camera| Sample {
                        source: usize::try_from(source).unwrap(),
                        camera,
                        jpeg: Vec::new(),
                    })
                })
                .collect();
            return Self {
                edits: phase.proposal.map(|p| (p.previous, p.replacement)),
                rolling: Some(Rolling {
                    first,
                    width,
                    decision,
                    depth,
                    origin: 0,
                    cells: (0..depth * width)
                        .map(|_| Sample::empty(usize::MAX, usize::MAX))
                        .collect(),
                }),
                slots,
                replay: phase.replay,
                ..Default::default()
            };
        }
        // The same original may appear both live in the readback triplet
        // and later in the replay. Reserve only one destination for it.
        let mut keys = Vec::new();
        let replay = phase.replay.map(|r| r.presentation()).unwrap_or_default();
        for ordinal in (centre - 1..=centre + 1).chain(replay.map(|i| usize::try_from(i).unwrap()))
        {
            let source = phase
                .replay
                .and_then(|r| r.timestamp(ordinal as u64))
                .map_or(ordinal, |i| usize::try_from(i).unwrap());
            let original = phase.rotation.camera(ordinal + DELAY);
            let other = phase
                .proposal
                .map(|p| p.replacement.camera(ordinal + DELAY));
            for camera in first..first + width {
                if camera == original || Some(camera) == other {
                    keys.push((source, camera));
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        Self {
            slots: keys
                .into_iter()
                .map(|(source, camera)| Sample::empty(source, camera))
                .collect(),
            replay: phase.replay,
            ..Default::default()
        }
    }

    #[cfg(any(feature = "bridge", test))]
    pub fn retain(&mut self, source: usize, camera: usize, jpeg: &mut Vec<u8>) {
        if let Some(history) = &mut self.rolling {
            if let Some(p) = self.signal.as_ref().and_then(|s| s.pictures.as_ref()) {
                p.save(&mut self.endpoints, source, camera, jpeg);
            }
            let cell = history.cell(source, camera);
            cell.source = source;
            cell.camera = camera;
            std::mem::swap(&mut cell.jpeg, jpeg);
            return;
        }
        Self::preview(&mut self.preview, source, camera, jpeg);
        if self.slots.first().is_some_and(|r| source >= r.source)
            && source <= self.slots.last().unwrap().source
            && let Ok(i) = self
                .slots
                .binary_search_by_key(&(source, camera), |r| (r.source, r.camera))
        {
            std::mem::swap(&mut self.slots[i].jpeg, jpeg);
        }
    }

    #[cfg(any(feature = "bridge", test))]
    fn preview(preview: &mut Option<Preview>, source: usize, camera: usize, jpeg: &[u8]) {
        if let Some(preview) = preview
            && source == preview.pair.source
            && let Some(i) = preview.pair.cameras.iter().position(|&id| id == camera)
            && (1..=PREVIEW_CAP).contains(&jpeg.len())
            && let Some(mut buffer) = preview.buffers[i].take()
        {
            buffer.truncate(jpeg.len());
            buffer.copy_from_slice(jpeg);
            let _ = preview.pair.pictures[i].set(buffer);
        }
    }

    // The sampler clock leads HQ capture by lag ticks. Only on the
    // scheduled mark turn can any camera leave the rotating history.
    // Run even on a complete sampler miss, inside the JPEG deadline.
    #[cfg(any(feature = "bridge", test))]
    pub fn finish_tick(&mut self, tick: usize) {
        let Some(history) = &mut self.rolling else {
            return;
        };
        if !self
            .signal
            .as_ref()
            .map_or(tick == history.decision, |s| s.sample(tick))
        {
            return;
        }
        for held in &mut self.slots {
            let cell = history.cell(held.source, held.camera);
            if (cell.source, cell.camera) == (held.source, held.camera) {
                std::mem::swap(&mut held.jpeg, &mut cell.jpeg);
                Self::preview(&mut self.preview, held.source, held.camera, &held.jpeg);
            }
        }
        self.snapshot = Some((tick, history.depth));
        let mark = self.replay.unwrap().recorded();
        history.protect(
            usize::try_from(mark.end).unwrap(),
            self.slots.len() / history.width,
        );
    }

    #[cfg(any(feature = "bridge", test))]
    pub fn verify_snapshot(&mut self, rows: &[super::proxies::Desk]) -> Result<()> {
        let Some(history) = &mut self.rolling else {
            return Ok(());
        };
        ensure!(self.snapshot.is_some(), "rolling proxy mark missed");
        let start = rows
            .len()
            .checked_sub(history.depth)
            .filter(|&t| t >= history.origin)
            .ok_or_else(|| anyhow::anyhow!("incomplete rolling proxy tail"))?;
        for (source, row) in rows.iter().enumerate().skip(start) {
            for camera in history.first..history.first + history.width {
                let cell = history.cell(source, camera);
                let present = (cell.source, cell.camera) == (source, camera);
                ensure!(
                    present == (row.gaps & (1 << camera) == 0)
                        && (!present || (1..=MAX_JPEG).contains(&cell.jpeg.len()))
                        && cell.jpeg.capacity() >= MAX_JPEG,
                    "invalid proxy tail at {camera}/{source}"
                );
            }
        }
        Ok(())
    }

    pub fn merge(&mut self, other: Self) {
        if !self.slots.is_empty() {
            assert_eq!(self.snapshot, other.snapshot);
        }
        self.snapshot = other.snapshot;
        self.edits = other.edits;
        self.replay = other.replay;
        #[cfg(any(feature = "bridge", test))]
        if let Some(rolling) = other.rolling {
            self.tail.extend(
                rolling
                    .cells
                    .into_iter()
                    .take(rolling.width * rolling.depth),
            );
        }
        self.slots.extend(other.slots);
    }

    fn inventory(
        &self,
        rows: &[super::proxies::Desk],
        proof: &mut serde_json::Value,
    ) -> Result<()> {
        if let Some((tick, depth)) = self.snapshot {
            let mark = self.replay.unwrap().recorded();
            let mut counts = [0usize; 8];
            let expected = mark.flat_map(|i| (0..8).map(move |id| (i, id)));
            ensure!(
                self.slots
                    .iter()
                    .map(|s| (s.source as u64, s.camera))
                    .eq(expected),
                "incomplete rolling proxy inventory"
            );
            for s in &self.slots {
                ensure!(
                    s.jpeg.is_empty() == (rows[s.source].gaps & (1 << s.camera) != 0)
                        && s.jpeg.len() <= MAX_JPEG,
                    "wrong rolling proxy at {}/{}",
                    s.camera,
                    s.source
                );
                counts[s.camera] += usize::from(!s.jpeg.is_empty());
            }
            proof["proxy_mark"] = serde_json::json!({"tick":tick,"depth":depth,"pictures":counts});
            if let Some(counts) = self.matched {
                proof["proxy_mark"]["hq_matches"] = serde_json::json!(counts);
            }
            if let Some(counts) = self.tail_matches {
                proof["proxy_mark"]["tail_matches"] = serde_json::json!(counts);
            }
        }
        Ok(())
    }

    // Only include unique originals used in a differing part of the
    // other edit. Repeats and rejoined shots need no extra JPEGs.
    fn other_edit(
        &self,
        selected: Rotation,
        epoch: u64,
        proof: &mut serde_json::Value,
    ) -> Result<()> {
        let Some((old, new)) = self.edits else {
            return Ok(());
        };
        ensure!(selected == old || selected == new, "unknown selected edit");
        let other = if selected == old { new } else { old };
        let replay = self.replay.unwrap();
        let mut keys = Vec::new();
        for ordinal in replay.presentation() {
            let read = usize::try_from(ordinal)? + DELAY;
            let camera = other.camera(read);
            if selected.camera(read) != camera {
                keys.push((usize::try_from(replay.timestamp(ordinal).unwrap())?, camera));
            }
        }
        keys.sort_unstable();
        keys.dedup();
        let mut samples = Vec::with_capacity(keys.len());
        for (source, id) in keys {
            let index = self
                .slots
                .binary_search_by_key(&(source, id), |s| (s.source, s.camera))
                .map_err(|_| anyhow::anyhow!("missing alternative sample"))?;
            let bytes = &self.slots[index].jpeg;
            samples.push((
                id,
                epoch + source as u64,
                (!bytes.is_empty()).then(|| STANDARD.encode(bytes)),
            ));
        }
        proof["other_edit"] = serde_json::to_value(samples)?;
        Ok(())
    }

    // Bind the eight stills to one original, even when the decision
    // divides two presentations of the same slow-motion picture.
    fn angles(&self, centre: usize, epoch: u64, proof: &mut serde_json::Value) -> Result<()> {
        if self.matched.is_none() {
            return Ok(());
        }
        let source = self
            .replay
            .and_then(|r| r.timestamp(centre as u64))
            .ok_or_else(|| anyhow::anyhow!("angle comparison outside replay"))?;
        let mut angles = Vec::with_capacity(8);
        for s in self.slots.iter().filter(|s| s.source as u64 == source) {
            ensure!(s.camera == angles.len(), "unordered angle comparison");
            angles.push((
                s.camera,
                epoch + source,
                (!s.jpeg.is_empty()).then(|| STANDARD.encode(&s.jpeg)),
            ));
        }
        ensure!(angles.len() == 8, "incomplete angle comparison");
        proof["angles"] = serde_json::to_value(angles)?;
        Ok(())
    }

    pub fn attach(
        mut self,
        rotation: Rotation,
        epoch: u64,
        rows: &[super::proxies::Desk],
        grade: &mut serde_json::Value,
    ) -> Result<()> {
        if self.slots.is_empty() {
            return Ok(());
        }
        if self.matched.is_none() {
            self.slots.sort_unstable_by_key(|r| (r.source, r.camera));
        }
        let proof = &mut grade["programme"]["proof"];
        self.inventory(rows, proof)?;
        self.other_edit(rotation, epoch, proof)?;
        let target = proof["source"]
            .as_u64()
            .context("missing proxy proof target")?;
        let centre = usize::try_from(target)?;
        self.angles(centre, epoch, proof)?;
        let sample = |ordinal: usize| -> Result<&Sample> {
            let source = self
                .replay
                .and_then(|r| r.timestamp(ordinal as u64))
                .map(usize::try_from)
                .transpose()?
                .unwrap_or(ordinal);
            let camera = rotation.camera(ordinal + DELAY);
            let i = self
                .slots
                .binary_search_by_key(&(source, camera), |r| (r.source, r.camera))
                .map_err(|_| anyhow::anyhow!("missing proxy target at {ordinal}"))?;
            let r = &self.slots[i];
            ensure!(
                r.jpeg.is_empty() == (rows[source].gaps & (1 << camera) != 0)
                    && r.jpeg.len() <= MAX_JPEG,
                "inconsistent sampled proxy proof"
            );
            Ok(r)
        };
        if let Some(replay) = self.replay {
            let mut cameras = Vec::new();
            let compact = replay.presentation().count() > super::MAX_CLIP;
            let mut previous = None;
            for ordinal in replay.presentation() {
                let r = sample(usize::try_from(ordinal)?)?;
                let key = (r.camera, r.source);
                let repeat = compact && previous == Some(key);
                previous = Some(key);
                cameras.push((
                    r.camera,
                    epoch + r.source as u64,
                    (!r.jpeg.is_empty()).then(|| {
                        if repeat {
                            "=".to_owned()
                        } else {
                            STANDARD.encode(&r.jpeg)
                        }
                    }),
                ));
            }
            proof["cameras"] = serde_json::json!({"samples":cameras});
        }
        let mut labels = Vec::with_capacity(3);
        let mut images = Vec::with_capacity(3);
        for ordinal in centre - 1..=centre + 1 {
            let r = sample(ordinal)?;
            labels.push((
                r.camera,
                epoch + r.source as u64,
                super::identities(r.camera),
            ));
            images.push((!r.jpeg.is_empty()).then_some(&r.jpeg));
        }
        proof["inputs"] = serde_json::json!({"labels":labels,"jpeg":images});
        Ok(())
    }
}
