//! Step 4, the agents' part: a clip locked in the window is left as it is
//! by the Producer, and the panel says its change was refused.

use serde_json::{Value, json};

use crate::app::{App, Opts};
use crate::producer::{ask, log_since, project, rev, shows, submit, view};
use crate::tree::Node;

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

    // The clip's own lock, on its row in the selected track's list.
    app.click(&app.find("Lead"));
    let lock = app.until("the clip's lock", 10.0, |a| {
        let tree = a.tree();
        let clip = tree.all(|n| n.role == "Button" && n.name() == Some("Riff"));
        let [_, top, _, bottom] = clip.first()?.bounds?;
        let row = (top + bottom) / 2.0;
        let on_row = |n: &&Node| n.bounds.is_some_and(|[_, t, _, b]| t <= row && row <= b);
        tree.named("lock").into_iter().find(on_row).cloned()
    });
    app.click(&lock);
    app.until("the clip to be locked", 5.0, |a| {
        let locks = view(a)["project"]["locks"].clone();
        (locks.as_array()?.len() == 1).then_some(())
    });
    let (before, since) = (project(&app), rev(&app));

    ask(&app, "add an E above the A in Riff");
    app.until("the refusal in the Producer's panel", 20.0, |a| {
        shows(a, "1 of my changes were refused").then_some(())
    });
    assert_eq!(project(&app), before, "the locked clip changed");
    assert_eq!(rev(&app), since);
    assert!(log_since(&app, since).is_empty());
}
