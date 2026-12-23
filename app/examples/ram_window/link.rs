//! Offline payload model. A shard releases a reply only after encoding
//! its entire camera group. Charge the actual size and retain backlog.
use super::proxies::Desk;
use serde_json::{Value, json};
#[path = "link/traffic.rs"]
mod traffic;
use traffic::Traffic;

#[derive(Clone)]
pub(super) struct Reply {
    tick: usize,
    release_us: u64,
    bits: u64,
}

/// One deadline per wall-clock turn, including the camera-only lead-in
/// and the return-only tail. Preserve individual camera release times:
/// coalescing eight replies into one batch would change the FIFO.
pub(super) fn with_return(
    replies: &[Reply],
    rows: &[Desk],
    programme: &Value,
    epoch: u64,
) -> Option<Value> {
    let samples = programme["monitor"]["turn_us"].as_array()?;
    let delay = usize::try_from(programme["first"].as_u64()?.checked_sub(epoch)?).ok()?;
    if delay >= rows.len()
        || samples.len() + super::DELAY != rows.len()
        || rows.iter().any(|r| r.gaps != 0)
    {
        return None;
    }
    let mut joint = rows.to_vec();
    joint.resize(delay + samples.len(), Desk::default());
    let mut sends = Vec::with_capacity(replies.len() + samples.len());
    sends.extend_from_slice(replies);
    for (source, sample) in samples.iter().enumerate() {
        let finish = sample[2].as_u64()?;
        let bits = sample[3].as_u64()?.checked_mul(8)?;
        let tick = source + delay;
        sends.push(Reply {
            tick,
            release_us: tick as u64 * 20_000 + finish,
            bits,
        });
        joint[tick].finish = joint[tick].finish.max(finish);
    }
    Some(estimate(sends, &joint))
}

#[test]
fn return_shares_the_presentation_turn_not_its_original_source() {
    let rows = [Desk {
        finish: 2_000,
        bytes: 1000,
        ..Desk::default()
    }; 15];
    let replies: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| Reply::new(i, r))
        .collect();
    // Two turns overlap. The final return is alone. At 50 Mbit/s the
    // first return joins the last camera batch on turn 13 exactly.
    let mut programme = json!({"first":1013,"monitor":{"turn_us":[
        [0,1,2000,2000],[0,1,2100,1000],[0,1,1000,1000]]}});
    let joint = with_return(&replies, &rows, &programme, 1000).unwrap();
    assert_eq!(
        joint["rates"][0]["peak"],
        json!({"source":13,"batch_bits":24000,"queued_bits":0})
    );
    assert_eq!(joint["rates"][0]["max_us"], 2480);
    programme["monitor"]["turn_us"][2][2] = Value::Null;
    assert!(with_return(&replies, &rows, &programme, 1000).is_none());
}

impl Reply {
    pub fn new(tick: usize, row: &Desk) -> Self {
        Self {
            tick,
            release_us: tick as u64 * 20_000 + row.finish,
            bits: row.bytes as u64 * 8,
        }
    }
}

// Integer Mbit/s = bits per microsecond. Keep fractional service until
// the end of a set; never round each camera up by a microsecond.
fn simulate(replies: &[Reply], mbps: u64, finish: &mut [u64], traffic: Traffic) {
    let mut tail = 0;
    let mut next = 0;
    finish.fill(0);
    for r in replies {
        tail = traffic.advance(tail, &mut next, r.release_us, mbps);
        tail = tail.max(r.release_us * mbps) + r.bits;
        finish[r.tick] = finish[r.tick].max(tail - r.tick as u64 * 20_000 * mbps);
    }
}

fn minimum(replies: &[Reply], finish: &mut [u64], budget: u64, traffic: Traffic) -> Option<u64> {
    let mut passes = |rate| {
        simulate(replies, rate, finish, traffic);
        finish.iter().all(|&bits| bits < budget * rate)
    };
    let (mut low, mut high) = (0, 1000);
    if !passes(high) {
        return None;
    }
    while high - low > 1 {
        let mid = (low + high) / 2;
        if passes(mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    Some(high)
}

pub(super) fn estimate(mut replies: Vec<Reply>, rows: &[Desk]) -> Value {
    if rows.iter().any(|r| r.gaps != 0) {
        return Value::Null;
    }
    replies.sort_unstable_by_key(|r| (r.release_us, r.tick));
    let mut solo = profile(&replies, rows, Traffic::Alone);
    solo["outbound_24mbps"] = json!({
        "burst":profile(&replies,rows,Traffic::Burst),
        "paced":profile(&replies,rows,Traffic::Paced)
    });
    solo
}

fn profile(replies: &[Reply], rows: &[Desk], traffic: Traffic) -> Value {
    let mut finish = vec![0; rows.len()];
    let rates = [50, 75, 100, 150, 250].map(|mbps| {
        simulate(replies, mbps, &mut finish, traffic);
        // Keep the earliest exact maximum before percentile sorting.
        // Simultaneous final releases from a set form one batch; their
        // order inside this timestamp is not measured.
        let peak = finish.iter().copied().max().unwrap();
        let source = finish.iter().position(|&v| v == peak).unwrap();
        let ready = rows[source].finish;
        let batch_bits: u64 = replies
            .iter()
            .filter(|r| r.tick == source && r.release_us == source as u64 * 20_000 + ready)
            .map(|r| r.bits)
            .sum();
        finish.sort_unstable();
        let n = finish.len();
        let late = |budget: u64| n - finish.partition_point(|&v| v < budget * mbps);
        json!({
            "mbps": mbps,
            "peak": {
                "source":source,
                "batch_bits":batch_bits,
                "queued_bits":peak - ready * mbps - batch_bits
            },
            "late_20ms": late(20_000),
            "late_40ms": late(40_000),
            "p95_us": finish[(95*n).div_ceil(100)-1].div_ceil(mbps),
            "max_us": finish[n-1].div_ceil(mbps)
        })
    });
    json!({"rates":rates,"minimum_20ms_mbps":minimum(replies,&mut finish,20_000,traffic),
           "minimum_40ms_mbps":minimum(replies,&mut finish,40_000,traffic)})
}

#[test]
fn missing_jpeg_suppresses_the_estimate_instead_of_lowering_the_rate() {
    let mut rows = [Desk {
        finish: 10_000,
        bytes: 62_500,
        ..Desk::default()
    }];
    let estimate_one = |rows: &[Desk]| estimate(vec![Reply::new(0, &rows[0])], rows);
    let report = estimate_one(&rows);
    assert_eq!(report["rates"][0]["late_20ms"], 1);
    assert_eq!(report["rates"][0]["late_40ms"], 0);
    assert_eq!(report["minimum_20ms_mbps"], 51);
    assert_eq!(
        report["rates"][0]["peak"],
        json!({"source":0,"batch_bits":500000,"queued_bits":0})
    );
    rows[0].gaps = 128;
    assert!(estimate_one(&rows).is_null());
}

#[test]
fn peak_charges_backlog_and_simultaneous_replies_to_their_own_source() {
    let rows = [
        Desk {
            finish: 19_000,
            ..Desk::default()
        },
        Desk {
            finish: 500,
            ..Desk::default()
        },
    ];
    let replies = [
        (0, 19_000, 500_000),
        (1, 20_500, 60_000),
        (1, 20_500, 1_000_000),
    ]
    .map(|(tick, release_us, bits)| Reply {
        tick,
        release_us,
        bits,
    });
    let report = estimate(replies.into(), &rows);
    // 50 Mbit/s sends 75,000 bits before the second set arrives.
    assert_eq!(
        report["rates"][0]["peak"],
        json!({"source":1,"batch_bits":1060000,"queued_bits":425000})
    );
    assert_eq!(report["rates"][0]["max_us"], 30200);
    assert_eq!(report["rates"][4]["peak"]["source"], 0);
}

#[test]
fn backlog_survives_a_tick_and_batches_may_interleave() {
    let replies = [
        Reply {
            tick: 0,
            release_us: 10_000,
            bits: 500_000,
        },
        Reply {
            tick: 1,
            release_us: 20_000,
            bits: 500_000,
        },
        Reply {
            tick: 0,
            release_us: 21_000,
            bits: 1_000,
        },
    ];
    let mut finish = [0; 2];
    simulate(&replies, 25, &mut finish, Traffic::Alone);
    assert_eq!(finish, [50_040 * 25, 30_000 * 25]);
    assert_eq!(minimum(&replies, &mut finish, 20_000, Traffic::Alone), None);
    // At 50 Mbit/s the first reply hits exactly 20 ms, not before.
    assert_eq!(
        minimum(&replies[..1], &mut finish[..1], 20_000, Traffic::Alone),
        Some(51)
    );
}

#[test]
fn paced_traffic_can_help_or_hurt_depending_on_when_jpeg_is_ready() {
    let mut finish = [0];
    for (release, burst, paced) in [(400, 4800, 496), (8000, 8000, 8096)] {
        let input = [Reply {
            tick: 0,
            release_us: release,
            bits: 100_000,
        }];
        for (traffic, start) in [(Traffic::Burst, burst), (Traffic::Paced, paced)] {
            simulate(&input, 100, &mut finish, traffic);
            assert_eq!(finish[0], start * 100 + 100_000);
        }
    }
}
