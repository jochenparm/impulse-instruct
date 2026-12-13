use super::*;

#[test]
#[ignore = "opens a piano roll on the private display"]
fn ci_edit_midi_lanes() {
    let app = App::start(Opts::default());
    let (_, height) = app.fullscreen();
    let track = keys_track(&app);
    let clip = open_clip(&app, track, "Glide", "Intro");
    let id = |suffix: &str| format!("clip.{clip}.{suffix}");
    let find = |suffix: &str| app.by_id(&id(suffix));
    let events = || by_id(&clips_on(&app, track), clip)["midi"].clone();
    let splitter = app.by_id("panel.detail.resize");
    let top = splitter.center().unwrap().1;
    let desired = f64::from(height) / app.tree().pixels_per_point * 0.51;
    if top > desired {
        app.drag(&splitter, 0.0, desired - top);
    }
    app.click(&find("roll.midi"));
    app.click(&find("midi.0"));
    let first = app.until("a new CC on the roll grid", 5.0, |_| {
        let event = events()[0].clone();
        (event["lane"] == json!({"kind":"cc","controller":74}) && event["shape"] == "linear")
            .then_some(event)
    });
    let tick = first["tick"].as_u64().unwrap();
    assert_eq!(tick % 240, 0);
    let point = |row: u8| id(&format!("midi.{row}.{tick}"));
    // The preview and the committed point share an id. Aim at a fresh paint
    // after the conductor reports the edit, including when its value moved.
    let painted = |row, lane: &str, value: u64, shape: &str| {
        let point = point(row);
        let label = format!("{lane} · {value} at tick {tick} · {shape}");
        let after = app.tree().frame;
        app.until(&label, 5.0, |a| {
            let tree = a.tree();
            let node = tree.by_id(&point)?;
            (tree.frame > after && node.name()? == label && node.bounds.is_some())
                .then(|| node.clone())
        })
    };
    let cutoff = |value, shape| painted(0, "CC 74", value, shape);
    let initial = first["value"].as_u64().unwrap();
    app.click_with(&cutoff(initial, "Linear"), "shift");
    app.until("a held value", 5.0, |_| {
        (events()[0]["shape"] == "step").then_some(())
    });
    let held = cutoff(initial, "Step");
    app.drag(&held, 0.0, -13.0);
    let higher = app.until("a higher value on the same tick", 5.0, |_| {
        let event = &events()[0];
        let value = event["value"].as_u64()?;
        (event["tick"] == tick && value > initial).then_some(value)
    });
    let moved = cutoff(higher, "Step");
    assert!(moved.center().unwrap().1 < held.center().unwrap().1);
    app.right_click(&moved);
    app.until("remove the last event", 5.0, |a| {
        (events().is_null() && a.tree().by_id(&point(0)).is_none()).then_some(())
    });
    app.key("ctrl+z");
    let restored = cutoff(higher, "Step");
    let cc = json!({"kind":"cc","controller":74});
    let replace = || {
        command(
            &app,
            json!({"cmd":"set_midi_lane","clip":clip,"lane":cc,"allow_tail":true,
            "points":[{"tick":0,"value":28,"shape":"linear"},{"tick":1920,"value":105,"shape":"linear"},
                      {"tick":5040,"value":32,"shape":"linear"},{"tick":8400,"value":112}]}),
        );
    };
    app.drag_then(&restored, 46.0, 6.0, || {
        replace();
        find("midi.0.0");
    });
    app.click(&find("midi.1"));
    app.until("a centred pitch bend", 5.0, |_| {
        events()
            .as_array()?
            .iter()
            .any(|e| e["lane"]["kind"] == "pitch_bend" && e["value"] == 0)
            .then_some(())
    });
    assert_eq!(
        events().as_array().unwrap().len(),
        5,
        "the held edit must not overwrite the replacement"
    );
    app.drag(&find("midi.0.1920"), 0.0, 10.0);
    app.until("the tail survives a visible edit", 5.0, |_| {
        let lane = events();
        (lane[1]["value"].as_i64()? < 105 && lane[4]["tick"] == 8400).then_some(())
    });
    command(
        &app,
        json!({"cmd":"set_midi_lane","clip":clip,"lane":{"kind":"pitch_bend"},
        "points":[{"tick":0,"value":0,"shape":"linear"},{"tick":1200,"value":5100,"shape":"linear"},
                  {"tick":3000,"value":-6700,"shape":"linear"},{"tick":4800,"value":0}]}),
    );
    find("midi.1.1200");
    app.shot("midi-lanes");
    app.click(&find("midi.1.select"));
    app.click(&find("midi.1.Program"));
    let lane = app.until("the second lane edits programs", 5., |a| {
        let tree = a.tree();
        let lane = tree.by_id(&id("midi.1"))?;
        (lane.name()? == "Edit program" && lane.bounds.is_some()).then(|| lane.clone())
    });
    app.click(&lane);
    let program = app.until("program changes always step", 5.0, |_| {
        let lane = events();
        let point = lane.as_array()?.iter().find(|e| {
            e["lane"]["kind"] == "program" && e["tick"] == tick && e["shape"] == "step"
        })?;
        point["value"].as_u64()
    });
    app.click(&painted(1, "program", program, "Step"));
    app.click(&find("midi.1.value"));
    app.key("ctrl+a");
    app.type_text("99");
    app.key("Return");
    app.click(&find("midi.1.apply"));
    app.until("an exact program number", 5.0, |_| {
        events()
            .as_array()?
            .iter()
            .any(|e| e["lane"]["kind"] == "program" && e["value"] == 99)
            .then_some(())
    });
    app.resize(800, 500);
    app.until("both lanes fit the small Detail", 5.0, |a| {
        let tree = a.tree();
        let bottom = tree.by_id(&id("midi.1"))?.bounds?[3];
        (bottom * tree.pixels_per_point <= 500.0).then_some(())
    });
    app.shot("midi-lanes-minimum");
}
