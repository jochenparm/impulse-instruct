//! Exercise the real menus before taking their screenshots. A popup may repeat
//! a name already on screen (for example the scene it adds to the song).
use super::App;
use alsa::seq::{PortCap, PortType, Seq};
use serde_json::{Value, json};

fn count(app: &App, text: &str) -> usize {
    app.tree().named(text).len()
}

fn click(app: &App, text: &str) {
    app.click(&app.find(text));
}

fn popup(app: &App, shot: &str, item: &str, open: impl FnOnce()) {
    let before = count(app, item);
    open();
    app.until(shot, 5.0, |app| (count(app, item) > before).then_some(()));
    app.shot(shot);
    app.key("Escape");
    app.until("popup dismissed", 5.0, |app| {
        (count(app, item) == before).then_some(())
    });
}

fn menu(app: &App, trigger: &str, item: &str, shot: &str) {
    popup(app, shot, item, || click(app, trigger));
}

fn panel(app: &App, trigger: &str, item: &str, shot: &str) {
    click(app, trigger);
    app.find(item);
    app.shot(shot);
    click(app, trigger);
    app.until("panel closed", 5.0, |a| (count(a, item) == 0).then_some(()));
}

fn plugin_names(app: &App) -> Vec<Value> {
    let (status, plugins) = app.get("/api/plugins");
    assert_eq!(status, 200);
    plugins.as_array().unwrap().clone()
}

fn click_role(app: &App, text: &str, role: &str) {
    let tree = app.tree();
    let node = tree
        .named(text)
        .into_iter()
        .find(|n| n.role == role && n.bounds.is_some())
        .unwrap_or_else(|| panic!("missing {role} named {text}"));
    app.click(node);
}

fn common(app: &App) {
    menu(app, "Project", "Import…", "menu-project");
    for (action, heading, shot) in [
        ("Open… Ctrl+O", "Open project", "panel-open-project"),
        (
            "Save as… Ctrl+Shift+S",
            "Save project as",
            "panel-save-project-as",
        ),
    ] {
        click(app, "Project");
        click(app, action);
        app.find(heading);
        app.shot(shot);
        app.key("Escape");
        app.until("project dialog closed", 5.0, |a| {
            (count(a, heading) == 0).then_some(())
        });
    }
    popup(app, "menu-track", "Remove track", || {
        app.right_click(&app.near("Lead", "+ Track"))
    });
    popup(app, "menu-clip", "Remove clip", || {
        app.right_click(&app.near("Phrase", "+ Clip"))
    });
    menu(app, "The note value of one beat", "16", "menu-meter");
    let tree = app.tree();
    let instrument = plugin_names(app)
        .into_iter()
        .filter(|p| p["instrument"] == true)
        .find_map(|p| {
            let name = p["name"].as_str()?;
            tree.named(name)
                .iter()
                .any(|n| n.role == "ComboBox")
                .then(|| name.to_owned())
        })
        .expect("instrument selector should name the loaded plugin");
    menu(app, &instrument, "None", "menu-instrument");
    menu(app, "Voice off", "Voice off", "menu-voice");
    panel(app, "Hire a player", "Hire", "panel-hire");
}

fn scenes(app: &App) {
    menu(app, "Verse", "Delete scene", "menu-scene");
    popup(app, "menu-scene-clip", "Leave playing", || {
        click_role(app, "Phrase", "ComboBox");
    });
    menu(app, "+ Scene to chain", "Verse", "menu-scene-chain");
}

fn timeline(app: &App) {
    menu(app, "Append section", "Bars", "menu-append-section");
    panel(app, "MIDI file", "Replace existing file", "panel-midi-file");
    click(app, "Export audio");
    app.find("Export WAV");
    app.shot("panel-export-audio");
    menu(app, "Stems (0)", "Track · Lead", "menu-stems");
    click(app, "Export audio");
    app.until("export panel closed", 5.0, |a| {
        (count(a, "Export WAV") == 0).then_some(())
    });
}

fn fixture_profile(app: &App) {
    let dir = app.dir.join("data/devices");
    std::fs::create_dir_all(&dir).unwrap();
    let data = json!({"device":{"name":"Screenshot keys","parameters":{
        "Brightness":{"min":0,"max":127,"message":{"type":"cc","controller":74}},
        "Volume":{"min":0,"max":127,"message":{"type":"cc","controller":7}}
    }}});
    std::fs::write(dir.join("Screenshot keys.json"), data.to_string()).unwrap();
    click(app, "Reload profiles");
}

/// The monitor can select an external port only when ALSA is available. Own
/// it for the duration of the screenshot, even if other MIDI gear is attached.
fn fixture_port(app: &App) -> Option<(Seq, String)> {
    let (status, routes) = app.get("/api/midi/routes");
    assert_eq!(status, 200);
    if routes["client"].is_null() {
        return None;
    }
    let seq = Seq::open(None, None, true).unwrap();
    let name = std::ffi::CString::new(format!("Menu fixture {}", std::process::id())).unwrap();
    seq.set_client_name(&name).unwrap();
    seq.create_simple_port(
        c"keys",
        PortCap::READ | PortCap::SUBS_READ,
        PortType::APPLICATION,
    )
    .unwrap();
    let port = format!("{}:keys", name.to_str().unwrap());
    app.until("menu fixture input port appears", 8.0, |a| {
        a.get("/api/midi/routes").1["ports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == port)
            .then_some(())
    });
    Some((seq, port))
}

fn devices(app: &App, parameter: &str) {
    fixture_profile(app);
    let port = fixture_port(app);
    for (label, shot) in [
        ("Follow clock from", "menu-clock-input"),
        ("Send clock to", "menu-clock-output"),
        ("Monitor port", "menu-monitor-port"),
    ] {
        popup(app, shot, "Off", || app.click(&app.near("Off", label)));
    }
    if let Some((_seq, name)) = &port {
        app.click(&app.near("Off", "Monitor port"));
        click(app, name);
        app.find("Monitor profile");
        popup(app, "menu-monitor-profile", "Screenshot keys", || {
            app.click(&app.near("Off", "Monitor profile"));
        });
    }
    menu(
        app,
        "Select a profile",
        "Screenshot keys",
        "menu-device-profile",
    );
    click(app, "Select a profile");
    click(app, "Screenshot keys");
    app.find("Send parameter to");
    app.shot("panel-device-parameters");
    popup(app, "menu-parameter-destination", "Off", || {
        app.click(&app.near("Off", "Send parameter to"))
    });
    menu(app, "Brightness", "Volume", "menu-device-parameter");

    popup(app, "menu-modulator-track", "Lead", || {
        click_role(app, "Lead", "ComboBox");
    });
    menu(app, "Sine", "Note envelope", "menu-modulator-shape");
    click(app, "Target · CC 1");
    app.find("MIDI controller");
    app.shot("menu-modulator-target");
    popup(app, "menu-modulator-instrument", parameter, || {
        click(app, "Instrument")
    });
    if count(app, "MIDI controller") > 0 {
        app.key("Escape");
        app.until("target menu closed", 5.0, |a| {
            (count(a, "MIDI controller") == 0).then_some(())
        });
    }
}

pub(super) fn menus(app: &App, tab: &str, parameter: &str) {
    match tab {
        "Piano roll" => {
            common(app);
            menu(app, "1/16", "1/8 triplet", "menu-piano-grid");
        }
        "Steps" => popup(app, "menu-step-row", "Name", || {
            app.right_click(&app.near("C4", "C4 step 1"));
        }),
        "Automation" => {
            let tree = app.tree();
            let name = tree
                .nodes
                .iter()
                .filter(|n| n.role == "ComboBox")
                .filter_map(|n| n.name())
                .find(|s| s.starts_with("Instrument / "))
                .expect("fixture has an instrument automation lane");
            menu(
                app,
                name,
                &format!("{name} (lane)"),
                "menu-automation-parameter",
            );
            menu(app, "Point 0", "New point", "menu-automation-point");
        }
        "Scenes & song" => scenes(app),
        "Timeline" => timeline(app),
        "MIDI monitor" => menu(app, "Record: off", "Off", "menu-record"),
        "Mixer routing" => {
            let plugins = plugin_names(app);
            let effect = plugins
                .iter()
                .find(|p| p["instrument"] == false)
                .expect("effect fixture");
            popup(
                app,
                "menu-insert-effect",
                effect["name"].as_str().unwrap(),
                || {
                    app.click(&app.near("+ Effect", "INSERTS"));
                },
            );
        }
        "MIDI routing" => {
            app.find("Rules (0)");
            panel(app, "Rules (0)", "Apply rules", "panel-route-rules");
            click(app, "Studio routes");
            app.until("studio routes selected", 5.0, |a| {
                (a.tree().find("Studio routes")?.toggled == Some(true)).then_some(())
            });
            app.shot("panel-studio-routes");
            click(app, "Project routes");
        }
        "Devices" => devices(app, parameter),
        _ => panic!("missing screenshot plan for {tab}"),
    }
}
