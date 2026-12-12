//! The two side rails at their minimum widths, with a long player and track name.
use crate::{
    app::{App, Opts},
    producer::{project, submit},
    tree::Node,
};
use kapellmeister::ui::next::tokens;
use serde_json::json;

fn single_line(control: &Node, label: &str, left: f64, right: f64) {
    let [x, y, end, bottom] = control.bounds.unwrap();
    assert_eq!(control.name(), Some(label));
    assert!(
        x >= left - 1.0
            && end <= right + 1.0
            && bottom - y <= f64::from(tokens::BUTTON_HEIGHT) + 1.0,
        "{label} at {:?} must fit on one line inside {left}..{right}",
        control.bounds
    );
}

#[test]
#[ignore = "the two rails at their minimum on a private display"]
fn ci_next_minimum_rails() {
    const PLAYER: &str = "Counterpoint Synthesizer";
    const TRACK: &str = "Kick · Evolving counterpoint melody";
    let app = App::start(Opts::default());
    app.expand_rail("browser");
    app.expand_rail("band");
    app.resize(960, 720);
    let width = 960.0 / app.tree().pixels_per_point;
    let tracks = [
        (TRACK, "drums", PLAYER),
        ("Hats", "percussion", PLAYER),
        ("Bass", "bass", "Bassist"),
        ("Chords", "chords", "Keys"),
        ("Lead", "lead", "Keys"),
        ("Voice", "other", "You"),
    ];
    let mut setup = Vec::new();
    for (id, (name, role, owner)) in tracks.into_iter().enumerate() {
        setup.push(json!({"cmd":"add_track","name":name,"role":role}));
        setup.push(json!({"cmd":"set_owner","track":id,"owner":owner}));
    }
    submit(&app, json!(setup));
    let dismiss = format!("band.agent.{PLAYER}.dismiss");
    app.by_id(&dismiss);

    app.drag(&app.by_id("panel.browser.resize"), -width, 0.0);
    app.drag(&app.by_id("panel.band.resize"), width, 0.0);
    app.shot("minimum-rails");

    let tree = app.tree();
    let left = tree
        .by_id("panel.browser.resize")
        .unwrap()
        .center()
        .unwrap()
        .0;
    let right = tree.by_id("panel.band.resize").unwrap().center().unwrap().0;
    let settings = tree.by_id("band.producer.settings").unwrap();
    single_line(settings, "Settings", right, width);
    let dismissal = tree.by_id(&dismiss).unwrap();
    single_line(dismissal, "Dismiss", right, width);
    assert_eq!(dismissal.toggled, None);
    let name = tree.by_id(&format!("band.agent.{PLAYER}.name")).unwrap();
    let track = tree.by_id(&format!("band.agent.{PLAYER}.track.0")).unwrap();
    for (node, text) in [(name, PLAYER), (track, TRACK)] {
        assert_eq!(node.name(), Some(text));
        let [x, _, end, _] = node.bounds.unwrap();
        assert!(x >= right && end <= width, "{text}: {:?}", node.bounds);
    }
    let hats = tree.by_id(&format!("band.agent.{PLAYER}.track.1")).unwrap();
    let [x, _, end, _] = hats.bounds.unwrap();
    assert_eq!(hats.name(), Some("Hats"));
    assert!(end - x >= 23.0, "Hats chip collapsed to {:?}", hats.bounds);
    assert!(
        (left - f64::from(*tokens::BROWSER_LIMITS.start())).abs() <= 2.0,
        "browser width {left}"
    );
    assert!(
        (width - right - f64::from(*tokens::BAND_LIMITS.start())).abs() <= 2.0,
        "band width {}",
        width - right
    );

    app.click(settings);
    app.until("producer settings open at minimum width", 5.0, |a| {
        (a.tree().by_id("band.producer.settings")?.toggled == Some(true)).then_some(())
    });
    app.click(&app.by_id("band.producer.settings"));
    app.click(&app.by_id("browser.menu"));
    let audio = app.by_id("browser.audio");
    single_line(&audio, "Audio setup", 0.0, width);
    app.click(&audio);
    app.until("Audio setup opens from the compact browser", 5.0, |a| {
        let t = a.tree();
        (t.by_id("view.studio")?.toggled == Some(true) && t.by_id("studio.audio.playing").is_some())
            .then_some(())
    });
    app.click(&app.by_id(&dismiss));
    app.until("the player releases the track", 5.0, |a| {
        let p = project(a);
        (p["tracks"][0]["owner"].is_null()
            && p["tracks"][1]["owner"].is_null()
            && a.tree().by_id(&dismiss).is_none())
        .then_some(())
    });
}
