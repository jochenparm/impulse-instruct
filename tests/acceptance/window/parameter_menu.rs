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
    let (anchor_name, id) = app.until("Surge's automatable parameters", 20.0, |app| {
        let (status, body) = app.get(&format!("/api/engine/params?track={track}"));
        if status != 200 {
            return None;
        }
        let mut params: Vec<ParamInfo> = serde_json::from_value(body).unwrap();
        params.retain(|p| p.automatable);
        params.sort_by_key(|p| p.id);
        let target = params.iter().find(|p| p.name == "A Osc 1 Octave")?;
        Some((params.get(7)?.name.clone(), target.id))
    });
    for name in ["Devices", "Target · CC 1", "Instrument"] {
        app.click(&app.find(name));
    }
    let anchor = app.until("the eighth parameter row", 5.0, |app| {
        row(&app.tree(), &anchor_name).cloned()
    });
    let initial = app.tree();
    // scripts/with-xvfb.sh runs a 1080-pixel-high display.
    assert!(
        row(&initial, "A Osc 1 Octave")
            .and_then(Node::center)
            .is_none_or(|(_, y)| y * initial.pixels_per_point > 1080.0)
    );

    let anchor_y = anchor.center().unwrap().1;
    let [_, top, _, bottom] = anchor.bounds.unwrap();
    let near_anchor = (anchor_y - 3.0 * (bottom - top))..=(anchor_y + 3.0 * (bottom - top));
    let mut previous = None;
    let target_row = app.until("wheel scrolls A Osc 1 Octave into view", 15.0, |app| {
        let tree = app.tree();
        if let Some(node) = row(&tree, "A Osc 1 Octave")
            && near_anchor.contains(&node.center()?.1)
        {
            // Let the last notch ease to rest before clicking.
            let position = node.center()?;
            let stable = previous
                .replace((tree.frame, position))
                .is_some_and(|(frame, p)| frame < tree.frame && p == position);
            return stable.then(|| node.clone());
        }
        app.scroll_down(&anchor);
        None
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
