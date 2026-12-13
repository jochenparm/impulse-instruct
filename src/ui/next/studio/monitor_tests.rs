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
