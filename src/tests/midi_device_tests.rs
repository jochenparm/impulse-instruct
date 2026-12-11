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
    // A template of `len` payload bytes; the frame adds F0 and F7.
    let long = |len: usize| {
        let mut template = vec![json!(125), json!("channel"), json!(1), json!("value_msb")];
        template.resize(len - 1, json!(0));
        template.push(json!("value_lsb"));
        Value::Array(template)
    };
    for (field, bad) in [
        ("/name", json!(" ")),
        ("/parameters/cutoff/max", json!(128)),
        ("/parameters/cutoff/max", json!(0)),
        ("/parameters/cutoff/message/controller", json!(128)),
        ("/parameters/tone/message/number", json!(16384)),
        ("/parameters/tone/max", json!(16384)),
        ("/parameters/shape/message/template", json!([125, 4])),
        ("/parameters/shape/message/template", long(255)),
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
    let mut longest = definition();
    *longest
        .pointer_mut("/parameters/shape/message/template")
        .unwrap() = long(254);
    unreviewed(longest).unwrap();
}

#[test]
fn the_monitor_keeps_the_profile_name_on_reviewed_sysex() {
    use crate::midi::monitor::{Dir, Filter, Monitor, Observed, Tap};
    let monitor = Monitor::default();
    monitor.push([Tap {
        at: std::time::Instant::now(),
        dir: Dir::Out,
        client: 20,
        port: 1,
        msg: Observed::SysEx { sysex_bytes: 8 },
        parameter: Some("Rack synth · shape".into()),
        profile: None,
        sysex: Vec::new(),
    }]);
    let row = &monitor.since(0, &Filter::default(), 1)[0];
    assert_eq!(row.parameter.as_deref(), Some("Rack synth · shape"));
    assert_eq!(monitor.stats()[0].kinds["sysex"], 1);
}

#[test]
#[ignore = "needs the ALSA sequencer"]
fn midi_device_reaches_a_software_port_with_reviewed_sysex_and_a_named_monitor_record() {
    use crate::midi::{device::ParameterSend, io::MidiRequest, monitor::Filter};
    use alsa::seq::{EventType, PortCap, PortType, Seq};
    use std::time::{Duration, Instant};

    let seq = Seq::open(None, None, true).expect("ALSA sequencer");
    seq.set_client_name(c"km device profile test").unwrap();
    seq.create_simple_port(
        c"sink",
        PortCap::WRITE | PortCap::SUBS_WRITE,
        PortType::MIDI_GENERIC,
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!("km-device-loop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("synth.json");
    std::fs::write(
        &file,
        json!({"reviewed": true, "device": definition()}).to_string(),
    )
    .unwrap();
    let profile = load_profile(&dir, "synth").unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let param = ParameterSend::prepare(&profile, "shape", 2, 129).unwrap();
    let (handle, _clock, _) = crate::conductor::spawn(Default::default(), Box::new(|_| true));
    let (_events, incoming) = rtrb::RingBuffer::new(8);
    crate::midi::io::spawn(incoming, handle.clone());
    let shared = handle.shared();
    let port = "km device profile test:sink";
    let until = Instant::now() + Duration::from_secs(3);
    while !shared
        .routing()
        .ports
        .iter()
        .any(|p| p.output && p.name == port)
    {
        assert!(Instant::now() < until, "test port missing");
        std::thread::sleep(Duration::from_millis(5));
    }
    shared
        .midi(MidiRequest::Device {
            port: port.into(),
            param,
        })
        .unwrap();
    let mut input = seq.input();
    loop {
        if let Ok(ev) = input.event_input()
            && ev.get_type() == EventType::Sysex
        {
            assert_eq!(ev.get_ext().unwrap(), [240, 125, 2, 1, 1, 1, 247]);
            break;
        }
        assert!(Instant::now() < until, "SysEx did not arrive");
        std::thread::sleep(Duration::from_millis(5));
    }
    loop {
        let rows = shared.monitor.since(0, &Filter::default(), 10);
        if rows
            .iter()
            .any(|r| r.parameter.as_deref() == Some("Rack synth · shape"))
        {
            break;
        }
        assert!(Instant::now() < until, "named record missing");
        std::thread::sleep(Duration::from_millis(5));
    }
}
