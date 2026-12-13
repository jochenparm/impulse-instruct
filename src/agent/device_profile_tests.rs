use std::fs;

use serde_json::{Value, json};

use super::{CHUNK_BYTES, from_file, save_new_profile_in, write_device_profile};
use crate::llm::chat::{Item, Reply, Stop};
use crate::llm::mock::{MockBackend, calls, says};
use crate::midi::device::{DeviceProfile, encode_param, load_profile};

const TOOL: &str = "describe_parameters";

fn parameter(name: &str, max: u16, message: Value) -> Value {
    json!({"name": name, "min": 0, "max": max, "message": message})
}

fn cutoff() -> Value {
    parameter("cutoff", 127, json!({"type": "cc", "controller": 74}))
}

fn describes(parameters: &[Value]) -> Reply {
    calls(&[(TOOL, json!({"parameters": parameters}))])
}

fn generate(reply: Reply) -> Result<DeviceProfile, String> {
    write_device_profile(
        &mut MockBackend::scripted([Ok(reply)]),
        "Tabletop synth",
        "MIDI implementation chart",
    )
}

#[test]
fn produces_named_cc_nrpn_and_unreviewed_sysex_in_device_format() {
    let mut filter = cutoff();
    filter["group"] = json!("Filter");
    let profile = generate(describes(&[
        filter,
        parameter("tone", 16383, json!({"type": "nrpn", "number": 258})),
        parameter(
            "wave", 255,
            json!({"type": "sysex", "template": [240, 125, "channel", "value_msb", "value_lsb", 247]}),
        ),
    ])).unwrap();
    assert_eq!(profile.definition().name, "Tabletop synth");
    assert_eq!(profile.definition().parameters.len(), 3);
    assert_eq!(
        profile.definition().parameters["cutoff"].group.as_deref(),
        Some("Filter")
    );
    assert!(!profile.reviewed());
    assert_eq!(
        encode_param(&profile, "cutoff", 4, 97).unwrap(),
        [[0xb4, 74, 97]]
    );
    assert_eq!(
        encode_param(&profile, "tone", 4, 130).unwrap(),
        [[0xb4, 99, 2], [0xb4, 98, 2], [0xb4, 6, 1], [0xb4, 38, 2]]
    );
    let wave = &profile.definition().parameters["wave"];
    assert_eq!(
        serde_json::to_value(&wave.message).unwrap(),
        json!({"type": "sysex", "template": [125, "channel", "value_msb", "value_lsb"]})
    );
    assert!(encode_param(&profile, "wave", 0, 130).is_err());
}

#[test]
fn splits_pasted_unicode_without_losing_text_and_merges_compatible_answers() {
    // The byte limit falls inside the first non-ASCII character.
    let first = "a".repeat(CHUNK_BYTES - 1);
    let last = "é second section";
    let manual = format!("{first}{last}");
    let other = parameter("pan", 127, json!({"type": "cc", "controller": 10}));

    let mut backend = MockBackend::scripted([
        Ok(describes(&[cutoff()])),
        Ok(describes(&[cutoff(), other])),
    ]);
    let profile = write_device_profile(&mut backend, "Desk", &manual).unwrap();
    assert_eq!(backend.seen.len(), 2);
    for (round, chunk) in backend.seen.iter().zip([first.as_str(), last]) {
        let [Item::User(request)] = &round[..] else {
            panic!("expected one documentation chunk");
        };
        assert!(request.contains("Desk"));
        assert!(request.ends_with(chunk));
    }
    assert_eq!(profile.definition().parameters.len(), 2);
    assert_eq!(
        encode_param(&profile, "pan", 0, 64).unwrap(),
        [[0xb0, 10, 64]]
    );

    let different = parameter("cutoff", 127, json!({"type": "cc", "controller": 71}));
    let mut backend =
        MockBackend::scripted([Ok(describes(&[cutoff()])), Ok(describes(&[different]))]);
    assert!(write_device_profile(&mut backend, "Desk", &manual).is_err());
    assert_eq!(backend.seen.len(), 2);
}

#[test]
fn rejects_partial_extra_and_review_claiming_tool_output() {
    let args = json!({"parameters": [cutoff()]});
    let mut truncated = describes(&[cutoff()]);
    truncated.stop = Stop::MaxTokens;
    for reply in [
        truncated,
        says("The chart has one controller."),
        calls(&[("send_midi", args.clone())]),
        calls(&[(TOOL, args.clone()), (TOOL, args)]),
        calls(&[(TOOL, json!({"parameters": [cutoff()], "reviewed": true}))]),
        describes(&[parameter(
            "cutoff",
            127,
            json!({"type":"cc","controller":255}),
        )]),
        describes(&[]),
    ] {
        assert!(generate(reply).is_err());
    }
}

#[test]
fn enforces_framing_slot_counts_and_wire_length_before_storing_sysex() {
    fn patch(max: u16, template: Value) -> Result<DeviceProfile, String> {
        generate(describes(&[parameter(
            "patch",
            max,
            json!({"type":"sysex", "template":template}),
        )]))
    }
    for (max, template) in [
        (127, json!([125, "value_lsb", 247])),
        (127, json!([240, 125, "value_lsb"])),
        (127, json!([240, 125, 240, "value_lsb", 247])),
        (127, json!([240, 125, "channel", 247])),
        (127, json!([240, 125, "value_lsb", "value_lsb", 247])),
        (255, json!([240, 125, "value_lsb", 247])),
        (
            255,
            json!([240, 125, "value_msb", "value_msb", "value_lsb", 247]),
        ),
    ] {
        assert!(patch(max, template.clone()).is_err(), "accepted {template}");
    }

    let mut wire = vec![json!(1); 256];
    wire[0] = json!(240);
    wire[1] = json!(125);
    wire[254] = json!("value_lsb");
    wire[255] = json!(247);
    assert!(patch(127, json!(wire)).is_ok());
    wire.insert(2, json!(1));
    assert!(patch(127, json!(wire)).is_err());
}

#[test]
fn saves_a_new_unreviewed_file_and_preserves_every_byte_on_collision() {
    let root = std::env::temp_dir().join(format!(
        "km-generated-device-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    let dir = root.join("devices");
    fs::create_dir_all(&dir).unwrap();
    let profile = generate(describes(&[cutoff()])).unwrap();
    let path = save_new_profile_in(&dir, "desk", &profile).unwrap();
    assert_eq!(path, dir.join("desk.json"));
    let loaded = load_profile(&dir, "desk").unwrap();
    assert!(!loaded.reviewed());
    assert_eq!(
        encode_param(&loaded, "cutoff", 1, 21).unwrap(),
        [[0xb1, 74, 21]]
    );

    let mut edited = serde_json::to_value(profile.definition()).unwrap();
    edited["name"] = json!("My edited chart");
    for reviewed in [false, true] {
        let content =
            serde_json::to_string_pretty(&json!({"reviewed": reviewed, "device": edited})).unwrap();
        fs::write(&path, &content).unwrap();
        assert!(save_new_profile_in(&dir, "desk", &profile).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
    }
    assert!(save_new_profile_in(&dir, "../escaped", &profile).is_err());
    assert!(!root.join("escaped.json").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_profile_is_made_from_a_documentation_file_once() {
    let dir = std::env::temp_dir().join(format!("km-device-file-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let chart = dir.join("chart.txt");
    fs::write(&chart, "CC 74: filter cutoff, 0 to 127").unwrap();
    let mut backend = MockBackend::scripted([Ok(describes(&[cutoff()]))]);
    let path = from_file(&mut backend, "Tabletop Synth!", &chart, &dir).unwrap();
    assert!(path.ends_with("tabletop-synth.json"), "{}", path.display());
    let profile = load_profile(&dir, "tabletop-synth").unwrap();
    assert!(!profile.reviewed());
    assert_eq!(profile.definition().name, "Tabletop Synth!");
    // The device and its documentation are what the model was given.
    let Item::User(asked) = &backend.seen[0][0] else {
        panic!("no request")
    };
    assert_eq!(
        asked,
        "Device: Tabletop Synth!\n\nCC 74: filter cutoff, 0 to 127"
    );

    // It is there now: asking again fails before a model is called.
    let mut unused = MockBackend::scripted([]);
    let why = from_file(&mut unused, "tabletop synth", &chart, &dir).unwrap_err();
    assert!(why.contains("is there already"), "{why}");
    assert!(unused.seen.is_empty());
    fs::write(dir.join("desk.review"), "{}").unwrap();
    let why = from_file(&mut unused, "Desk", &chart, &dir).unwrap_err();
    assert!(why.contains("review for desk"), "{why}");
    assert!(!dir.join("desk.json").exists());
    assert!(unused.seen.is_empty());
    // So does a file that cannot be read.
    let why = from_file(&mut unused, "Other", &dir.join("missing.txt"), &dir).unwrap_err();
    assert!(why.contains("missing.txt"), "{why}");
    assert!(unused.seen.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn program_lists_are_zero_based_and_can_stand_alone() {
    let extract = |number| {
        generate(calls(&[(
            TOOL,
            json!({
                "parameters":[], "programs":[{"number":number,"name":"Warm Pad"}]
            }),
        )]))
    };
    let profile = extract(7).unwrap();
    assert_eq!(profile.definition().programs.get(&7).unwrap(), "Warm Pad");
    assert!(extract(128).is_err());
    let old = generate(calls(&[(
        TOOL,
        json!({
            "parameters":[cutoff()], "programs":null
        }),
    )]))
    .unwrap();
    assert!(old.definition().programs.is_empty());
}
