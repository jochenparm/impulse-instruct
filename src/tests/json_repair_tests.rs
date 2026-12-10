// ─── tests/json_repair_tests.rs ──────────────────────────────────────────────
// Repairing model replies into JSON: code fences, prose around the object,
// truncation, and brackets inside strings.

use crate::llm::json_repair::repair_json;

#[test]
fn repair_json_ignores_brackets_inside_strings() {
    // A `{` or `[` inside a string must not fake-open the depth counter
    // and trigger a phantom close.  This is the classic pitfall of a
    // naive bracket counter.
    let s = r#"{"note": "open { and [ here", "bass": {"cutoff": 0.4}}"#;
    let v = repair_json(s).expect("must parse clean");
    assert_eq!(
        v.get("note").and_then(|n| n.as_str()),
        Some("open { and [ here")
    );
}

#[test]
fn repair_json_trims_trailing_separators_before_closing() {
    // Model sometimes stops mid-comma — the trailing-strip pre-pass is
    // what makes bracket-closing on `{…},` produce valid JSON instead of
    // `{…},}`.
    let s = r#"{"bass": {"cutoff": 0.3},"#;
    let v = repair_json(s).expect("trailing comma should be stripped");
    assert!(v.get("bass").is_some());
}

#[test]
fn repair_json_strips_code_fence() {
    let v = repair_json("```json\n{\"bpm\": 140}\n```").unwrap();
    assert_eq!(v["bpm"], 140);
}

#[test]
fn repair_json_skips_leading_and_trailing_prose() {
    let v =
        repair_json("Here you go:\n{\"bpm\": 140, \"s\": \"a } b\"}\nHope that helps!").unwrap();
    assert_eq!(v["bpm"], 140);
    assert_eq!(v["s"], "a } b");
}

#[test]
fn repair_json_still_closes_a_truncated_object() {
    let v = repair_json("{\"bpm\": 140, \"seq\": [1, 2").unwrap();
    assert_eq!(v["bpm"], 140);
}
