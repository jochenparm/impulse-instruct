use super::{App, Opts, json};
use alsa::seq::{Addr, EvCtrl, EventType, PortCap, PortType, Seq};
use serde_json::Value;
use std::path::PathBuf;

fn open_devices(midi_input: Option<Addr>) -> (App, PathBuf, Value) {
    let app = App::start(Opts {
        private_midi: true,
        midi_input,
        ..Opts::default()
    });
    let dir = app.dir.join("data/devices");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("synth.json");
    let profile = json!({"device":{"name":"Tabletop synth", "programs":{"0":"Night pad","7":"Warm strings"},
    "parameters":{
        "Cutoff":{"group":"Filter","min":1,"max":127,"message":{"type":"cc","controller":74}},
        "Resonance":{"group":"Filter","min":0,"max":127,"message":{"type":"cc","controller":71}},
        "Attack":{"group":"Amp","min":0,"max":127,"message":{"type":"cc","controller":73}},
        "Tone":{"group":"Amp","min":0,"max":16383,"message":{"type":"nrpn","number":258}},
        "Shape":{"min":0,"max":255,"message":{"type":"sysex","template":[125,"channel",1,"value_msb","value_lsb"]}},
        "Depth":{"min":0,"max":127,"message":{"type":"sysex","template":[125,"channel",2,"value_lsb"]}}
    }}});
    std::fs::write(&file, profile.to_string()).unwrap();
    let click = |id: &str| app.click(&app.by_id(id));
    click("view.studio");
    click("studio.devices");
    (app, file, profile)
}

#[test]
#[ignore = "hardware profile review on a private display"]
fn ci_next_studio_profile_reviews() {
    let (app, file, mut profile) = open_devices(None);
    let click = |id: &str| app.click(&app.by_id(id));
    let shape = "studio.sysex.Shape.review";
    let reviewed = |id: &str, expected: bool| {
        app.until("visible review status", 5., |app| {
            (app.tree().by_id(id)?.toggled == Some(expected)).then_some(())
        });
    };
    reviewed(shape, false);
    assert!(app.by_id("studio.program.7").disabled);
    assert!(app.by_id("studio.knob.Cutoff").disabled);
    assert_eq!(
        app.by_id("studio.sysex.Shape.frame").name(),
        Some("F0 7D [ch] 01 [msb] [lsb] F7")
    );
    click("studio.profile.review");
    reviewed("studio.profile.review", true);
    reviewed(shape, false);
    click(shape);
    reviewed(shape, true);
    click("studio.profiles.reload");
    reviewed(shape, true);
    reviewed("studio.sysex.Depth.review", false);
    assert!(app.by_id("studio.sysex.Shape.send").disabled);
    app.shot("studio-profile");
    profile["device"]["parameters"]["Shape"]["message"]["template"][2] = json!(3);
    std::fs::write(&file, profile.to_string()).unwrap();
    click("studio.sysex.Depth.review");
    app.until("a stale review is rejected", 5., |app| {
        app.tree()
            .by_id("studio.parameter.status")?
            .name()?
            .contains("changed")
            .then_some(())
    });
    click("studio.profiles.reload");
    reviewed(shape, false);
    reviewed("studio.profile.review", false);
    app.resize(800, 500);
    app.by_id("studio.parameter.profile");
    app.shot("studio-profile-minimum");
    check_offline_chart(&app);
}

fn check_offline_chart(app: &App) {
    let click = |id: &str| app.click(&app.by_id(id));
    click("studio.profiles.add");
    assert!(app.by_id("studio.chart.generate").disabled);
    click("studio.chart.name");
    app.type_text("New synth");
    click("studio.chart.path");
    app.type_text("chart.txt");
    app.until("the chart path is filled", 5., |app| {
        let tree = app.tree();
        (tree.by_id("studio.chart.name")?.value.as_deref() == Some("New synth")
            && tree.by_id("studio.chart.path")?.value.as_deref() == Some("chart.txt"))
        .then_some(())
    });
    assert!(
        app.by_id("studio.chart.generate").disabled,
        "the stand-in may not send the chart to a provider"
    );
    click("studio.chart.cancel");
}

#[test]
#[ignore = "the scripted Producer and the Studio window"]
fn ci_next_studio_script_cannot_send_charts() {
    let app = App::start(Opts {
        private_midi: true,
        script: Some(json!({"producer": []})),
        ..Opts::default()
    });
    app.click(&app.by_id("view.studio"));
    app.click(&app.by_id("studio.devices"));
    check_offline_chart(&app);
}

#[test]
#[ignore = "a private MIDI destination and the Studio window"]
fn local_next_studio_profile_output() {
    let seq = Seq::open(None, None, true).unwrap();
    seq.set_client_name(c"Studio test synth").unwrap();
    let client = seq.client_id().unwrap();
    let port = seq
        .create_simple_port(
            c"sink",
            PortCap::WRITE | PortCap::SUBS_WRITE,
            PortType::MIDI_GENERIC | PortType::APPLICATION,
        )
        .unwrap();
    let mut input = seq.input();
    let (app, _, _) = open_devices(Some(Addr { client, port }));
    let click = |id: &str| app.click(&app.by_id(id));
    app.until("our private destination", 5., |app| {
        let routes = app.get("/api/midi/routes").1;
        let [sink] = routes["ports"].as_array()?.as_slice() else {
            return None;
        };
        (sink["client"] == client && sink["port"] == port && sink["output"] == true).then_some(())
    });
    click("studio.parameter.destination");
    click(&format!(
        "studio.parameter.destination.choice.{client}.{port}"
    ));
    // Choosing a long destination moves the channel field.
    let channel = app.until("destination selected and menu closed", 5., |app| {
        let tree = app.tree();
        if tree.by_id("studio.parameter.destination.off").is_some()
            || tree.by_id("studio.parameter.destination")?.value.as_deref()
                != Some("Studio test synth:sink")
        {
            return None;
        }
        tree.by_id("studio.parameter.channel").cloned()
    });
    app.click(&channel);
    app.key("ctrl+a");
    app.type_text("3");
    app.key("Return");
    let knob = app.until("Cutoff enabled on channel 3", 5., |app| {
        let tree = app.tree();
        if tree.by_id("studio.parameter.channel")?.value.as_deref() != Some("Ch 3") {
            return None;
        }
        tree.by_id("studio.knob.Cutoff")
            .filter(|c| !c.disabled)
            .cloned()
    });
    let mut read = || {
        (input.event_input_pending(true).unwrap() > 0)
            .then(|| input.event_input().unwrap().into_owned())
    };
    app.drag(&knob, 0., -28.);
    let event = app.until("Cutoff at the selected destination", 5., |_| read());
    assert_eq!(event.get_type(), EventType::Controller);
    let cutoff = event.get_data::<EvCtrl>().unwrap();
    assert_eq!((cutoff.channel, cutoff.param), (2, 74));
    assert!(cutoff.value > 1);
    click("studio.program.7");
    app.until("the program change after the knob sweep", 5., |_| {
        let event = read()?;
        let data = event.get_data::<EvCtrl>().unwrap();
        if event.get_type() == EventType::Controller {
            assert_eq!((data.channel, data.param), (2, 74));
            return None;
        }
        assert_eq!(event.get_type(), EventType::Pgmchange);
        assert_eq!((data.channel, data.value), (2, 7));
        Some(())
    });

    click("studio.knob.Tone");
    for (param, value) in [(99, 2), (98, 2), (6, 0), (38, 0)] {
        let event = app.until("the four Tone NRPN messages", 5., |_| read());
        assert_eq!(event.get_type(), EventType::Controller);
        let data = event.get_data::<EvCtrl>().unwrap();
        assert_eq!((data.channel, data.param, data.value), (2, param, value));
    }

    let send = "studio.sysex.Shape.send";
    assert!(app.by_id(send).disabled);
    click("studio.profile.review");
    app.until("profile reviewed", 5., |app| {
        (app.tree().by_id("studio.profile.review")?.toggled == Some(true)).then_some(())
    });
    assert!(app.by_id(send).disabled);
    click("studio.sysex.Shape.review");
    let button = app.until("only Shape approved", 5., |app| {
        let tree = app.tree();
        assert!(tree.by_id("studio.sysex.Depth.send")?.disabled);
        tree.by_id(send).filter(|b| !b.disabled).cloned()
    });
    app.click(&button);
    app.until("the reviewed SysEx message", 5., |_| {
        let event = read()?;
        assert_eq!(event.get_type(), EventType::Sysex);
        assert_eq!(event.get_ext().unwrap(), [0xf0, 125, 2, 1, 0, 0, 0xf7]);
        Some(())
    });
}
