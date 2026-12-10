//! The control channel against a real helper process.

use std::path::Path;

use km_ipc::client::HelperClient;
use km_ipc::wire::{Format, Reply, Request};

fn helper() -> HelperClient {
    HelperClient::spawn(Path::new(env!("CARGO_BIN_EXE_km-host"))).expect("helper starts")
}

#[test]
fn helper_answers_hello_and_ping_and_quits() {
    let mut h = helper();
    assert_eq!(h.request(Request::Ping, &[]).unwrap().0, Reply::Pong);
    assert_eq!(h.request(Request::Quit, &[]).unwrap().0, Reply::Ok);
    for _ in 0..200 {
        if h.exited() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("helper did not exit after Quit");
}

#[test]
fn requests_without_a_plugin_are_refused_not_fatal() {
    let mut h = helper();
    let err = h.request(Request::GetParams, &[]).unwrap_err();
    assert!(err.to_string().contains("no plugin loaded"), "{err}");
    let load = Request::Load {
        format: Format::Clap,
        path: "/nonexistent/plugin.clap".into(),
        plugin_id: String::new(),
    };
    assert!(h.request(load, &[]).is_err());
    // Still alive and in sync after two errors.
    assert_eq!(h.request(Request::Ping, &[]).unwrap().0, Reply::Pong);
}

#[test]
fn helper_exits_when_the_app_goes_away() {
    let h = helper();
    let pid = h.pid();
    drop(h);
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "helper {pid} survived its client"
    );
}
