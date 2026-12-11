//! Choose a modulation target below the first screenful of Surge parameters.
use super::command;
use crate::app::{App, Opts};
use crate::tree::Node;
use km_ipc::wire::ParamInfo;
use serde_json::json;
use std::path::PathBuf;

fn fits(node: &Node, viewport: [f64; 4]) -> bool {
    node.bounds.is_some_and(|[left, top, right, bottom]| {
        viewport[0] <= left && viewport[1] <= top && right <= viewport[2] && bottom <= viewport[3]
    })
}

#[test]
#[ignore = "requires Surge XT on the acceptance display"]
fn local_00_scroll_modulator_parameters() {
    let mut opts = Opts {
        ui: "next",
        ..Opts::default()
    };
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
    app.click(&app.by_id(&format!("track.{track}.select")));
    app.drag(&app.by_id("panel.detail.resize"), 0.0, -160.0);
    let base = format!("device.{track}");
    app.click(&app.by_id(&format!("{base}.parameters")));
    let search = format!("{base}.search");
    let grid = format!("{base}.parameters.viewport");
    let prefix = format!("{base}.param.");
    let target = format!("{prefix}{id}");
    let (tree, viewport) = app.until("the full Surge parameter grid is populated", 5.0, |app| {
        let tree = app.tree();
        tree.by_id(&search)?;
        let viewport = tree.by_id(&grid)?.bounds?;
        tree.nodes.iter().find(|n| {
            n.id.as_deref().is_some_and(|id| id.starts_with(&prefix)) && fits(n, viewport)
        })?;
        Some((tree, viewport))
    });
    // The full list is virtualized. An offscreen knob may have no node yet.
    assert!(tree.by_id(&target).is_none_or(|n| !fits(n, viewport)));

    let mut scrolled = false;
    let knob = app.until("scroll A Osc 1 Octave fully into view", 30.0, |app| {
        let tree = app.tree();
        let viewport = tree.by_id(&grid)?;
        let bounds = viewport.bounds?;
        if scrolled
            && let Some(knob) = tree.by_id(&target)
            && fits(knob, bounds)
        {
            assert_eq!(knob.name(), Some("A Osc 1 Octave"));
            return Some(knob.clone());
        }
        // Follow a visible knob through the wheel gesture, even when the target
        // is several virtualized rows away. Wait for the scrolling to settle.
        let anchor = tree.nodes.iter().rev().find(|n| {
            n.id.as_deref().is_some_and(|id| id.starts_with(&prefix)) && fits(n, bounds)
        })?;
        let anchor_id = anchor.id.as_ref()?;
        let old_y = anchor.bounds?[1];
        app.scroll_down(viewport);
        let mut previous = None;
        app.until("one wheel notch moves and settles", 4.0, |a| {
            let frame = a.tree();
            let y = frame.by_id(anchor_id)?.bounds?[1];
            previous
                .replace((frame.frame, y))
                .and_then(|(prior, last)| {
                    (prior < frame.frame && last == y && y < old_y).then_some(())
                })
        });
        scrolled = true;
        None
    });
    app.right_click(&knob);
    app.click(&app.by_id(&format!("{target}.modulate")));
    app.find("Modulation · A Osc 1 Octave");
    app.click(&app.by_id("modulator.apply"));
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
