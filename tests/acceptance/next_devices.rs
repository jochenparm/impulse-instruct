//! Editing a selected track's devices in the next shell.
use serde_json::json;

use crate::app::{App, Opts, SINE};
use crate::producer::{log_since, project, rev, submit};

#[test]
#[ignore = "drives the next shell on a virtual display: scripts/acceptance.sh"]
fn ci_next_device_chain() {
    let app = App::start(Opts {
        ui: "next",
        ..Opts::default()
    });
    let strip = json!({"kind":"track","track":0});
    submit(
        &app,
        json!([
            {"cmd":"add_track","name":"Lead"},
            {"cmd":"set_instrument","track":0,"plugin":SINE},
            {"cmd":"add_insert","strip":strip,"plugin":"clap:kapellmeister.test.delay"},
            {"cmd":"add_insert","strip":strip,"plugin":"clap:kapellmeister.test.plain"}
        ]),
    );
    let inserts = &project(&app)["tracks"][0]["inserts"];
    let delay = inserts[0]["id"].as_u64().unwrap();
    let plain = inserts[1]["id"].as_u64().unwrap();
    app.click(&app.by_id("track.0.select"));
    let instrument = app.by_id("device.0.card").center().unwrap();
    let delay_card = app.by_id(&format!("insert.{delay}.card"));
    let plain_title = app.by_id(&format!("insert.{plain}.title"));
    let (from_x, from_y) = plain_title.center().unwrap();
    let [left, top, right, bottom] = delay_card.bounds.unwrap();
    assert!(
        instrument.0 < left && right < from_x,
        "devices follow signal order"
    );
    // Drag the plain effect ahead of the delay, into the left half of its card.
    app.drag(
        &plain_title,
        (left + (right - left) * 0.25) - from_x,
        (top + bottom) / 2.0 - from_y,
    );
    app.until("the plain insert moves in front of the delay", 5.0, |a| {
        let p = project(a);
        (p["tracks"][0]["inserts"][0]["id"] == plain && p["tracks"][0]["inserts"][1]["id"] == delay)
            .then_some(())
    });
    app.until("the reordered cards reach the window", 5.0, |a| {
        let tree = a.tree();
        let plain_x = tree.by_id(&format!("insert.{plain}.card"))?.center()?.0;
        let delay_x = tree.by_id(&format!("insert.{delay}.card"))?.center()?.0;
        (plain_x < delay_x).then_some(())
    });
    let click = |id: &str| app.click(&app.by_id(id));
    click(&format!("insert.{delay}.bypass"));
    app.until("the delay is bypassed", 5.0, |a| {
        (project(a)["tracks"][0]["inserts"][1]["bypass"] == true).then_some(())
    });
    let knob = app.by_id("device.0.param.1");
    assert_eq!(knob.name(), Some("gain"));
    let before = rev(&app);
    app.drag(&knob, 0.0, -20.0);
    app.until("the gain edit reaches the instrument", 5.0, |a| {
        (project(a)["tracks"][0]["instrument"]["params"]["1"].as_f64()? > 0.5).then_some(())
    });
    let edits = log_since(&app, before);
    assert_eq!(edits.len(), 1, "one drag is a single undo step");
    assert_eq!(edits[0]["label"], "Set gain");
    let before = rev(&app);
    let lock = json!({"kind":"param","id":{"track":0,"id":1}});
    app.click_with(&app.by_id("device.0.param.1"), "ctrl");
    app.until("the gain knob is locked", 5.0, |a| {
        project(a)["locks"]
            .as_array()?
            .contains(&lock)
            .then_some(())
    });
    let edits = log_since(&app, before);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["label"], "Change parameter lock");
    app.right_click(&app.by_id("device.0.param.1"));
    click("device.0.param.1.lock");
    app.until("the gain knob is unlocked", 5.0, |a| {
        project(a)["locks"].as_array()?.is_empty().then_some(())
    });
    app.right_click(&app.by_id("device.0.param.1"));
    click("device.0.param.1.modulate");
    app.shot("parameter-modulator");
    click("modulator.apply");
    app.until("the gain modulator is attached", 5.0, |a| {
        let p = project(a);
        (p["modulators"][0]["track"] == 0 && p["modulators"][0]["target"]["id"] == 1).then_some(())
    });
    app.drag(&app.by_id("panel.detail.resize"), 0.0, -100.0);
    app.by_id("device.0.mod.1");
    app.shot("device-chain");
    click(&format!("insert.{plain}.options"));
    click(&format!("insert.{plain}.remove"));
    app.until("the chain retains just the bypassed delay", 5.0, |a| {
        let p = project(a);
        let inserts = p["tracks"][0]["inserts"].as_array()?;
        (inserts.len() == 1 && inserts[0]["id"] == delay && inserts[0]["bypass"] == true)
            .then_some(())
    });

    let title = app.by_id("device.0.title");
    let remove_label = format!("Remove {}", title.name().unwrap());
    let before = rev(&app);
    click("device.0.options");
    click("device.0.remove");
    app.until("the instrument is removed", 5.0, |a| {
        project(a)["tracks"][0]["instrument"]
            .is_null()
            .then_some(())
    });
    let edits = log_since(&app, before);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["label"], remove_label);
    app.key("ctrl+z");
    app.until("undo restores the instrument", 5.0, |a| {
        (project(a)["tracks"][0]["instrument"]["plugin"] == SINE).then_some(())
    });
}
