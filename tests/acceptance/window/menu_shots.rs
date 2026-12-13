//! Screenshot the controls in their real Next views, including open menus and panels.
use super::App;
use alsa::seq::{PortCap, PortType, Seq};
use km_ipc::wire::ParamInfo;
use serde_json::json;

fn click(app: &App, id: &str) {
    app.click(&app.by_id(id));
}

fn gone(app: &App, id: &str) {
    app.until(&format!("{id} dismissed"), 5.0, |app| {
        app.tree().by_id(id).is_none().then_some(())
    });
}

fn shot(app: &App, witness: &str, name: &str) {
    app.by_id(witness);
    app.shot(name);
}

fn popup(app: &App, witness: &str, name: &str, open: impl FnOnce()) {
    open();
    shot(app, witness, name);
    app.key("Escape");
    gone(app, witness);
}

fn menu(app: &App, trigger: &str, witness: &str, name: &str) {
    popup(app, witness, name, || click(app, trigger));
}

fn context(app: &App, trigger: &str, witness: &str, name: &str) {
    popup(app, witness, name, || app.right_click(&app.by_id(trigger)));
}

fn common(app: &App, track: u64, clip: u64, scene: u64, instrument: &str) {
    menu(app, "project.menu", "project.import", "menu-project");
    click(app, "project.menu");
    click(app, "project.open");
    app.find("Open project");
    shot(app, "project.dialog.dismiss", "panel-open-project");
    app.key("Escape");
    gone(app, "project.dialog.dismiss");
    click(app, "project.menu");
    click(app, "project.duplicate");
    app.find("Duplicate project as");
    shot(app, "project.dialog.name", "panel-duplicate-project");
    app.key("Escape");
    gone(app, "project.dialog.dismiss");
    let track_id = format!("track.{track}.select");
    let cell = format!("scenes.cell.{scene}.{track}.select");
    context(
        app,
        &track_id,
        &format!("track.{track}.remove"),
        "menu-track",
    );
    context(app, &cell, &format!("clip.{clip}.remove"), "menu-clip");
    menu(
        app,
        "transport.meter.denominator",
        "transport.meter.denominator.16",
        "menu-meter",
    );

    // The device-chain picker now assigns an instrument to the selected track.
    click(app, &track_id);
    let (status, plugins) = app.get("/api/plugins");
    assert_eq!(status, 200);
    let name = plugins
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["key"] == instrument)
        .and_then(|p| p["name"].as_str())
        .expect("the configured instrument is in the registry");
    assert_eq!(
        app.by_id(&format!("device.{track}.card")).name(),
        Some(name)
    );
    menu(
        app,
        "device.add",
        &format!("device.add.{instrument}"),
        "menu-instrument",
    );

    let band_was_open = app.by_id("layout.panel.band").toggled == Some(true);
    if !band_was_open {
        click(app, "layout.panel.band");
    }
    click(app, "band.producer.settings");
    menu(
        app,
        "band.producer.voice",
        "band.producer.voice.cedar",
        "menu-voice",
    );
    click(app, "band.producer.settings");
    click(app, "band.hire");
    shot(app, "band.hire.submit", "panel-hire");
    click(app, "band.hire");
    gone(app, "band.hire.submit");
    if !band_was_open {
        click(app, "layout.panel.band");
    }
    click(app, &cell);
    click(app, &format!("clip.{clip}.roll"));
}

fn scenes(app: &App, track: u64, scene: u64) {
    menu(
        app,
        &format!("scene.{scene}.menu"),
        &format!("scene.{scene}.remove"),
        "menu-scene",
    );
    context(
        app,
        &format!("scenes.cell.{scene}.{track}.select"),
        &format!("scene.{scene}.track.{track}.clip.clear"),
        "menu-scene-clip",
    );
    click(app, "menu.create");
    click(app, "song.chain");
    menu(
        app,
        "song.add-scene",
        &format!("song.add-scene.{scene}"),
        "menu-scene-chain",
    );
    app.key("Escape");
    gone(app, "song.add-scene");
    if app.tree().by_id("song.chain").is_some() {
        app.key("Escape");
        gone(app, "song.chain");
    }
}

fn browser_file(app: &App, search: &str, id: &str) {
    click(app, "browser.search");
    app.key("ctrl+a");
    app.type_text(search);
    app.key("Escape");
    click(app, id);
}

fn timeline(app: &App, track: u64) {
    click(app, "timeline.arrange");
    menu(
        app,
        "timeline.section.append",
        "timeline.section.bars",
        "menu-append-section",
    );
    app.key("Escape");
    gone(app, "timeline.section.append");

    let browser_was_open = app.by_id("layout.panel.browser").toggled == Some(true);
    if !browser_was_open {
        click(app, "layout.panel.browser");
    }
    browser_file(app, "MIDI files", "browser.files.midi");
    shot(app, "midi-file.replace", "panel-midi-file");
    click(app, "midi-file");
    gone(app, "midi-file.replace");
    browser_file(app, "Audio export", "browser.files.audio");
    click(app, "bounce");
    shot(app, "bounce.start", "panel-export-audio");
    menu(
        app,
        "bounce.stems",
        &format!("bounce.track.{track}"),
        "menu-stems",
    );
    click(app, "bounce");
    gone(app, "bounce.start");
    click(app, "browser.search");
    app.key("ctrl+a");
    app.key("BackSpace");
    app.key("Escape");
    if !browser_was_open {
        click(app, "layout.panel.browser");
    }
}

fn fixture_profile(app: &App) {
    let dir = app.dir.join("data/devices");
    std::fs::create_dir_all(&dir).unwrap();
    let data = json!({"device":{"name":"Screenshot keys","parameters":{
        "Brightness":{"min":0,"max":127,"message":{"type":"cc","controller":74}},
        "Volume":{"min":0,"max":127,"message":{"type":"cc","controller":7}}
    }}});
    std::fs::write(dir.join("Screenshot keys.json"), data.to_string()).unwrap();
    click(app, "studio.profiles.reload");
}

/// The monitor can select an external port only when ALSA is available. Own
/// it for the duration of the screenshot, even if other MIDI gear is attached.
fn fixture_port(app: &App) -> Option<(Seq, String, String)> {
    let (status, routes) = app.get("/api/midi/routes");
    assert_eq!(status, 200);
    if routes["client"].is_null() {
        return None;
    }
    let seq = Seq::open(None, None, true).unwrap();
    let name = std::ffi::CString::new(format!("Menu fixture {}", std::process::id())).unwrap();
    seq.set_client_name(&name).unwrap();
    let port_id = seq
        .create_simple_port(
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
    let address = format!("{}.{}", seq.client_id().unwrap(), port_id);
    Some((seq, address, port))
}

fn select_monitor_port(app: &App, address: &str, name: &str) {
    click(app, "studio.monitor.port");
    let id = format!("studio.monitor.port.choice.{address}");
    let mut previous = None;
    let row = app.until(
        "the fixture port is visible in the open picker",
        10.0,
        |app| {
            let tree = app.tree();
            let viewport = tree.by_id("studio.monitor.port.choices")?;
            let [_, top, _, bottom] = viewport.bounds?;
            let row = tree.by_id(&id)?;
            let bounds = row.bounds?;
            if bounds[1] >= top && bounds[3] <= bottom {
                let last = previous.replace((tree.frame, bounds))?;
                return (last.0 < tree.frame && last.1 == bounds).then(|| row.clone());
            }
            previous = None;
            if bounds[1] < top {
                app.scroll_up(viewport);
            } else {
                app.scroll_down(viewport);
            }
            None
        },
    );
    app.click(&row);
    app.until("the monitor uses the chosen fixture port", 5.0, |app| {
        (app.tree().by_id("studio.monitor.port")?.value.as_deref() == Some(name)).then_some(())
    });
}

fn devices(app: &App, track: u64, parameter: &ParamInfo) {
    fixture_profile(app);
    let port = fixture_port(app);
    for (id, name) in [
        ("studio.clock.input", "menu-clock-input"),
        ("studio.clock.output", "menu-clock-output"),
        ("studio.monitor.port", "menu-monitor-port"),
    ] {
        menu(app, id, &format!("{id}.off"), name);
    }
    if let Some((_seq, address, name)) = &port {
        select_monitor_port(app, address, name);
        menu(
            app,
            "studio.monitor.profile",
            "studio.monitor.profile.choice.Screenshot keys",
            "menu-monitor-profile",
        );
    }

    let profile = "studio.parameter.profile.choice.Screenshot keys";
    menu(
        app,
        "studio.parameter.profile",
        profile,
        "menu-device-profile",
    );
    click(app, "studio.parameter.profile");
    click(app, profile);
    shot(app, "studio.parameter.send", "panel-device-parameters");
    menu(
        app,
        "studio.parameter.destination",
        "studio.parameter.destination.off",
        "menu-parameter-destination",
    );
    menu(
        app,
        "studio.parameter.select",
        "studio.parameter.select.choice.Volume",
        "menu-device-parameter",
    );

    // Modulation now belongs to the selected track and to the parameter itself.
    click(app, "view.scenes");
    click(app, &format!("track.{track}.select"));
    let all = format!("device.{track}.parameters");
    shot(app, &all, "menu-modulator-track");
    click(app, &all);
    let search = format!("device.{track}.search");
    click(app, &search);
    app.type_text(&parameter.name);
    app.key("Return");
    let knob = format!("device.{track}.param.{}", parameter.id);
    context(
        app,
        &knob,
        &format!("{knob}.modulate"),
        "menu-modulator-instrument",
    );
    click(app, &all);
    click(app, "modulator.midi");
    shot(app, "modulator.target.cc", "menu-modulator-target");
    menu(
        app,
        "modulator.shape",
        "modulator.shape.Envelope",
        "menu-modulator-shape",
    );
    app.click(&app.find("Close window"));
    gone(app, "modulator.target.cc");
}

pub(super) fn menus(
    app: &App,
    tab: &str,
    track: u64,
    clip: u64,
    scene: u64,
    parameter: &ParamInfo,
    instrument: &str,
) {
    match tab {
        "Piano roll" => {
            common(app, track, clip, scene, instrument);
            menu(
                app,
                &format!("clip.{clip}.view.grid"),
                &format!("clip.{clip}.view.grid.320"),
                "menu-piano-grid",
            );
        }
        "Steps" => context(
            app,
            &format!("track.{track}.drum.60.row"),
            &format!("track.{track}.drum.60.text"),
            "menu-step-row",
        ),
        "Automation" => {
            let base = format!("clip.{clip}.automation");
            menu(
                app,
                &format!("{base}.target"),
                &format!("{base}.target.instrument.{}", parameter.id),
                "menu-automation-parameter",
            );
            menu(
                app,
                &format!("{base}.point.select"),
                &format!("{base}.point.new"),
                "menu-automation-point",
            );
        }
        "Scenes & song" => scenes(app, track, scene),
        "Timeline" => timeline(app, track),
        "MIDI monitor" => menu(app, "midi.record-arm", "midi.record-arm.off", "menu-record"),
        "Mixer routing" => {
            let plugins = app.get("/api/plugins").1;
            let effect = plugins
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["instrument"] == false)
                .expect("effect fixture");
            let key = effect["key"].as_str().unwrap();
            menu(
                app,
                &format!("mixer.track.{track}.insert.add"),
                &format!("mixer.track.{track}.effect.{key}"),
                "menu-insert-effect",
            );
        }
        "MIDI routing" => {
            let project = app.get("/api/project").1;
            let route = project["project"]["routes"][0]["id"].as_u64().unwrap();
            let rules = format!("route.{route}.rules");
            let editor = format!("{rules}.json");
            click(app, &rules);
            shot(app, &format!("{rules}.add"), "panel-route-rules");
            click(app, &format!("{rules}.menu"));
            click(app, &format!("{rules}.mode"));
            shot(app, &editor, "panel-route-rules-json");
            click(app, &rules);
            gone(app, &editor);
            click(app, "studio.routing.scope.studio");
            app.until("studio routes selected", 5.0, |a| {
                (a.tree().by_id("studio.routing.scope.studio")?.toggled == Some(true)).then_some(())
            });
            app.shot("panel-studio-routes");
            click(app, "studio.routing.scope.project");
        }
        "Devices" => devices(app, track, parameter),
        _ => panic!("missing screenshot plan for {tab}"),
    }
}
