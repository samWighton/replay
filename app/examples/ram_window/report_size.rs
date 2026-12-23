//! Preserve the complete timing evidence if an optional return sequence
//! would put this rehearsal above the inspector's JSON size limit.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

const LIMIT: usize = 4 * 1024 * 1024;

// Preserve existing reports when they fit. For larger reports first
// reclaim space from the six numeric byte arrays before dropping any
// camera or Programme samples. This only runs after play has stopped.
fn compact(report: &mut Value) -> bool {
    let mut changed = false;
    for path in [
        "/grade/programme/proof/jpeg",
        "/grade/programme/proof/inputs/jpeg",
    ] {
        let Some(Value::Array(triple)) = report.pointer_mut(path) else {
            continue;
        };
        for image in triple {
            if let Value::Array(bytes) = image {
                let Some(packed) = bytes
                    .iter()
                    .map(|b| u8::try_from(b.as_u64()?).ok())
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                *image = Value::String(STANDARD.encode(packed));
                changed = true;
            }
        }
    }
    changed
}

// Fixed-width, complete numeric rows only. If any field is missing or
// too large, keep the entire lane in JSON including all its outliers.
fn words(rows: &[Value], width: usize) -> Option<String> {
    let mut bytes = Vec::with_capacity(rows.len() * width * 2);
    for row in rows {
        let fields = if width == 1 {
            std::slice::from_ref(row)
        } else {
            row.as_array()?.as_slice()
        };
        if fields.len() != width {
            return None;
        }
        for field in fields {
            bytes.extend(u16::try_from(field.as_u64()?).ok()?.to_le_bytes());
        }
    }
    Some(format!("le16:{}", STANDARD.encode(bytes)))
}

fn compact_timings(report: &mut Value) -> bool {
    let mut changed = false;
    for (path, width) in [
        ("/capture_finish_us/samples", 1),
        ("/publisher_finish_us/samples", 1),
        ("/proxy_finish_us/samples", 1),
        ("/desk/finish_us/samples", 1),
        ("/ingest_finish_us", 1),
        ("/grade/programme/early_copy_us", 2),
        ("/grade/programme/turn_us", 3),
        ("/grade/programme/monitor/turn_us", 4),
    ] {
        if let Some(lane) = report.pointer_mut(path)
            && let Some(rows) = lane.as_array()
            && rows.len() >= 100
            && let Some(encoded) = words(rows, width)
            && encoded.len() + 2 < lane.to_string().len()
        {
            *lane = Value::String(encoded);
            changed = true;
        }
    }
    changed
}

pub(super) fn encode(mut report: Value) -> String {
    let mut bytes = report.to_string();
    // The caller appends a newline.
    if bytes.len() < LIMIT {
        return bytes;
    }
    if compact(&mut report) {
        bytes = report.to_string();
        if bytes.len() < LIMIT {
            return bytes;
        }
    }
    if compact_timings(&mut report) {
        bytes = report.to_string();
        if bytes.len() < LIMIT {
            return bytes;
        }
    }
    for field in ["angles", "other_edit"] {
        if let Some(Value::Object(proof)) = report.pointer_mut("/grade/programme/proof")
            && proof.remove(field).is_some()
        {
            bytes = report.to_string();
            if bytes.len() < LIMIT {
                return bytes;
            }
        }
    }
    if let Some(images) = report.pointer_mut("/grade/programme/proof/cameras") {
        *images = json!({"omitted":"report_limit"});
        bytes = report.to_string();
        if bytes.len() < LIMIT {
            return bytes;
        }
    }
    if let Some(images) = report.pointer_mut("/grade/programme/monitor/images") {
        *images = json!({"omitted":"report_limit"});
        return report.to_string();
    }
    bytes
}

#[test]
fn large_reports_preserve_every_numeric_timing_and_keep_sparse_rows_verbatim() {
    assert_eq!(words(&[json!([0, 1, 65535])], 3).unwrap(), "le16:AAABAP//");
    for invalid in [
        json!(null),
        json!([0]),
        json!([null, 1]),
        json!([65536, 1]),
        json!([0, -1]),
    ] {
        assert!(words(&[invalid], 2).is_none());
    }
    let mut report = json!({"capture_finish_us":{"samples":vec![19999;30000]},
        "grade":{"programme":{"early_copy_us":vec![json!([500,1000]);29988],
            "monitor":{"turn_us":vec![json!([20,600,null,0]);29988]},
            "proof":{"other_edit":[[0,100,"kept"]]}}}});
    assert_eq!(encode(report.clone()), report.to_string());
    report["padding"] = Value::String("x".repeat(LIMIT - report.to_string().len()));
    let saved = encode(report.clone());
    assert!(saved.len() < LIMIT);
    let saved: Value = serde_json::from_str(&saved).unwrap();
    assert!(saved["capture_finish_us"]["samples"].is_string());
    let p = &saved["grade"]["programme"];
    assert!(p["early_copy_us"].is_string());
    assert_eq!(p["monitor"], report["grade"]["programme"]["monitor"]);
    assert_eq!(p["proof"], report["grade"]["programme"]["proof"]);
}

#[test]
fn compact_proof_before_sacrificing_a_sequence() {
    let mut report = json!({"grade":{"programme":{"proof":{
        "jpeg":[[255,254,1],null,[2]],
        "inputs":{"jpeg":[null,[1,2,3],[4,5,6]]},
        "cameras":{"samples":"kept"}
    }}}});
    assert_eq!(encode(report.clone()), report.to_string());
    report["padding"] = Value::String("x".repeat(LIMIT - report.to_string().len() - 13));
    assert!(report.to_string().len() >= LIMIT);
    let encoded = encode(report);
    assert!(encoded.len() < LIMIT);
    let saved: Value = serde_json::from_str(&encoded).unwrap();
    let proof = &saved["grade"]["programme"]["proof"];
    assert_eq!(proof["jpeg"], json!(["//4B", null, "Ag=="]));
    assert_eq!(proof["inputs"]["jpeg"], json!([null, "AQID", "BAUG"]));
    assert_eq!(proof["cameras"]["samples"], "kept");
}

#[test]
fn discard_extra_angles_before_either_edit() {
    let report = json!({"grade":{"programme":{"proof":{
        "angles":[[0,100,"A".repeat(LIMIT)]],"other_edit":[[1,100,"keep"]],
        "cameras":{"samples":"selected"}
    }}}});
    let saved: Value = serde_json::from_str(&encode(report)).unwrap();
    let proof = &saved["grade"]["programme"]["proof"];
    assert!(proof.get("angles").is_none());
    assert_eq!(proof["other_edit"][0][2], "keep");
    assert_eq!(proof["cameras"]["samples"], "selected");
}

#[test]
fn other_edit_yields_to_the_selected_camera_and_return() {
    let report = json!({"grade":{"programme":{"proof":{
        "other_edit":[[1,100,"A".repeat(LIMIT)]],
        "cameras":{"samples":"selected"}
    }}}});
    let saved: Value = serde_json::from_str(&encode(report)).unwrap();
    let proof = &saved["grade"]["programme"]["proof"];
    assert!(proof.get("other_edit").is_none());
    assert_eq!(proof["cameras"]["samples"], "selected");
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
