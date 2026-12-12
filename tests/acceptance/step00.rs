//! Step 0: every tab of the window opens and is photographed; the tempo
//! field takes typing, keys and a drag.

use crate::app::{App, Opts, SINE};
use crate::window;
use std::path::PathBuf;

fn tempo(app: &App) -> Option<f64> {
    app.get("/api/project").1["project"]["tempo"]["bpm"].as_f64()
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_00_screens() {
    let app = App::start(Opts::default());
    let (cell, clip) = window::screens(&app, SINE);
    app.click(&app.by_id("view.scenes"));
    app.click(&app.by_id(&cell));
    let roll = format!("clip.{clip}.roll");
    app.click(&app.by_id(&roll));
    let steps = format!("clip.{clip}.steps");
    // The compact roll adds Pitch tools before the tabs, moving Steps to the right.
    let tab = app.until("Steps in the piano roll header", 5.0, |a| {
        let tree = a.tree();
        tree.by_id(&roll)?.toggled.filter(|&on| on)?;
        tree.by_id(&steps)
            .filter(|n| !n.disabled && n.bounds.is_some())
            .cloned()
    });
    // Ctrl is let go after a click with it held: the typing below needs that.
    app.click_with(&tab, "ctrl");
    app.until("Steps to be the open tab", 5.0, |a| {
        a.tree().by_id(&steps)?.toggled.filter(|&on| on)
    });

    // A click edits the tempo as text; Enter sets it; Ctrl+Z undoes it.
    app.click(&app.by_id("transport.tempo"));
    app.key("ctrl+a");
    app.type_text("100\n");
    app.until("the typed tempo", 5.0, |a| {
        (tempo(a) == Some(100.0)).then_some(())
    });
    app.key("ctrl+z");
    app.until("the tempo undone", 5.0, |a| {
        (tempo(a) == Some(120.0)).then_some(())
    });
    // Dragged right, it rises; one undo step takes the whole drag back.
    app.drag(&app.by_id("transport.tempo"), 40.0, 0.0);
    app.until("a faster tempo", 5.0, |a| {
        tempo(a).filter(|&bpm| bpm > 120.0)
    });
    app.key("ctrl+z");
    app.until("the drag undone", 5.0, |a| {
        (tempo(a) == Some(120.0)).then_some(())
    });
}

#[test]
#[ignore = "requires Surge XT on the acceptance display"]
fn local_00_screens_with_surge() {
    let clap = PathBuf::from(std::env::var_os("HOME").expect("home directory")).join(".clap");
    let mut opts = Opts::default();
    opts.plugins.extend([
        clap.join("Surge XT.clap"),
        clap.join("Surge XT Effects.clap"),
    ]);
    window::screens(&App::start(opts), "clap:org.surge-synth-team.surge-xt");
}
