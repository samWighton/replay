//! Preserve the complete timing evidence if an optional return sequence
//! would put this rehearsal above the inspector's JSON size limit.
use serde_json::{Value, json};

const LIMIT: usize = 4 * 1024 * 1024;

pub(super) fn encode(mut report: Value) -> String {
    let bytes = report.to_string();
    // The caller appends a newline.
    if bytes.len() < LIMIT {
        return bytes;
    }
    if let Some(images) = report.pointer_mut("/grade/programme/monitor/images") {
        *images = json!({"omitted":"report_limit"});
        return report.to_string();
    }
    bytes
}

#[test]
fn omit_the_whole_sequence_only_when_the_report_would_overflow() {
    let mut report = json!({"grade":{"programme":{"monitor":{"images":{"jpeg_base64":["",null]},"received":1}}}});
    let unused = LIMIT - report.to_string().len();
    let path = "/grade/programme/monitor/images/jpeg_base64/0";
    *report.pointer_mut(path).unwrap() = Value::String("A".repeat(unused - 1));
    assert_eq!(encode(report.clone()).len() + 1, LIMIT);
    *report.pointer_mut(path).unwrap() = Value::String("A".repeat(unused));
    let value: Value = serde_json::from_str(&encode(report)).unwrap();
    let monitor = &value["grade"]["programme"]["monitor"];
    assert_eq!(monitor["received"], 1);
    assert_eq!(monitor["images"], json!({"omitted":"report_limit"}));
}
