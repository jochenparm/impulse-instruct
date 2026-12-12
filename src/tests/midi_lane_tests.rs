use serde_json::{Value, json};

use super::editing_tests::{edit, refusal};
use crate::command::{Author, Session};
use crate::model::ClipId;
use crate::projects::{file::Content, folder};

fn keys() -> Session {
    edit(
        Session::default(),
        json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"bars":1,"notes":[{"start":120,"len":240,"pitch":60}]}
        ]),
    )
}

fn set(lane: Value, points: Value) -> Value {
    json!({"cmd":"set_midi_lane","clip":1,"lane":lane,"points":points})
}

fn midi(s: &Session) -> Value {
    let clip = s.project.clip(ClipId(1)).unwrap().1;
    serde_json::to_value(clip).unwrap()["midi"].clone()
}

#[test]
fn midi_lanes_replace_one_controller_keep_the_last_point_and_round_trip() {
    let empty = keys();
    assert!(midi(&empty).is_null());
    let cc = json!({"kind":"cc","controller":74});
    let bend = json!({"kind":"pitch_bend"});
    let s = edit(
        empty,
        json!([
            set(cc.clone(), json!([{"tick":25,"value":37}])),
            set(
                bend.clone(),
                json!([{"tick":100,"value":-8192,"shape":"linear"},{"tick":300,"value":8191}])
            ),
            set(
                cc.clone(),
                json!([{"tick":70,"value":11},{"tick":0,"value":2},{"tick":70,"value":127}])
            )
        ]),
    );
    let events = midi(&s);
    assert_eq!(events.as_array().unwrap().len(), 4);
    assert_eq!(events[0]["tick"], 0);
    assert_eq!(events[1]["value"], 127);
    assert_eq!(events[2]["shape"], "linear");
    let content = Content::of(&s.project, &s.perf, vec![]);
    let read = folder::read(&folder::files(&content).unwrap()).unwrap();
    assert_eq!(read, content);
    let s = edit(s, json!([set(cc, json!([]))]));
    assert_eq!(midi(&s).as_array().unwrap().len(), 2);
    let s = edit(s, json!([set(bend, json!([]))]));
    assert!(midi(&s).is_null());
}

#[test]
fn ordering_is_bank_program_then_the_other_lanes() {
    let events = [
        json!({"kind":"poly_pressure","key":60}),
        json!({"kind":"cc","controller":32}),
        json!({"kind":"cc","controller":74}),
        json!({"kind":"program"}),
        json!({"kind":"channel_pressure"}),
        json!({"kind":"cc","controller":0}),
    ];
    let commands = events
        .iter()
        .cloned()
        .map(|lane| set(lane, json!([{"tick":0,"value":7}])))
        .collect();
    let s = edit(keys(), Value::Array(commands));
    let points = midi(&s);
    assert_eq!(points[0]["lane"], events[5]);
    assert_eq!(points[1]["lane"], events[1]);
    assert_eq!(points[2]["lane"], events[3]);
    assert_eq!(points.as_array().unwrap().len(), events.len());
    let content = Content::of(&s.project, &s.perf, vec![]);
    let encoded = crate::projects::file::encode(&content, None, false).unwrap();
    assert_eq!(
        crate::projects::file::decode(&encoded).unwrap().content,
        content
    );
    let mut files = folder::files(&content).unwrap();
    let bytes = files.get_mut("tracks/0/clips/1.clip").unwrap();
    let mut clip: Value = serde_json::from_slice(bytes).unwrap();
    clip["midi"].as_array_mut().unwrap().swap(0, 1);
    *bytes = serde_json::to_vec(&clip).unwrap();
    assert!(folder::read(&files).is_err());
}

#[test]
fn points_are_checked_before_replacement_and_obey_locks_and_owners() {
    let s = keys();
    for (lane, tick, value, shape, why) in [
        (
            json!({"kind":"poly_pressure","key":128}),
            0,
            10,
            "step",
            "127",
        ),
        (json!({"kind":"cc","controller":132}), 0, 10, "step", "127"),
        (json!({"kind":"channel_pressure"}), 0, 128, "step", "range"),
        (json!({"kind":"pitch_bend"}), 0, -8193, "step", "range"),
        (json!({"kind":"pitch_bend"}), 0, 8192, "step", "range"),
        (json!({"kind":"program"}), 0, 1, "linear", "step"),
        (json!({"kind":"program"}), 3840, 1, "step", "tick"),
    ] {
        let request = set(lane, json!([{"tick":tick,"value":value,"shape":shape}]));
        assert!(refusal(&s, Author::Api, json!([request])).contains(why));
    }
    let request = set(json!({"kind":"program"}), json!([{"tick":0,"value":4}]));
    let locked = edit(
        s.clone(),
        json!([{"cmd":"lock","target":{"kind":"clip","id":1}}]),
    );
    assert!(matches!(
        super::editing_tests::run(locked, Author::Agent("Keys".into()), json!([request])),
        Err(crate::command::Refusal::Locked(_))
    ));
    let owned = edit(s, json!([{"cmd":"set_owner","track":0,"owner":"Keys"}]));
    assert!(matches!(
        super::editing_tests::run(owned, Author::Agent("Bass".into()), json!([request])),
        Err(crate::command::Refusal::NotYours { .. })
    ));
}
