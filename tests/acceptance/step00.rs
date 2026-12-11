//! Step 0: every tab of the window opens and is photographed; the tempo
//! field takes typing, keys and a drag.

use crate::app::{App, Opts};

const TABS: [&str; 9] = [
    "Piano roll",
    "Steps",
    "Automation",
    "Scenes & song",
    "Timeline",
    "MIDI monitor",
    "Mixer routing",
    "MIDI routing",
    "Devices",
];

fn tempo(app: &App) -> Option<f64> {
    app.get("/api/project").1["project"]["tempo"]["bpm"].as_f64()
}

#[test]
#[ignore = "drives the real window on a virtual display: scripts/acceptance.sh"]
fn ci_00_screens() {
    let app = App::start(Opts::default());
    for (i, tab) in TABS.iter().enumerate() {
        app.click(&app.find(tab));
        app.until(&format!("{tab:?} to be the open tab"), 5.0, |a| {
            a.tree().find(tab)?.toggled.filter(|&on| on).map(|_| ())
        });
        let slug: Vec<_> = tab
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        app.shot(&format!("tab-{i}-{}", slug.join("-").to_lowercase()));
    }
    // Ctrl is let go after a click with it held: the typing below needs that.
    app.click_with(&app.find("Steps"), "ctrl");
    app.until("Steps to be the open tab", 5.0, |a| {
        a.tree().find("Steps")?.toggled.filter(|&on| on).map(|_| ())
    });

    // A click edits the tempo as text; Enter sets it; Ctrl+Z undoes it.
    app.click(&app.find("BPM"));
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
    app.drag(&app.find("BPM"), 40.0, 0.0);
    app.until("a faster tempo", 5.0, |a| {
        tempo(a).filter(|&bpm| bpm > 120.0)
    });
    app.key("ctrl+z");
    app.until("the drag undone", 5.0, |a| {
        (tempo(a) == Some(120.0)).then_some(())
    });
}
