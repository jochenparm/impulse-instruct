use crate::midi::device::{DeviceDefinition, DeviceProfile, encode_param, load_profile};
use serde_json::{Value, json};

fn definition() -> Value {
    json!({
        "name": "Rack synth",
        "parameters": {
            "cutoff": {"min": 1, "max": 126, "message": {"type": "cc", "controller": 74}},
            "tone": {"min": 0, "max": 16383, "message": {"type": "nrpn", "number": 258}},
            "shape": {"min": 0, "max": 255, "message": {"type": "sysex",
                "template": [125, "channel", 1, "value_msb", "value_lsb"]}}
        }
    })
}

fn unreviewed(v: Value) -> Result<DeviceProfile, String> {
    let device = serde_json::from_value(v).map_err(|e| e.to_string())?;
    DeviceProfile::unreviewed(device)
}

#[test]
fn named_cc_and_nrpn_have_distinct_message_boundaries_and_use_the_requested_channel() {
    let profile = unreviewed(definition()).unwrap();
    assert_eq!(
        encode_param(&profile, "cutoff", 0, 1).unwrap(),
        [[0xB0, 74, 1]]
    );
    assert_eq!(
        encode_param(&profile, "tone", 15, 515).unwrap(),
        [[0xBF, 99, 2], [0xBF, 98, 2], [0xBF, 6, 4], [0xBF, 38, 3]]
    );
    assert!(encode_param(&profile, "cutoff", 2, 0).is_err());
    assert!(encode_param(&profile, "cutoff", 2, 127).is_err());
    assert!(encode_param(&profile, "tone", 16, 0).is_err());
    assert!(encode_param(&profile, "missing", 0, 0).is_err());
}

#[test]
fn generated_sysex_needs_review_of_the_device_file() {
    let mut device = definition();
    device["reviewed"] = true.into();
    assert!(serde_json::from_value::<DeviceDefinition>(device).is_err());
    let draft = unreviewed(definition()).unwrap();
    assert!(encode_param(&draft, "shape", 2, 129).is_err());

    let dir = std::env::temp_dir().join(format!("km-device-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("synth.json");
    let mut saved = serde_json::to_value(draft).unwrap();
    std::fs::write(&file, saved.to_string()).unwrap();
    let loaded = load_profile(&dir, "synth").unwrap();
    assert!(!loaded.reviewed());
    assert!(encode_param(&loaded, "shape", 2, 129).is_err());
    saved["reviewed"] = true.into();
    std::fs::write(&file, saved.to_string()).unwrap();
    let reviewed = load_profile(&dir, "synth").unwrap();
    assert_eq!(reviewed.definition().name, "Rack synth");
    assert_eq!(
        encode_param(&reviewed, "shape", 2, 129).unwrap(),
        [[240, 125, 2, 1, 1, 1, 247]]
    );

    saved["device"]["parameters"]["shape"]["message"]["template"] = json!([125, 248, "value_lsb"]);
    std::fs::write(&file, saved.to_string()).unwrap();
    assert!(load_profile(&dir, "synth").is_err());
    assert!(
        load_profile(&dir, "../synth")
            .unwrap_err()
            .contains("invalid device profile ID")
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bad_addresses_ranges_names_and_incomplete_templates_are_rejected() {
    for (field, bad) in [
        ("/name", json!(" ")),
        ("/parameters/cutoff/max", json!(128)),
        ("/parameters/cutoff/max", json!(0)),
        ("/parameters/cutoff/message/controller", json!(128)),
        ("/parameters/tone/message/number", json!(16384)),
        ("/parameters/tone/max", json!(16384)),
        ("/parameters/shape/message/template", json!([125, 4])),
        (
            "/parameters/shape/message/template",
            json!([0, "value_msb", "value_lsb"]),
        ),
        (
            "/parameters/shape/message/template",
            json!([125, "value_lsb"]),
        ),
        (
            "/parameters/shape/message/template",
            json!([125, 240, "value_msb", "value_lsb"]),
        ),
    ] {
        let mut device = definition();
        *device.pointer_mut(field).unwrap() = bad.clone();
        assert!(unreviewed(device).is_err(), "{field} accepted {bad}");
    }
}
