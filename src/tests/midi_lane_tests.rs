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
fn retaining_a_dormant_midi_tail_is_explicit_and_preserves_the_visible_ramp() {
    use crate::command::catalog::{COMMAND_TOOLS, from_named};
    use crate::model::{MidiLane, MidiPoint};

    let s = keys();
    let mut args = json!({
        "clip": 1, "lane": {"kind":"cc","controller":11},
        "points": [{"tick":0,"value":0,"shape":"linear"},
                   {"tick":7680,"value":100},
                   {"tick":245760,"value":64},
                   {"tick":u32::MAX - 1,"value":32}]
    });
    let command = |v: &Value| from_named("set_midi_lane", v.as_object().unwrap().clone()).unwrap();
    assert!(
        COMMAND_TOOLS["set_midi_lane"]
            .description
            .contains("allow_tail")
    );
    for default in [Value::Null, json!(false)] {
        args["allow_tail"] = default;
        assert!(refusal(&s, Author::Api, json!([command(&args)])).contains("tick"));
    }
    args["allow_tail"] = json!(true);
    let s = edit(s, json!([command(&args)]));
    let clip = s.project.clip(ClipId(1)).unwrap().1;
    let events: Vec<_> = clip
        .midi_lane(MidiLane::Control { controller: 11 })
        .collect();
    assert_eq!(clip.len, 3840);
    assert_eq!(MidiPoint::at(&events, 1920).unwrap().value, 25);
    assert_eq!(events[2].tick, 245760);
    assert_eq!(events[3].tick, u32::MAX - 1);
    let longer = edit(
        s.clone(),
        json!([{"cmd":"set_clip_length","clip":1,"len":9600}]),
    );
    assert_eq!(midi(&longer), midi(&s));
    assert_eq!(MidiPoint::at(&events, 7680).unwrap().value, 100);
    args["points"][3]["tick"] = json!(u32::MAX);
    assert!(refusal(&s, Author::Api, json!([command(&args)])).contains("tick"));
    args["points"][3] = json!({"tick":9000,"value":128});
    assert!(refusal(&s, Author::Api, json!([command(&args)])).contains("range"));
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

fn points(session: &Session, clip: u32, lane: crate::model::MidiLane) -> Vec<(u32, i16)> {
    session
        .project
        .clip(ClipId(clip))
        .unwrap()
        .1
        .midi_lane(lane)
        .map(|p| (p.tick, p.value))
        .collect()
}

fn expressive() -> Session {
    edit(
        keys(),
        json!([
            set(
                json!({"kind":"cc","controller":2}),
                json!([{"tick":100,"value":10,"shape":"linear"},{"tick":1100,"value":110}])
            ),
            set(
                json!({"kind":"poly_pressure","key":60}),
                json!([{"tick":120,"value":34}])
            ),
            set(json!({"kind":"program"}), json!([{"tick":960,"value":12}]))
        ]),
    )
}

#[test]
fn duplicate_quantize_and_transpose_keep_controllers_with_their_notes() {
    use crate::model::MidiLane::PolyPressure;
    let s = expressive();
    let edited = edit(
        s.clone(),
        json!([
            {"cmd":"duplicate_clip","clip":1},
            {"cmd":"quantize","clip":2,"grid":240,"strength":1.0,"ends":false},
            {"cmd":"transpose","clip":2,"semitones":12}
        ]),
    );
    assert_eq!(midi(&edited), midi(&s));
    assert_eq!(points(&edited, 2, PolyPressure { key: 72 }), [(120, 34)]);
    assert!(points(&edited, 2, PolyPressure { key: 60 }).is_empty());
    assert_eq!(
        points(
            &edited,
            2,
            crate::model::MidiLane::Control { controller: 2 }
        ),
        [(100, 10), (1100, 110)]
    );
    let limits = edit(
        s,
        json!([set(
            json!({"kind":"poly_pressure","key":125}),
            json!([{"tick":0,"value":1}])
        )]),
    );
    assert!(
        refusal(
            &limits,
            Author::User,
            json!([{"cmd":"transpose","clip":1,"semitones":5}])
        )
        .contains("pressure")
    );
}

#[test]
fn selected_notes_share_pressure_without_overwriting_another_key() {
    use crate::model::MidiLane::PolyPressure;
    let s = edit(
        expressive(),
        json!([{"cmd":"add_notes","clip":1,"notes":[{"start":600,"len":200,"pitch":60}]}]),
    );
    let move_one = json!([{"cmd":"transpose","clip":1,"ids":[1],"semitones":12}]);
    let both = edit(s.clone(), move_one.clone());
    for key in [60, 72] {
        assert_eq!(points(&both, 1, PolyPressure { key }), [(120, 34)]);
    }
    let occupied = edit(
        s,
        json!([set(
            json!({"kind":"poly_pressure","key":72}),
            json!([{"tick":5,"value":65}])
        )]),
    );
    assert!(refusal(&occupied, Author::User, move_one).contains("merge"));
    let all = edit(
        occupied,
        json!([{"cmd":"transpose","clip":1,"semitones":12}]),
    );
    assert_eq!(points(&all, 1, PolyPressure { key: 72 }), [(120, 34)]);
    assert_eq!(points(&all, 1, PolyPressure { key: 84 }), [(5, 65)]);
}

#[test]
fn splitting_chases_a_ramp_but_never_invents_a_program_before_its_first_point() {
    use crate::model::MidiLane::*;
    let s = edit(
        expressive(),
        json!([{"cmd":"split_clip","clip":1,"at":600}]),
    );
    assert!(points(&s, 1, Program).is_empty());
    assert_eq!(points(&s, 2, Program), [(360, 12)]);
    assert_eq!(
        points(&s, 2, Control { controller: 2 }),
        [(0, 60), (500, 110)]
    );
    assert_eq!(points(&s, 2, PolyPressure { key: 60 }), [(0, 34)]);
    let left = points(&s, 1, Control { controller: 2 });
    assert_eq!(left[0], (100, 10));
    assert_eq!(left.last().unwrap().1, 60);
}

#[test]
fn joining_respects_offsets_trims_repeats_and_the_gap_between_placements() {
    use crate::model::MidiLane::*;
    let s = edit(
        expressive(),
        json!([
            {"cmd":"place_clip","clip":1,"start":240,"offset":600,"len":4200},
            {"cmd":"place_clip","clip":1,"start":4800,"offset":1200,"len":240},
            {"cmd":"join_placements","track":0,"from":240,"to":4800}
        ]),
    );
    assert_eq!(points(&s, 2, Program), [(360, 12), (4560, 12)]);
    let cc = points(&s, 2, Control { controller: 2 });
    assert_eq!(&cc[..3], &[(0, 60), (500, 110), (3340, 10)]);
    assert_eq!(&cc[3..], &[(4199, 96), (4560, 110)]);
    let joined = s.project.clip(ClipId(2)).unwrap().1;
    let end = joined.midi_lane(Control { controller: 2 }).nth(3).unwrap();
    assert_eq!(end.shape, crate::model::MidiShape::Step);
}

#[test]
fn cut_ramps_keep_every_pedal_transition_and_signed_bend_through_join_and_reopen() {
    use crate::model::{MidiLane::*, MidiPoint};
    let s = edit(
        keys(),
        json!([
            set(
                json!({"kind":"cc","controller":64}),
                json!([{"tick":0,"value":63,"shape":"linear"},{"tick":960,"value":64}])
            ),
            set(
                json!({"kind":"pitch_bend"}),
                json!([{"tick":0,"value":8191,"shape":"linear"},{"tick":960,"value":-8192}])
            ),
        ]),
    );
    let cut = edit(
        s.clone(),
        json!([
            {"cmd":"split_clip","clip":1,"at":600},
            {"cmd":"split_clip","clip":1,"at":360}
        ]),
    );
    let joined = edit(
        s.clone(),
        json!([
            {"cmd":"place_clip","clip":1,"start":0,"offset":360,"len":600},
            {"cmd":"place_clip","clip":1,"start":720,"offset":0,"len":600},
            {"cmd":"join_placements","track":0,"from":0,"to":720}
        ]),
    );
    let content = Content::of(&joined.project, &joined.perf, vec![]);
    let read = folder::read(&folder::files(&content).unwrap()).unwrap();
    assert_eq!(read, content);
    for lane in [Control { controller: 64 }, PitchBend] {
        let values = |s: &Session, clip, from, len| {
            let points: Vec<_> = s
                .project
                .clip(ClipId(clip))
                .unwrap()
                .1
                .midi_lane(lane)
                .collect();
            (from..from + len)
                .map(|t| MidiPoint::at(&points, t).unwrap().value)
                .collect::<Vec<_>>()
        };
        let original = values(&s, 1, 0, 960);
        if lane == (Control { controller: 64 }) {
            assert_eq!(original[479..481], [63, 64]);
        }
        assert_eq!(values(&cut, 1, 0, 360), original[..360]);
        assert_eq!(values(&cut, 3, 0, 240), original[360..600]);
        assert_eq!(values(&cut, 2, 0, 360), original[600..]);
        assert_eq!(values(&joined, 2, 0, 600), original[360..]);
        assert_eq!(values(&joined, 2, 720, 600), original[..600]);
    }
}

#[test]
fn a_program_beyond_the_shortened_loop_moves_to_the_right_half() {
    use crate::model::{MidiLane::Program, MidiShape};
    let s = edit(
        keys(),
        json!([
            set(json!({"kind":"program"}), json!([{"tick":3200,"value":23,"shape":null}])),
            {"cmd":"set_clip_length","clip":1,"len":1920},
            {"cmd":"split_clip","clip":1,"at":960},
            {"cmd":"set_clip_length","clip":2,"len":2880}
        ]),
    );
    assert!(points(&s, 1, Program).is_empty());
    assert_eq!(points(&s, 2, Program), [(2240, 23)]);
    let p = s.project.clip(ClipId(2)).unwrap().1.midi[0].point;
    assert_eq!(p.shape, MidiShape::Step);
}
