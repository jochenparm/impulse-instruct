//! Step 4, the agents' part: a clip locked in the window is left as it is
//! by the Producer, and the panel says its change was refused.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::producer::{log_since, project, rev, submit, view};
use crate::window::assign_scene_cell;

/// The clip the scenario makes (`add_track` 0, then `add_clip` 1).
const CLIP: u64 = 1;

fn script() -> Value {
    let note = json!({ "start": 960, "len": 240, "pitch": 64 });
    json!({ "producer": [
        { "calls": [["add_notes", { "clip": CLIP, "notes": [note] }]] },
    ] })
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_04_agent_lock() {
    let app = App::start(Opts {
        ui: "next",
        script: Some(script()),
        ..Opts::default()
    });
    let a4 = json!({ "start": 0, "len": 960, "pitch": 69 });
    let made = submit(
        &app,
        json!([
            { "cmd": "add_track", "name": "Lead" },
            { "cmd": "add_clip", "track": 0, "name": "Riff", "bars": 1, "notes": [a4] },
        ]),
    );
    assert_eq!(
        made[1],
        json!({ "clip": CLIP }),
        "the script names clip {CLIP}"
    );

    let cell = assign_scene_cell(&app, 0, CLIP);
    app.right_click(&app.by_id(&cell));
    app.click(&app.by_id(&format!("clip.{CLIP}.lock")));
    app.until("the clip to be locked", 5.0, |a| {
        (view(a)["project"]["locks"] == json!([{"kind":"clip","id":CLIP}])).then_some(())
    });
    let (before, since) = (project(&app), rev(&app));

    app.click(&app.by_id("ask.input"));
    app.type_text("add an E above the A in Riff");
    app.key("Return");
    app.until("the refusal in the Producer's panel", 20.0, |a| {
        let tree = a.tree();
        let reply = tree.by_id("ask.status")?;
        (reply.role == "Label" && reply.name()?.contains("1 of my changes were refused"))
            .then_some(())
    });
    assert_eq!(project(&app), before, "the locked clip changed");
    assert_eq!(rev(&app), since);
    assert!(log_since(&app, since).is_empty());
}
