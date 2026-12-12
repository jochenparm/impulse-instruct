//! Project commands through the menu and keyboard shortcuts.
use std::os::unix::fs::symlink;

use serde_json::{Value, json};

use crate::{
    app::{App, Opts, Signal},
    producer::{project, submit},
    x11::Display,
};

fn listing(app: &App) -> Value {
    let (status, body) = app.get("/api/projects");
    assert_eq!(status, 200, "{body}");
    body
}

fn ready(app: &App, display: &Display, name: &str) {
    let title = format!("{name} - Kapellmeister");
    app.until(
        &format!("{name} in the window and the project store"),
        10.0,
        |a| {
            let tree = a.tree();
            assert!(
                tree.find("Discard changes").is_none(),
                "unexpected discard dialog"
            );
            let current = &listing(a)["current"];
            (current["name"] == name
                && current["busy"] == false
                && !tree.by_id("project.menu")?.disabled
                && display.window_titled(&title).is_some())
            .then_some(())
        },
    );
}

fn click(app: &App, id: &str) {
    app.click(&app.by_id(id));
}

fn confirm_name(app: &App, operation: &str, name: &str) {
    app.by_id(&format!("project.dialog.{operation}"));
    click(app, "project.dialog.name");
    app.key("ctrl+a");
    app.type_text(name);
    let button = app.until("the typed name is ready to submit", 5.0, |a| {
        let tree = a.tree();
        let confirm = tree.by_id("project.dialog.confirm")?;
        (tree.by_id("project.dialog.name")?.value.as_deref() == Some(name) && !confirm.disabled)
            .then(|| confirm.clone())
    });
    app.click(&button);
}

fn open(app: &App, display: &Display, name: &str) {
    click(app, "project.menu");
    click(app, "project.open");
    // A warning under a project can move the centered dialog after its first frame.
    let id = format!("project.dialog.open.{name}");
    let mut previous = None;
    let row = app.until(&format!("{name} to settle in Open project"), 10.0, |a| {
        let tree = a.tree();
        let last = previous.take();
        let row = tree.by_id(&id).filter(|n| !n.disabled)?;
        let bounds = row.bounds?;
        previous = Some((tree.frame, bounds));
        let (frame, rect) = last?;
        (frame < tree.frame && rect == bounds).then(|| row.clone())
    });
    app.click(&row);
    ready(app, display, name);
}

#[test]
#[ignore = "drives the project menu on a virtual display: scripts/acceptance.sh"]
fn ci_08_project_menu_next() {
    let app = App::start(Opts::default());
    let display = Display::open();
    let original_name = listing(&app)["current"]["name"]
        .as_str()
        .unwrap()
        .to_owned();
    ready(&app, &display, &original_name);
    submit(&app, json!([{"cmd":"add_track","name":"Theme"}]));
    let original = project(&app);

    app.key("ctrl+s");
    app.by_id("project.dialog.checkpoint");
    click(&app, "project.dialog.dismiss");
    app.until("the checkpoint dialog is closed", 5.0, |a| {
        a.tree()
            .by_id("project.dialog.checkpoint")
            .is_none()
            .then_some(())
    });

    click(&app, "project.menu");
    click(&app, "project.checkpoint");
    confirm_name(&app, "checkpoint", "First take");
    app.until("the menu named a checkpoint in the original", 10.0, |a| {
        (listing(a)["current"]["checkpoints"] == json!(["First take"])
            && !a.tree().by_id("project.menu")?.disabled)
            .then_some(())
    });
    click(&app, "project.menu");
    click(&app, "project.duplicate");
    confirm_name(&app, "duplicate", "Alternate");
    ready(&app, &display, "Alternate");
    assert_eq!(project(&app), original);

    click(&app, "project.menu");
    click(&app, "project.rename");
    confirm_name(&app, "rename", "Variation");
    ready(&app, &display, "Variation");
    assert!(
        !listing(&app)["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "Alternate")
    );
    submit(&app, json!([{"cmd":"add_track","name":"Countermelody"}]));
    let variation = project(&app);
    assert_ne!(original, variation);

    // Switch with an edit after the copy's last checkpoint. The window must
    // open the chosen folder in one action and each must retain its own edit.
    open(&app, &display, &original_name);
    assert_eq!(project(&app), original);
    assert_eq!(
        listing(&app)["current"]["checkpoints"],
        json!(["First take"])
    );
    open(&app, &display, "Variation");
    assert_eq!(project(&app), variation);

    // Only the restarted app sees this stand-in, on its own private PATH.
    app.stop(Signal::TERM);
    symlink("/bin/false", app.dir.join("bin/git")).expect("private unavailable git");
    app.restart();
    ready(&app, &display, "Variation");
    let history_off = app.by_id("project.history.off");
    let reason = listing(&app)["current"]["history_off_reason"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!reason.is_empty());
    assert!(history_off.name().unwrap().contains(&reason));
    click(&app, "project.menu");
    assert!(app.by_id("project.checkpoint").disabled);
    assert!(!app.by_id("project.duplicate").disabled);
    app.key("Escape");
    app.until("the menu is closed", 5.0, |a| {
        a.tree().by_id("project.checkpoint").is_none().then_some(())
    });
    app.key("ctrl+s");
    assert!(app.tree().by_id("project.dialog.checkpoint").is_none());
    // An incorrectly opened checkpoint modal would also consume this shortcut.
    app.key("ctrl+shift+s");
    confirm_name(&app, "duplicate", "Offline copy");
    ready(&app, &display, "Offline copy");
    assert_eq!(project(&app), variation);
    assert_eq!(listing(&app)["current"]["history_enabled"], false);
}
