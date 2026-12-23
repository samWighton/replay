//! Actual independent monitor JPEGs. A missing return occupies its
//! original position; no picture is inferred from Programme proof.
use base64::{Engine, engine::general_purpose::STANDARD};
use replay_processing::proxy::MAX_JPEG;
use serde_json::{Value, json};

pub(super) struct Images {
    first: usize,
    slots: Vec<Vec<u8>>,
}

impl Images {
    pub fn new(insert: replay_pipeline::Insert) -> Self {
        let timeline = insert.presentation();
        let first = usize::try_from(timeline.start).unwrap();
        let slots = timeline
            .map(|_| {
                let mut slot = vec![0xff; MAX_JPEG];
                slot.clear();
                slot
            })
            .collect();
        Self { first, slots }
    }

    pub fn keep(&mut self, i: usize, jpeg: &mut Vec<u8>) {
        if let Some(j) = i.checked_sub(self.first)
            && let Some(slot) = self.slots.get_mut(j)
        {
            std::mem::swap(slot, jpeg);
        }
    }

    // This runs after both monitor and publisher have stopped.
    pub fn report(self) -> Value {
        let images = self
            .slots
            .iter()
            .enumerate()
            .map(|(i, jpeg)| {
                if jpeg.is_empty() {
                    Value::Null
                } else if self.slots.len() > crate::mxl::MAX_CLIP
                    && i > 0
                    && jpeg == &self.slots[i - 1]
                {
                    // Compare actual independent returns, never the edit schedule.
                    Value::String("=".into())
                } else {
                    Value::String(STANDARD.encode(jpeg))
                }
            })
            .collect::<Vec<_>>();
        json!({"jpeg_base64":images})
    }
}

#[test]
fn compact_only_consecutive_identical_received_bytes() {
    let mut s = Images::new(
        replay_pipeline::Insert::at_speed(0..50, 100, replay_pipeline::ReplaySpeed::Quarter)
            .unwrap(),
    );
    for (j, byte) in [1, 1, 1, 2, 0, 2, 2].into_iter().enumerate() {
        if byte != 0 {
            s.keep(100 + j, &mut vec![byte]);
        }
    }
    let report = s.report();
    let rows = report["jpeg_base64"].as_array().unwrap();
    assert_eq!(rows.len(), 200);
    assert_eq!(
        &rows[..7],
        json!(["AQ==", "=", "=", "Ag==", null, "Ag==", "="])
            .as_array()
            .unwrap()
    );
}

#[test]
fn sequence_preserves_absences_and_never_swaps_an_outside_picture() {
    let mut s = Images::new(replay_pipeline::Insert::new(127..131, 574).unwrap());
    let mut jpeg = vec![1, 2, 3];
    s.keep(573, &mut jpeg);
    assert_eq!(jpeg, [1, 2, 3]);
    s.keep(574, &mut jpeg);
    assert!(jpeg.is_empty() && jpeg.capacity() >= MAX_JPEG);
    jpeg.extend([4, 5]);
    s.keep(576, &mut jpeg);
    jpeg.push(6);
    s.keep(578, &mut jpeg);
    assert_eq!(jpeg, [6]);
    assert_eq!(s.report(), json!({"jpeg_base64":["AQID",null,"BAU=",null]}));
}
