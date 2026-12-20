//! Named hardware changes through an agent turn. Each test has its own studio.
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent::device_control::NamedDeviceChange;
use crate::agent::device_profile::from_file;
use crate::agent::tools::Scope;
use crate::agent::{self, Memory, Model, Outside, prompt_turn};
use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor::{self, Handle};
use crate::llm::chat::{Item, Reply, Stop};
use crate::llm::mock::{MockBackend, calls, says};
use crate::midi::device::{ParameterSend, load_profile};
use crate::midi::io::MidiRequest;
use crate::midi::router::{PortInfo, RouterStatus};
use crate::midi::seq::Addr;
use crate::model::{LockTarget, MidiOut, Track, TrackId};

const WAIT: Duration = Duration::from_secs(3);

fn with_studio(test: &str, run: impl FnOnce(&Outside)) {
    let home = std::env::temp_dir().join(format!("km-agent-device-{}-{test}", std::process::id()));
    std::fs::create_dir(&home).unwrap();
    let outside = Outside::new(None, home);
    let params = json!({"parameters":[
        {"name":"colour","min":0,"max":100,"message":{"type":"cc","controller":74}},
        {"name":"patch","min":0,"max":127,"message":{"type":"sysex","template":[240,125,"value_lsb",247]}}
    ]});
    let mut backend = MockBackend::scripted([Ok(calls(&[("describe_parameters", params)]))]);
    let manual = outside.home.join("desk.txt");
    std::fs::write(&manual, "CC 74 is colour. Patch uses SysEx.").unwrap();
    from_file(&mut backend, "Desk", &manual, &outside.home.join("devices")).unwrap();
    run(&outside);
    std::fs::remove_dir_all(outside.home).unwrap();
}

fn session(port: &str, owner: Option<&str>) -> Session {
    let mut s = Session::default();
    let mut track = Track::new(TrackId(0), "Synth".into(), Default::default());
    track.owner = owner.map(str::to_owned);
    track.midi_out = Some(MidiOut {
        port: port.into(),
        channel: 4,
    });
    s.project.tracks.push(Arc::new(track));
    s.project.next_id = 1;
    s
}

fn args() -> Value {
    json!({"track":0,"device":"desk","parameter":"colour","value":35})
}

fn producer(handle: &Handle, outside: &Outside) -> agent::Handle {
    let agents = agent::spawn_with(
        handle.clone(),
        crate::engine::registry::Registry::default(),
        Arc::new(|_, _| Model {
            backend: Box::new(MockBackend::scripted([
                Ok(calls(&[("device_param_set", args())])),
                Ok(says("Done")),
            ])),
            name: "scripted".into(),
            note: None,
            mock: true,
        }),
        outside.clone(),
    );
    agents.prompt("set the colour");
    agents
}

fn prompt(handle: &Handle, outside: &Outside, args: Value, last: Reply) -> (bool, usize) {
    let mut backend = MockBackend::scripted([Ok(calls(&[("device_param_set", args)])), Ok(last)]);
    let outcome = prompt_turn(
        &mut backend,
        handle,
        &[],
        outside,
        &mut Memory::default(),
        "set the colour",
        &Default::default(),
    );
    let Some(Item::Results(results)) = backend.seen.get(1).and_then(|items| items.last()) else {
        panic!("no model tool results");
    };
    assert_eq!(results.len(), 1);
    (results[0].ok, outcome.effects.len())
}

fn user(handle: &Handle, cmd: Command) {
    let tx = Transaction {
        author: Author::User,
        label: "Edit".into(),
        at: At::Now,
        cmds: vec![cmd],
    };
    handle.submit(tx).recv_timeout(WAIT).unwrap().unwrap();
}

fn fake_port(handle: &Handle) {
    handle.shared().publish_routing(RouterStatus {
        client: Some(76),
        ports: vec![PortInfo::new(
            "Desk",
            "sink",
            Addr {
                client: 77,
                port: 1,
            },
            false,
            true,
        )],
        ..Default::default()
    });
}

#[test]
fn producer_discovers_installed_profiles_and_named_parameter_limits() {
    with_studio("discovery", |outside| {
        let (handle, _clock, _) = conductor::spawn(session("USB:sink", None), Box::new(|_| true));
        let lookup = "list_device_parameters";
        let mut backend = MockBackend::scripted([
            Ok(calls(&[(lookup, json!({"device":null,"query":null}))])),
            Ok(calls(&[
                (lookup, json!({"device":"desk","query":"COLOUr"})),
                (lookup, json!({"device":"desk","query":"PATCH"})),
            ])),
            Ok(says("Found the controls.")),
        ]);
        prompt_turn(
            &mut backend,
            &handle,
            &[],
            outside,
            &mut Memory::default(),
            "Which hardware controls are available?",
            &Default::default(),
        );
        let [Item::User(opening)] = backend.seen[0].as_slice() else {
            panic!("missing Producer opening");
        };
        assert!(opening.contains("desk"), "{opening}");
        let Some(Item::Results(catalog)) = backend.seen[1].last() else {
            panic!("missing profile catalog");
        };
        let Some(Item::Results(rows)) = backend.seen[2].last() else {
            panic!("missing named parameter results");
        };
        assert_eq!((catalog.len(), rows.len()), (1, 2));
        for result in catalog.iter().chain(rows) {
            assert!(result.ok, "{}", result.content);
        }
        assert!(catalog[0].content.contains("desk"));
        let colour = &rows[0].content;
        let patch = &rows[1].content;
        assert!(
            colour.contains("colour") && colour.contains("0..=100") && !colour.contains("patch"),
            "{colour}"
        );
        assert!(
            patch.contains("patch")
                && patch.contains("0..=127")
                && patch.contains("user review required")
                && !patch.contains("colour"),
            "{patch}"
        );
        let visible =
            format!("{opening}\n{}\n{colour}\n{patch}", catalog[0].content).to_lowercase();
        for raw in ["\"template\"", "value_lsb", "240", "247", "0xf0", "0xf7"] {
            assert!(!visible.contains(raw), "raw MIDI exposed: {visible}");
        }
    });
}

#[test]
fn named_parameter_lands_once_and_failed_or_incomplete_calls_send_nothing() {
    with_studio("turn", |outside| {
        let (handle, _clock, _) = conductor::spawn(session("Desk:sink", None), Box::new(|_| true));
        fake_port(&handle);
        let inbox = handle.shared().take_midi_inbox().unwrap();
        let _leader = producer(&handle, outside);
        let expected = ParameterSend::prepare(
            &load_profile(&outside.home.join("devices"), "desk").unwrap(),
            "colour",
            4,
            35,
        )
        .unwrap();
        assert_eq!(
            inbox.recv_timeout(WAIT).unwrap(),
            MidiRequest::Device {
                port: handle.shared().routing().ports[0].clone(),
                param: expected
            }
        );

        for (key, value) in [
            ("port", json!("Somewhere else")),
            ("parameter", json!("patch")),
            ("value", json!(101)),
        ] {
            let mut invalid = args();
            invalid[key] = value;
            assert_eq!(
                prompt(&handle, outside, invalid, says("Done")),
                (false, 0),
                "accepted {key}"
            );
        }
        let mut cut = says("");
        cut.stop = Stop::MaxTokens;
        assert_eq!(
            prompt(&handle, outside, args(), cut),
            (true, 0),
            "a valid staged change must be discarded on truncation"
        );
        assert!(
            inbox.try_recv().is_err(),
            "only a complete, accepted turn may reach the MIDI thread"
        );
    });
}

#[test]
fn freezing_blocks_new_and_staged_hardware_edits_until_unfreeze() {
    use crate::model::{AudioClip, ClipId, Frozen, Instrument, audio::MediaRef};
    with_studio("frozen", |outside| {
        let track = TrackId(0);
        let mut s = session("Desk:sink", Some("Keys"));
        Arc::make_mut(&mut s.project.tracks[0]).instrument = Some(Instrument::new("synth".into()));
        let (handle, _clock, _) = conductor::spawn(s, Box::new(|_| true));
        fake_port(&handle);
        let inbox = handle.shared().take_midi_inbox().unwrap();
        user(
            &handle,
            Command::AddClip {
                track,
                name: None,
                bars: None,
                notes: None,
                launch: Some(false),
            },
        );
        let stage = || {
            serde_json::from_value::<NamedDeviceChange>(args())
                .unwrap()
                .stage(
                    &handle.view().session,
                    &Author::Agent("Keys".into()),
                    Scope::Player,
                    &outside.home.join("devices"),
                )
        };
        let pending = stage().unwrap();
        let audio = AudioClip::new(MediaRef::recorded(48000, vec![[0.; 2]; 100]).unwrap());
        user(
            &handle,
            Command::CommitRender {
                track,
                render: Arc::new(Frozen {
                    allocation: Arc::default(),
                    clips: [(ClipId(1), Arc::new(audio))].into(),
                    timeline: None,
                }),
                replace: false,
            },
        );
        assert!(pending.send(&handle).is_err());
        assert!(stage().is_err());
        assert!(inbox.try_recv().is_err());
        user(&handle, Command::UnfreezeTrack { track });
        stage().unwrap().send(&handle).unwrap();
        assert!(matches!(
            inbox.recv_timeout(WAIT).unwrap(),
            MidiRequest::Device { .. }
        ));
    });
}

#[test]
fn player_needs_its_own_track_and_the_output_and_lock_are_rechecked() {
    with_studio("ownership", |outside| {
        let author = Author::Agent("Keys".into());
        let stage = |s: &Session| {
            serde_json::from_value::<NamedDeviceChange>(args())
                .unwrap()
                .stage(s, &author, Scope::Player, &outside.home.join("devices"))
        };
        assert!(stage(&session("Desk:sink", None)).is_err());
        assert!(stage(&session("Desk:sink", Some("Bass"))).is_err());
        let s = session("Desk:sink", Some("Keys"));
        let change = stage(&s).unwrap();
        let (handle, _clock, _) = conductor::spawn(s, Box::new(|_| true));
        fake_port(&handle);
        let inbox = handle.shared().take_midi_inbox().unwrap();
        change.send(&handle).unwrap();
        assert!(matches!(
            inbox.recv_timeout(WAIT).unwrap(),
            MidiRequest::Device { .. }
        ));

        let lock = LockTarget::Track(TrackId(0));
        user(&handle, Command::Lock { target: lock });
        assert!(change.send(&handle).is_err());
        user(&handle, Command::Unlock { target: lock });
        user(
            &handle,
            Command::SetMidiOut {
                track: TrackId(0),
                port: Some("Desk:sink".into()),
                channel: Some(1),
            },
        );
        assert!(change.send(&handle).is_err());
        assert!(inbox.try_recv().is_err());
    });
}

#[test]
#[ignore = "needs the ALSA sequencer, using a local software sink"]
fn generated_device_tool_reaches_the_track_output_and_named_monitor_record() {
    use crate::midi::monitor::{Dir, Filter, Observed};
    use crate::model::routing::Msg;
    use alsa::seq::{EvCtrl, EventType, PortCap, PortType, Seq};
    with_studio("alsa", |outside| {
        let seq = Seq::open(None, None, true).expect("ALSA sequencer");
        let client_name = format!("km-agent-{}", std::process::id());
        seq.set_client_name(&std::ffi::CString::new(client_name.clone()).unwrap())
            .unwrap();
        let sink = seq
            .create_simple_port(
                c"sink",
                PortCap::WRITE | PortCap::SUBS_WRITE,
                PortType::MIDI_GENERIC,
            )
            .unwrap();
        let port = format!("{client_name}:sink");
        let (handle, _clock, _) = conductor::spawn(session(&port, None), Box::new(|_| true));
        let (_events, incoming) = rtrb::RingBuffer::new(16);
        crate::midi::io::spawn(incoming, handle.clone());

        let deadline = Instant::now() + WAIT;
        while !handle
            .shared()
            .routing()
            .ports
            .iter()
            .any(|p| p.output && p.name == port)
        {
            assert!(
                Instant::now() < deadline,
                "MIDI thread did not publish {port}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let _leader = producer(&handle, outside);
        let mut input = seq.input();
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(
                Instant::now() < deadline,
                "software sink did not receive CC"
            );
            if input.event_input_pending(true).unwrap() == 0 {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let event = input.event_input().unwrap();
            if event.get_type() == EventType::Controller {
                let cc = event.get_data::<EvCtrl>().unwrap();
                assert_eq!(
                    (event.get_dest().port, cc.channel, cc.param, cc.value),
                    (sink, 4, 74, 35)
                );
                break;
            }
        }
        let deadline = Instant::now() + WAIT;
        loop {
            let logged = handle.shared().monitor.since(0, &Filter::default(), 100);
            if logged.iter().any(|r| {
                r.dir == Dir::Out
                    && r.client == seq.client_id().unwrap()
                    && r.port == sink
                    && r.msg
                        == Observed::Midi(Msg::Control {
                            channel: 4,
                            controller: 74,
                            value: 35,
                        })
                    && r.parameter.as_deref() == Some("Desk · colour")
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "missing named output in monitor: {logged:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    });
}
