//! Independent Programme observations for every presentation in the insert.
use super::Offer;
use serde::Deserialize;

#[derive(Deserialize)]
struct Packet {
    dispatch_grain: u64,
    first_grain: u64,
    returns: Vec<(Option<u64>, Option<u8>)>,
}

pub(super) struct Coverage {
    pub text: String,
    pub warning: bool,
}

impl Coverage {
    pub fn unknown() -> Self {
        Self {
            text: "Full replay return unconfirmed · Check the rehearsal report".into(),
            warning: true,
        }
    }

    pub fn read(
        o: &Offer,
        take: bool,
        output: u64,
        bytes: &[u8],
        sample: Option<(Option<u64>, Option<u8>)>,
    ) -> Option<Self> {
        let packet: Packet = serde_json::from_slice(bytes).ok()?;
        let change = o.first_change - o.entry;
        if packet.dispatch_grain != o.dispatch_grain
            || packet.first_grain.checked_add(change) != Some(output)
            || packet.returns.len() as u64 != o.outputs
            || sample.is_some_and(|s| packet.returns[change as usize] != s)
        {
            return None;
        }
        let (mut black, mut missed, mut late) = (0, 0, 0);
        let mut first = None;
        for (i, (time, camera)) in packet.returns.into_iter().enumerate() {
            let id = o.angle(take, o.entry + i as u64) as u8 - b'A';
            match (time, camera) {
                (None, None) => missed += 1,
                (Some(_), None) => black += 1,
                (Some(_), Some(c)) if c == id && o.held & (1 << id) != 0 => {}
                _ => return None,
            }
            if time.is_some_and(|us| us >= 20_000) {
                late += 1;
            }
            if black + late + missed > 0 {
                first.get_or_insert((i, char::from(b'A' + id)));
            }
        }
        Some(if let Some((i, angle)) = first {
            let mut counts = Vec::new();
            for (n, label) in [(black, "black"), (missed, "missed"), (late, "late")] {
                if n > 0 {
                    counts.push(format!("{n} {label}"));
                }
            }
            Self {
                warning: true,
                text: format!(
                    "Replay return: {} · First at {:.2} s on {angle}",
                    counts.join(", "),
                    i as f64 / 50.
                ),
            }
        } else {
            Self {
                warning: false,
                text: format!(
                    "Replay return · All {} pictures verified on time",
                    o.outputs
                ),
            }
        })
    }
}

#[test]
fn whole_replay_checks_the_last_shot_even_when_the_change_was_clean() {
    let offer = Offer {
        comparison: None,
        held: 255,
        dispatch_grain: 1000,
        deadline_mono_us: 100,
        entry: 500,
        outputs: 4,
        first_change: 502,
        previous: (1, 503, 0),
        requested: (1, 502, 7),
        previous_second: None,
        requested_second: None,
    };
    assert!(offer.valid(1));
    let read = |rows: serde_json::Value| {
        let p = serde_json::json!({"dispatch_grain":1000,"first_grain":1014,"returns":rows});
        Coverage::read(
            &offer,
            false,
            1016,
            p.to_string().as_bytes(),
            Some((Some(3), Some(1))),
        )
    };
    let mut rows = serde_json::json!([[1, 1], [2, 1], [3, 1], [4, 0]]);
    assert!(!read(rows.clone()).unwrap().warning);
    rows[3] = serde_json::json!([4, 7]);
    assert!(read(rows.clone()).is_none());
    rows[3] = serde_json::json!([20000, null]);
    assert_eq!(
        read(rows.clone()).unwrap().text,
        "Replay return: 1 black, 1 late · First at 0.06 s on A"
    );
    rows[0] = serde_json::json!([null, null]);
    assert!(read(rows.clone()).unwrap().text.contains("1 missed"));
    rows[2] = serde_json::json!([2, 1]);
    assert!(read(rows.clone()).is_none());
    assert!(read(serde_json::json!([])).is_none());
}
