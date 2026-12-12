// ─── tests/scale_tests.rs ───────────────────────────────────────────────────
// The project's key and the commands that use it, as the window, HTTP, MCP
// and the agents send them.

use serde_json::json;

use crate::command::catalog::{COMMAND_TOOLS, from_named};
use crate::command::digest::describe;
use crate::command::{Applied, At, Author, Command, Refusal, Session, Transaction, apply_tx};
use crate::model::{Key, Project};
use crate::music::Scale;

fn run(session: Session, author: Author, cmds: Vec<Command>) -> Result<Applied, Refusal> {
    let tx = Transaction {
        author,
        label: "test".into(),
        at: At::Now,
        cmds,
    };
    apply_tx(session, &tx, 0)
}

fn key(root: u8, scale: Scale) -> Key {
    Key { root, scale }
}

#[test]
fn a_key_is_set_and_removed_one_step_each() {
    let a = key(9, Scale::HarmonicMinor);
    let set = Command::SetKey { key: Some(a) };
    assert_eq!(
        describe(&set, &Project::default()),
        "set the key to A harmonic minor"
    );
    let done = run(
        Session::default(),
        Author::Agent("Producer".into()),
        vec![set],
    )
    .unwrap();
    assert!(done.edited);
    assert_eq!(done.session.project.key, Some(a));
    assert_eq!(done.session.project.rev, 1);
    let none = Command::SetKey { key: None };
    assert_eq!(describe(&none, &done.session.project), "removed the key");
    let removed = run(done.session, Author::User, vec![none]).unwrap();
    assert_eq!(removed.session.project.key, None);
    assert_eq!(removed.session.project.rev, 2);
}

#[test]
fn a_key_needs_a_pitch_class_for_its_root() {
    let twelve = Some(key(12, Scale::Major));
    let refused = run(
        Session::default(),
        Author::User,
        vec![Command::SetKey { key: twelve }],
    );
    assert!(
        matches!(&refused, Err(Refusal::Invalid(why)) if why.contains("0..=11")),
        "{refused:?}"
    );
    // A file holding such a key is refused as well.
    let project = Project {
        key: twelve,
        ..Project::default()
    };
    assert!(crate::command::check::check(&project).is_err());
}

#[test]
fn a_project_without_a_key_reads_and_writes_as_before() {
    let saved = serde_json::to_value(Project::default()).unwrap();
    assert!(saved.get("key").is_none(), "{saved}");
    let read: Project = serde_json::from_value(saved).unwrap();
    assert_eq!(read.key, None);
}

#[test]
fn named_clients_send_a_key_by_its_scale_name() {
    let args = json!({ "key": { "root": 2, "scale": "melodic_minor" } });
    assert_eq!(
        from_named("set_key", args.as_object().unwrap().clone()),
        Ok(Command::SetKey {
            key: Some(key(2, Scale::MelodicMinor))
        })
    );
    let schema = serde_json::to_string(&COMMAND_TOOLS["set_key"].parameters).unwrap();
    assert!(schema.contains("\"maximum\":11"), "{schema}");
    assert!(schema.contains("major_pentatonic"), "{schema}");
}

#[test]
fn every_expected_scale_is_there_with_its_degrees() {
    let expected: [(&str, &[u8]); 12] = [
        ("major", &[0, 2, 4, 5, 7, 9, 11]),
        ("natural_minor", &[0, 2, 3, 5, 7, 8, 10]),
        ("dorian", &[0, 2, 3, 5, 7, 9, 10]),
        ("phrygian", &[0, 1, 3, 5, 7, 8, 10]),
        ("lydian", &[0, 2, 4, 6, 7, 9, 11]),
        ("mixolydian", &[0, 2, 4, 5, 7, 9, 10]),
        ("locrian", &[0, 1, 3, 5, 6, 8, 10]),
        ("harmonic_minor", &[0, 2, 3, 5, 7, 8, 11]),
        ("melodic_minor", &[0, 2, 3, 5, 7, 9, 11]),
        ("major_pentatonic", &[0, 2, 4, 7, 9]),
        ("minor_pentatonic", &[0, 3, 5, 7, 10]),
        ("blues", &[0, 3, 5, 6, 7, 10]),
    ];
    for (name, degrees) in expected {
        let scale: Scale = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(scale.intervals(), degrees, "{name}");
        assert_eq!(scale.name(), name.replace('_', " "));
    }
}
