use super::super::{At, Author, Command, Session, Transaction, apply_tx, check};
use crate::model::{StripRef, TrackId};
use crate::projects::{file::Content, folder};

fn edit(session: Session, cmds: Vec<Command>) -> Session {
    apply_tx(
        session,
        &Transaction {
            author: Author::User,
            label: "Group".into(),
            at: At::Now,
            cmds,
        },
        0,
    )
    .unwrap()
    .session
}

fn nested() -> Session {
    let tracks = ["Kick", "Bass", "Hats", "Keys"]
        .into_iter()
        .map(|name| Command::AddTrack {
            name: name.into(),
            role: None,
        })
        .collect();
    edit(
        edit(Session::default(), tracks),
        vec![
            Command::GroupTracks {
                tracks: vec![TrackId(2), TrackId(0)],
                name: "Drums".into(),
            },
            Command::GroupTracks {
                tracks: vec![TrackId(1), TrackId(4)],
                name: "Rhythm".into(),
            },
        ],
    )
}

fn order(session: &Session) -> Vec<(u32, Option<u32>)> {
    session
        .project
        .tracks
        .iter()
        .map(|t| (t.id.0, t.parent.map(|p| p.0)))
        .collect()
}

#[test]
fn nested_tracks_keep_their_order_and_their_own_devices_through_reopen_and_ungroup() {
    let s = edit(
        nested(),
        vec![Command::AddInsert {
            strip: StripRef::Track { track: TrackId(4) },
            plugin: "clap:test.fx".into(),
            at: None,
        }],
    );
    assert_eq!(
        order(&s),
        [
            (5, None),
            (4, Some(5)),
            (0, Some(4)),
            (2, Some(4)),
            (1, Some(5)),
            (3, None)
        ]
    );
    let content = Content::of(&s.project, &s.perf, vec![]);
    let files = folder::files(&content).unwrap();
    assert_eq!(folder::read(&files).unwrap(), content);
    let promoted = edit(s, vec![Command::RemoveTrack { track: TrackId(5) }]);
    assert_eq!(
        order(&promoted),
        [(4, None), (0, Some(4)), (2, Some(4)), (1, None), (3, None)]
    );
    assert_eq!(
        promoted.project.track(TrackId(4)).unwrap().inserts[0].plugin,
        "clap:test.fx"
    );
}

#[test]
fn reparent_a_whole_branch_in_either_direction_and_insert_at_the_same_level() {
    let s = edit(
        nested(),
        vec![
            Command::SetTrackGroup {
                track: TrackId(4),
                group: None,
            },
            Command::SetTrackGroup {
                track: TrackId(3),
                group: Some(TrackId(4)),
            },
            Command::InsertTrack {
                before: TrackId(0),
                name: "Clap".into(),
                role: None,
            },
        ],
    );
    assert_eq!(
        order(&s),
        [
            (5, None),
            (1, Some(5)),
            (4, None),
            (6, Some(4)),
            (0, Some(4)),
            (2, Some(4)),
            (3, Some(4))
        ]
    );
    let s = edit(
        s,
        vec![Command::SetTrackGroup {
            track: TrackId(4),
            group: Some(TrackId(5)),
        }],
    );
    assert_eq!(order(&s)[2], (4, Some(5)));
    assert_eq!(s.project.track_tree()[&TrackId(5)].range, 0..7);
}

fn refused(session: &Session, cmd: Command, author: Author) {
    let tx = Transaction {
        author,
        at: At::Now,
        label: "Invalid".into(),
        cmds: vec![cmd],
    };
    assert!(
        apply_tx(session.clone(), &tx, 0).is_err(),
        "accepted {:?}",
        tx.cmds
    );
}

#[test]
fn a_group_is_neither_a_midi_track_nor_a_valid_destination_for_itself() {
    let s = nested();
    let track = TrackId(5);
    for cmd in [
        Command::ArmTrack { track, armed: true },
        Command::Record { track: Some(track) },
        Command::AddClip {
            track,
            name: None,
            bars: None,
            notes: None,
            launch: None,
        },
        Command::SetInstrument {
            track,
            plugin: Some("clap:synth".into()),
        },
        Command::AddMidiEffect {
            track,
            plugin: "clap:midi".into(),
            at: None,
        },
        Command::SetTrackGroup {
            track,
            group: Some(track),
        },
        Command::SetTrackGroup {
            track,
            group: Some(TrackId(4)),
        },
        Command::SetTrackGroup {
            track,
            group: Some(TrackId(3)),
        },
        Command::GroupTracks {
            tracks: vec![TrackId(0), TrackId(1)],
            name: "Mixed".into(),
        },
        Command::GroupTracks {
            tracks: vec![TrackId(1); 2],
            name: "Repeat".into(),
        },
    ] {
        refused(&s, cmd, Author::User);
    }
    for (id, parent) in [(5, 4), (3, 4), (2, 0), (0, 99)] {
        let mut bad = s.project.clone();
        let track = bad.tracks.iter_mut().find(|t| t.id == TrackId(id)).unwrap();
        std::sync::Arc::make_mut(track).parent = Some(TrackId(parent));
        assert!(check::check(&bad).is_err());
    }
}

#[test]
fn a_members_arm_and_ownership_apply_to_subtree_edits() {
    let child = TrackId(2);
    let s = edit(
        nested(),
        vec![Command::SetOwner {
            track: child,
            owner: Some("Drummer".into()),
        }],
    );
    let subgroup = Command::SetTrackGroup {
        track: TrackId(4),
        group: None,
    };
    refused(&s, subgroup.clone(), Author::Agent("Keys".into()));
    let s = edit(
        s,
        vec![Command::ArmTrack {
            track: child,
            armed: true,
        }],
    );
    refused(&s, subgroup, Author::User);
    refused(&s, Command::RemoveTrack { track: TrackId(5) }, Author::User);
}

#[test]
fn solo_keeps_ancestors_open_and_mute_stops_the_whole_subtree() {
    let mix = |id, mute, solo| Command::SetMix {
        track: TrackId(id),
        gain: None,
        pan: None,
        mute: Some(mute),
        solo: Some(solo),
    };
    let audible = |session: &Session| {
        let tree = session.project.track_tree();
        session
            .project
            .tracks
            .iter()
            .filter(|t| tree[&t.id].audible)
            .map(|t| t.id.0)
            .collect::<Vec<_>>()
    };
    let s = edit(nested(), vec![mix(0, false, true)]);
    assert_eq!(audible(&s), [5, 4, 0]);
    let s = edit(s, vec![mix(4, false, true)]);
    assert_eq!(audible(&s), [5, 4, 0, 2]);
    let s = edit(s, vec![mix(5, true, false), mix(3, false, true)]);
    assert_eq!(audible(&s), [3]);
}
