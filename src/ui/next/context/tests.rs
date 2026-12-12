use super::*;
use crate::command::{Session, apply_tx};
use serde_json::json;

#[test]
fn a_menu_keeps_only_placements_live_at_press_and_guards_their_tracks() {
    let tx = Transaction {
        at: At::Now,
        author: Author::User,
        label: "Arrange two tracks".into(),
        cmds: serde_json::from_value(json!([
            {"cmd":"add_track","name":"Keys"},
            {"cmd":"add_clip","track":0,"name":"Pulse"},
            {"cmd":"place_clip","clip":1,"start":0,"len":960},
            {"cmd":"add_track","name":"Bass"},
            {"cmd":"add_clip","track":2,"name":"Root"},
            {"cmd":"place_clip","clip":3,"start":960,"len":960}
        ]))
        .unwrap(),
    };
    let project = || {
        apply_tx(Session::default(), &tx, 0)
            .unwrap()
            .session
            .project
    };
    let both = project();
    let keys = (both.tracks[0].id, both.tracks[0].timeline[0]);
    let bass = (both.tracks[1].id, both.tracks[1].timeline[0]);
    let mut keys_only = both.clone();
    keys_only.tracks.remove(1);

    let mut selection = EditSelection::default();
    selection.placements(vec![bass, keys], false);
    let press = Press {
        epoch: 0,
        clipboard: clipboard::Clipboard::default().kind(),
        selection: selection.clone(),
        pos: Pos2::ZERO,
    };
    let widget = Id::unique("placement");
    let target = Target::Placement(keys.0, keys.1, keys.1.start, keys.1.start);

    let open = press.clone().open(widget, &keys_only, target);
    assert!(open.matches(&keys_only));
    assert_eq!(open.selection.items, Items::Placements(vec![keys]));
    assert_eq!(open.workspace_selection.items, selection.items);
    assert_eq!(
        open.workspace_selection.focus,
        Selection::Clip(keys.0, keys.1.clip)
    );

    let open = press.open(widget, &both, target);
    assert!(open.matches(&both));
    assert!(!open.matches(&keys_only));
    let mut replaced = both;
    replaced.tracks[1] = project().tracks.remove(1);
    assert!(!open.matches(&replaced));
}
