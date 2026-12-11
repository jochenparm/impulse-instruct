//! A parameter below the first screenful of Surge's modulation target menu.
use super::command;
use crate::app::{App, Opts};
use crate::tree::{Node, Tree};
use km_ipc::wire::ParamInfo;
use serde_json::json;
use std::path::PathBuf;

fn row<'a>(tree: &'a Tree, name: &str) -> Option<&'a Node> {
    tree.named(name)
        .into_iter()
        .find(|node| node.role == "Button")
}

#[test]
#[ignore = "requires Surge XT on the acceptance display"]
fn local_00_scroll_modulator_parameters() {
    let mut opts = Opts::default();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    opts.plugins.push(home.join(".clap/Surge XT.clap"));
    let app = App::start(opts);
    let track = command(&app, json!({"cmd":"add_track","name":"Lead"}))["created"][0]["track"]
        .as_u64()
        .unwrap();
    command(
        &app,
        json!({"cmd":"set_instrument","track":track,"plugin":"clap:org.surge-synth-team.surge-xt"}),
    );
    let id = app.until("Surge's automatable parameters", 20.0, |app| {
        let (status, body) = app.get(&format!("/api/engine/params?track={track}"));
        if status != 200 {
            return None;
        }
        let params: Vec<ParamInfo> = serde_json::from_value(body).unwrap();
        params
            .iter()
            .find(|p| p.automatable && p.name == "A Osc 1 Octave")
            .map(|p| p.id)
    });
    for name in ["Devices", "Target · CC 1", "Instrument"] {
        app.click(&app.find(name));
    }
    let viewport = app.find("Modulation parameters");
    let [_, _, _, bottom] = viewport.bounds.unwrap();
    let mut target_top = row(&app.tree(), "A Osc 1 Octave")
        .expect("Surge parameter row")
        .bounds
        .unwrap()[1];
    assert!(target_top >= bottom, "the parameter starts below the menu");

    let target_row = app.until("scroll A Osc 1 Octave into view", 30.0, |app| {
        let viewport = app.find("Modulation parameters");
        app.scroll_down(&viewport);
        let mut previous = None;
        let (target, viewport) = app.until("one wheel notch moves and settles", 4.0, |app| {
            let tree = app.tree();
            let target = row(&tree, "A Osc 1 Octave")?;
            let y = target.bounds?[1];
            let settled = previous
                .replace((tree.frame, y))
                .is_some_and(|(frame, last)| frame < tree.frame && last == y && y < target_top);
            settled.then(|| {
                (
                    target.clone(),
                    tree.find("Modulation parameters").unwrap().clone(),
                )
            })
        });
        let [left, top, right, bottom] = target.bounds.unwrap();
        let [vl, vt, vr, vb] = viewport.bounds.unwrap();
        assert!(
            top >= vt,
            "scrolled past A Osc 1 Octave: row {top}, viewport {vt}..{vb}"
        );
        assert!(
            vl <= left && right <= vr,
            "parameter row exceeds the viewport width"
        );
        target_top = top;
        (bottom <= vb).then_some(target)
    });
    app.click(&target_row);
    app.find("Target · Instrument · A Osc 1 Octave");
    app.click(&app.find("Set modulator"));
    let expected = json!({"kind":"param","insert":null,"id":id});
    app.until("the chosen instrument parameter is modulated", 5.0, |app| {
        let project = app.get("/api/project").1;
        project["project"]["modulators"]
            .as_array()?
            .iter()
            .find(|m| m["track"] == track && m["target"] == expected)
            .map(|_| ())
    });
}
