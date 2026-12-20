use super::MonitorPanel;
use crate::command::{At, Author, Command, Session, Transaction};
use crate::conductor;
use crate::midi::monitor::{Dir, Observed, Tap};
use crate::midi::router::{PortInfo, RouterStatus};
use crate::model::routing::Msg;
use crate::ui::next::screen_tests::{Screen, press, release};

#[test]
fn the_armed_track_is_the_one_shown_when_pressed() {
    // Replace before egui even receives the down event, or while it is held.
    for replace_before_press in [Some(true), Some(false), None] {
        let (handle, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
        let submit = |cmds| {
            handle
                .submit(Transaction {
                    author: Author::User,
                    label: "Tracks".into(),
                    at: At::Now,
                    cmds,
                })
                .recv()
                .unwrap()
                .unwrap()
        };
        let add = || {
            submit(vec![Command::AddTrack {
                name: "Keys".into(),
                role: None,
            }]);
        };
        add();
        let initial = handle.view();
        let track = &initial.session.project.tracks[0];
        let replace = || {
            handle.undo().recv().unwrap().unwrap();
            add();
            let view = handle.view();
            let project = &view.session.project;
            assert_eq!(project.tracks[0].id, track.id);
            assert!(project.track_by_allocation(&track.allocation).is_none());
        };
        let mut panel = MonitorPanel::default();
        let screen = Screen::new(egui::vec2(1280., 720.));
        let mut draw = |events| {
            let frame = handle.view();
            screen.frame(events, |ui| {
                panel.show(ui, &frame, &handle);
            })
        };
        draw(vec![]);
        let menu = draw(vec![])["midi.record-arm"].rect.center();
        draw(press(menu));
        draw(release(menu));
        draw(vec![]);
        let id = format!("midi.record-arm.{}", track.id.0);
        let point = draw(vec![])[&id].rect.center();
        if replace_before_press == Some(true) {
            replace();
        }
        draw(press(point));
        if replace_before_press == Some(false) {
            replace();
        }
        let visible = draw(vec![]);
        assert!(visible[&id].rect.contains(point));
        assert_eq!(visible[&id].label.as_deref(), Some("Keys"));
        draw(release(point));
        submit(vec![]); // Drain the arm request, if any.
        assert_eq!(
            handle.view().session.perf.record,
            replace_before_press.is_none().then_some(track.id),
            "replacement before press dispatch: {replace_before_press:?}"
        );
    }
}

fn port(port: i32, name: &str) -> PortInfo {
    PortInfo {
        client: 21,
        port,
        name: name.into(),
        input: true,
        output: false,
        network: false,
    }
}

#[test]
fn an_open_port_picker_keeps_the_target_when_a_row_above_it_disappears() {
    check_port_change(false);
}

#[test]
fn a_new_port_cannot_inherit_a_held_click_on_its_predecessor() {
    check_port_change(true);
}

fn check_port_change(replace: bool) {
    let (handle, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
    let publish = |ports| {
        handle.shared().publish_routing(RouterStatus {
            ports,
            ..Default::default()
        })
    };
    let screen = Screen::new(egui::vec2(800., 500.));
    let mut devices = crate::ui::devices::Devices::default();
    let mut draw = |events| screen.frame(events, |ui| devices.clock(ui, &handle));
    let menu = "studio.monitor.port";
    let target = "studio.monitor.port.choice.21.1";
    let profile = "studio.monitor.profile";

    publish(vec![port(0, "Other"), port(1, "Keys")]);
    draw(vec![]);
    let open = draw(vec![])[menu].rect.center();
    draw(press(open));
    draw(release(open));
    draw(vec![]);
    let point = draw(vec![])[target].rect.center();
    if replace {
        draw(press(point));
        publish(vec![port(0, "Other"), port(1, "Replacement")]);
    } else {
        publish(vec![port(1, "Keys")]);
    }
    let held = draw(vec![]);
    assert!(held[target].rect.contains(point));
    if replace {
        // Even the original name returning at the same address needs a fresh click.
        publish(vec![port(0, "Other"), port(1, "Keys")]);
        draw(vec![]);
    } else {
        draw(press(point));
    }
    draw(release(point));
    let mut after = draw(vec![]);
    assert_eq!(after.contains_key(profile), !replace);

    // Reopening must use the current list, and a fresh click must work.
    if after.contains_key(target) {
        draw(press(open));
        draw(release(open));
        after = draw(vec![]);
    }
    assert!(!after.contains_key(target));
    draw(press(open));
    draw(release(open));
    draw(vec![]);
    let updated = draw(vec![]);
    assert_eq!(
        updated.contains_key("studio.monitor.port.choice.21.0"),
        replace
    );
    let select = if replace {
        target
    } else {
        "studio.monitor.port.off"
    };
    let point = updated[select].rect.center();
    draw(press(point));
    draw(release(point));
    assert_eq!(draw(vec![]).contains_key(profile), replace);
}

fn tap(port: i32, value: u8) -> Tap {
    Tap {
        at: std::time::Instant::now(),
        dir: Dir::In,
        client: 21,
        port,
        msg: Observed::Midi(Msg::Control {
            channel: 0,
            controller: 71,
            value,
        }),
        parameter: None,
        profile: None,
        sysex: vec![],
    }
}

#[test]
fn duplicate_names_have_addresses_in_rows_filters_and_the_sidebar() {
    let (handle, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
    handle.shared().publish_routing(RouterStatus {
        ports: vec![port(0, "Solo"), port(1, "Desk:Keys"), port(2, "Desk:Keys")],
        ..Default::default()
    });
    let log = &handle.shared().monitor;
    log.push(vec![tap(1, 16), tap(2, 16), tap(1, 42), tap(2, 42)]);
    let records = log.since(0, &Default::default(), 10);
    let screen = Screen::new(egui::vec2(1920., 960.));
    let mut panel = MonitorPanel::default();
    let mut draw = |events| {
        screen.frame(events, |ui| {
            panel.show(ui, &handle.view(), &handle);
        })
    };
    draw(vec![]);
    let both = draw(vec![]);
    assert_eq!(
        both["monitor.filter.port.21.0"].label.as_deref(),
        Some("Solo")
    );
    for r in &records[2..] {
        let address = format!("21:{}", r.port);
        for id in [
            format!("monitor.event.{}", r.seq),
            format!("monitor.filter.port.21.{}", r.port),
            format!("monitor.port.21.{}", r.port),
        ] {
            let label = both[&id].label.as_deref().unwrap();
            assert!(label.contains(&address), "{id} showed {label}");
        }
    }
    let second = both["monitor.filter.port.21.2"].rect.center();
    draw(press(second));
    draw(release(second));
    let filtered = draw(vec![]);
    assert!(filtered.contains_key(&format!("monitor.event.{}", records[2].seq)));
    assert!(!filtered.contains_key(&format!("monitor.event.{}", records[3].seq)));
}

#[test]
fn a_frozen_row_keeps_its_source_when_an_address_is_reused() {
    let (handle, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
    let connect = |ports| {
        handle.shared().publish_routing(RouterStatus {
            ports,
            ..Default::default()
        })
    };
    connect(vec![port(1, "Desk:Lead")]);
    let log = &handle.shared().monitor;
    log.push([tap(1, 25)]);
    let screen = Screen::new(egui::vec2(1440., 920.));
    let mut panel = MonitorPanel::default();
    let mut draw = |events| {
        screen.frame(events, |ui| {
            let view = handle.view();
            ui.horizontal(|ui| panel.actions(ui, &handle, view.epoch()));
            panel.show(ui, &view, &handle);
        })
    };
    draw(vec![]);
    let before = draw(vec![]);
    let first = &before["monitor.event.1"].label;
    assert!(first.as_ref().unwrap().contains("Desk:Lead"));
    let pause = before["monitor.pause"].rect.center();
    draw(press(pause));
    draw(release(pause));
    connect(vec![]);
    assert_eq!(&draw(vec![])["monitor.event.1"].label, first);
    connect(vec![port(1, "Desk:Bass")]);
    assert_eq!(&draw(vec![])["monitor.event.1"].label, first);
    log.push([tap(1, 50)]);
    let paused = draw(vec![]);
    assert!(!paused.contains_key("monitor.event.2"));
    let resume = paused["monitor.pause"].rect.center();
    draw(press(resume));
    draw(release(resume));
    let after = draw(vec![]);
    assert_eq!(&after["monitor.event.1"].label, first);
    assert!(
        after["monitor.event.2"]
            .label
            .as_ref()
            .unwrap()
            .contains("Desk:Bass")
    );
}

#[test]
fn disambiguating_a_port_does_not_split_its_note_on_from_its_release() {
    let (handle, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
    let log = &handle.shared().monitor;
    for (ports, msg) in [
        (
            vec![port(1, "Desk:Keys")],
            Msg::NoteOn {
                channel: 0,
                key: 64,
                velocity: 90,
            },
        ),
        (
            vec![port(1, "Desk:Keys"), port(2, "Desk:Keys")],
            Msg::NoteOff {
                channel: 0,
                key: 64,
                velocity: 0,
            },
        ),
    ] {
        handle.shared().publish_routing(RouterStatus {
            ports,
            ..Default::default()
        });
        log.push([Tap {
            msg: Observed::Midi(msg),
            ..tap(1, 0)
        }]);
    }
    let stats = log.named_stats();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].0.label.as_ref(), "21:1 · Desk:Keys");
    assert_eq!(stats[0].1.messages, 2);
}

#[test]
fn a_paused_monitor_keeps_the_sender_even_if_the_address_changes_before_draining() {
    let (handle, _ports, _worker) = conductor::spawn(Session::default(), Box::new(|_| true));
    let connect = |ports| {
        handle.shared().publish_routing(RouterStatus {
            ports,
            ..Default::default()
        })
    };
    let log = &handle.shared().monitor;
    let screen = Screen::new(egui::vec2(1440., 920.));
    let mut panel = MonitorPanel::default();
    let mut draw = |events| {
        screen.frame(events, |ui| {
            let view = handle.view();
            ui.horizontal(|ui| panel.actions(ui, &handle, view.epoch()));
            panel.show(ui, &view, &handle);
        })
    };
    connect(vec![port(1, "Desk:Lead")]);
    draw(vec![]);
    let pause = draw(vec![])["monitor.pause"].rect.center();
    draw(press(pause));
    draw(release(pause));
    log.push([tap(1, 63)]);

    // The worker has seen two more messages but the monitor thread hasn't
    // drained them yet. The second sender isn't in the list of ports.
    let names = log.names();
    let sysex = |port| Tap {
        msg: Observed::SysEx { sysex_bytes: 3 },
        sysex: vec![0xf0, 0x7d, 0xf7],
        ..tap(port, 0)
    };
    let queued = [sysex(1).named(&names), sysex(2).named(&names)];
    connect(vec![]);
    connect(vec![port(1, "Desk:Bass"), port(2, "Desk:Keys")]);
    log.push_named(queued);
    log.push([tap(1, 64)]);
    let counts = log.named_stats();
    for (name, messages) in [("Desk:Lead", 2), ("21:2", 1), ("Desk:Bass", 1)] {
        assert!(
            counts
                .iter()
                .any(|(label, stat)| label.label.as_ref() == name && stat.messages == messages)
        );
    }
    let paused = draw(vec![]);
    assert!(!paused.contains_key("monitor.event.1"));
    let resume = paused["monitor.pause"].rect.center();
    draw(press(resume));
    draw(release(resume));
    let after = draw(vec![]);
    for (seq, expected) in [
        (1, "Desk:Lead"),
        (2, "Desk:Lead"),
        (3, "21:2"),
        (4, "Desk:Bass"),
    ] {
        let label = after[&format!("monitor.event.{seq}")]
            .label
            .as_deref()
            .unwrap();
        assert!(
            label.contains(expected),
            "{label} should identify {expected}"
        );
        assert!(!label.contains("Desk:Keys"));
    }
}
