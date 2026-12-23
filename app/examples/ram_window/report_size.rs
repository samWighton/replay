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
    if let Some(images) = report.pointer_mut("/grade/programme/proof/cameras") {
        *images = json!({"omitted":"report_limit"});
        let smaller = report.to_string();
        if smaller.len() < LIMIT {
            return smaller;
        }
    }
    if let Some(images) = report.pointer_mut("/grade/programme/monitor/images") {
        *images = json!({"omitted":"report_limit"});
        return report.to_string();
    }
    bytes
}

#[test]
fn camera_sequence_yields_to_actual_programme_returns() {
    let report = json!({"grade":{"programme":{
        "proof":{"cameras":{"samples":[[0,123,"A".repeat(LIMIT)]]}},
        "monitor":{"images":{"jpeg_base64":[null,"AQID"]}}
    }}});
    let saved: Value = serde_json::from_str(&encode(report)).unwrap();
    let programme = &saved["grade"]["programme"];
    assert_eq!(programme["proof"]["cameras"]["omitted"], "report_limit");
    assert_eq!(programme["monitor"]["images"]["jpeg_base64"][1], "AQID");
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
