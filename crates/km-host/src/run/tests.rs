use super::*;
use km_ipc::wire::{Edit, Format};

fn request(
    helper: &mut Helper,
    socket: &mut UnixStream,
    body: Request,
    blob: &[u8],
) -> (Reply, Vec<f64>) {
    let message = Message::Request {
        seq: 1,
        body,
        params_after_load: true,
    };
    write_frame(socket, &message, blob).unwrap();
    assert!(helper.serve_request().unwrap());
    let mut edits = Vec::new();
    loop {
        match read_frame(socket).unwrap().0 {
            Message::Reply { body, .. } => return (body, edits),
            Message::Notice {
                body:
                    Notice::ParamEdit {
                        edit: Edit::Value(value),
                        ..
                    },
            } => edits.push(value),
            Message::Notice { .. } => {}
            Message::Request { .. } => unreachable!(),
        }
    }
}

fn same_turn_load(format: Format, bundle: &str, id: &str) {
    let mut plugin = backend::load(format, &support::bundles().join(bundle), id).unwrap();
    let (processor, _) = plugin.activate(48000., 128).unwrap();
    let original = plugin.state().unwrap();
    let quiet = plugin
        .presets()
        .unwrap()
        .into_iter()
        .find(|p| p.name == "Quiet")
        .unwrap();
    let (mut client, socket) = UnixStream::pair().unwrap();
    let (chain, _fd) = Chain::create().unwrap();
    let mut helper = Helper {
        socket,
        backend: Some(plugin),
        audio: Some(AudioThread::spawn(chain, 0, processor, 48000, 128, None).unwrap()),
        window: None,
        timers: vec![],
        fds: vec![],
    };
    for (load, state, expected) in [
        (Request::LoadPreset { id: quiet.id }, &[][..], Some(0.25)),
        (Request::SetState, original.as_slice(), Some(0.5)),
        (Request::SetState, &[0xff][..], None),
        (
            Request::LoadPreset {
                id: "missing".into(),
            },
            &[][..],
            None,
        ),
    ] {
        helper.serve_plugin();
        // A window callback during this turn, after idle but before the request.
        helper.loaded().unwrap().queue_test_gain(0.75);
        let (reply, source) = request(&mut helper, &mut client, load, state);
        assert_eq!(source, [0.75], "{format:?} source edit before {reply:?}");
        if let Some(gain) = expected {
            let Reply::Params { params } = reply else {
                panic!("{reply:?}")
            };
            assert_eq!(params[0].value, gain);
            helper
                .audio
                .as_mut()
                .unwrap()
                .apply_parameters(&[])
                .unwrap();
            assert_eq!(helper.loaded().unwrap().params()[0].value, gain);
        } else {
            assert!(matches!(reply, Reply::Err { .. }));
        }
        helper.loaded().unwrap().queue_test_gain(0.375);
        helper.serve_plugin();
        let (_, destination) = request(&mut helper, &mut client, Request::Ping, &[]);
        assert_eq!(destination, [0.375], "{format:?} fresh edit after reply");
    }
    helper.shutdown();
}

#[test]
fn vst3_edits_stay_before_the_load_reply() {
    same_turn_load(
        Format::Vst3,
        "KM Test Sine.vst3",
        "4B4D544553542053494E452056535433",
    );
}

#[cfg(feature = "lv2")]
#[test]
fn lv2_edits_stay_before_the_load_reply() {
    same_turn_load(
        Format::Lv2,
        "km-test-sine.lv2",
        "urn:kapellmeister:test-sine",
    );
}
