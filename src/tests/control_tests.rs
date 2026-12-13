use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use rosc::{OscBundle, OscMessage, OscPacket, OscType};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::api::{build_router, guard::Guard};
use crate::command::{At, Author, Command, Session};
use crate::model::TrackId;

fn guard(local: bool) -> Guard {
    Guard::for_host(
        if local { "127.0.0.1" } else { "0.0.0.0" }.parse().unwrap(),
        (!local).then(|| "test-token".into()),
    )
    .unwrap()
}

fn app(guard: Guard) -> Router {
    let (handle, _ports, _join) = crate::conductor::spawn(Session::default(), Box::new(|_| true));
    build_router(guard, handle, Default::default())
}

fn init() -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})
}

async fn post(
    app: &Router,
    path: &str,
    data: Value,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let mut req = Request::post(path)
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json");
    for &(k, v) in headers {
        req.headers_mut().unwrap().insert(
            axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
            v.parse().unwrap(),
        );
    }
    let response = app
        .clone()
        .oneshot(req.body(Body::from(data.to_string())).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 2_000_000).await.unwrap();
    let body = std::str::from_utf8(&bytes).unwrap();
    let value = serde_json::from_str(body)
        .ok()
        .or_else(|| {
            body.lines()
                .filter_map(|s| s.strip_prefix("data:"))
                .find_map(|s| serde_json::from_str(s.trim()).ok())
        })
        .unwrap_or(Value::Null);
    (parts.status, parts.headers, value)
}

#[tokio::test]
async fn the_app_guard_checks_mcp_before_the_handshake() {
    let local = app(guard(true));
    for headers in [
        [("host", "unrelated.example")],
        [("origin", "https://unrelated.example")],
    ] {
        assert_eq!(
            post(&local, "/mcp", init(), &headers).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let remote = app(guard(false));
    assert_eq!(
        post(&remote, "/mcp", init(), &[]).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(
            &remote,
            "/mcp",
            init(),
            &[("authorization", "Bearer test-token")]
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn mcp_lists_typed_tools_and_the_conductor_attributes_their_transactions() {
    let app = app(guard(true));
    let (status, headers, hello) = post(&app, "/mcp", init(), &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hello["result"]["serverInfo"]["name"], "Kapellmeister");
    assert!(!headers.contains_key("mcp-session-id"));
    let h = [("mcp-protocol-version", "2025-11-25")];
    let notify = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    assert_eq!(post(&app, "/mcp", notify, &h).await.0, StatusCode::ACCEPTED);
    let list = post(
        &app,
        "/mcp",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        &h,
    )
    .await
    .2;
    let tools = list["result"]["tools"].as_array().unwrap();
    let grouped = tools
        .iter()
        .find(|t| t["name"] == "apply_transaction")
        .unwrap();
    let names = grouped["inputSchema"]["properties"]["cmds"]["items"]["properties"]["cmd"]["enum"]
        .as_array()
        .unwrap();
    for name in [
        "record",
        "arm_track",
        "set_record_input",
        "set_audio_input",
        "record_takes",
        "audition_take",
        "set_record_settings",
        "record_scene",
        "record_timeline",
        "arm_automation",
        "touch_automation",
    ] {
        assert!(!tools.iter().any(|t| t["name"] == name), "{name}");
        assert!(!names.iter().any(|n| n == name), "{name}");
    }
    let set = tools.iter().find(|t| t["name"] == "set_tempo").unwrap();
    assert_eq!(set["inputSchema"]["properties"]["bpm"]["type"], "number");
    let call = |id, name, args| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
    let denied = post(&app, "/mcp", call(3, "set_tempo", json!({"bpm":0})), &h)
        .await
        .2;
    assert_eq!(denied["result"]["isError"], true);
    let saved=post(&app,"/mcp",call(4,"apply_transaction",json!({"label":"Verse","cmds":[{"cmd":"add_track","name":"Bass"},{"cmd":"set_tempo","bpm":126}]})),&h).await.2;
    assert_eq!(saved["result"]["structuredContent"]["rev"], 1);
    for (i, cmd) in [
        json!({"cmd":"record","track":0}),
        json!({"cmd":"arm_track","track":0,"armed":true}),
        json!({"cmd":"set_record_input","track":0,"input":{"kind":"routed"}}),
        json!({"cmd":"set_audio_input","track":0,"input":null}),
        json!({"cmd":"set_record_settings","settings":{"grid":240,"replace":true}}),
        json!({"cmd":"record_scene","scene":null}),
        json!({"cmd":"record_timeline","start":{}}),
        json!({"cmd":"arm_automation","armed":true}),
        json!({"cmd":"touch_automation","track":0,"target":{"kind":"volume"},"value":1.}),
        json!({"cmd":"record_takes","track":0,"name":"Voice","len":100,"takes":[{"notes":[],"midi":[]}]}),
    ]
    .into_iter()
    .enumerate()
    {
        let arm = json!({"label":"Arm","cmds":[cmd]});
        let refused = post(&app, "/mcp", call(7 + i, "apply_transaction", arm), &h)
            .await
            .2;
        assert_eq!(refused["result"]["isError"], true, "{refused}");
    }
    for (name, args) in [
        ("arm_track", json!({"track":0,"armed":true})),
        (
            "set_record_input",
            json!({"track":0,"input":{"kind":"routed"}}),
        ),
        (
            "set_record_settings",
            json!({"settings":{"grid":240,"replace":false}}),
        ),
    ] {
        let (_, _, answer) = post(&app, &format!("/api/cmd/{name}"), args, &[]).await;
        assert_eq!(answer["rev"], 1, "{answer}");
    }
    let stale = json!({"label":"Old","epoch":1,"cmds":[{"cmd":"set_tempo","bpm":90}]});
    let stale = post(&app, "/mcp", call(6, "apply_transaction", stale), &h)
        .await
        .2;
    assert_eq!(stale["result"]["isError"], true, "{stale}");
    assert!(stale.to_string().contains(crate::conductor::REPLACED));
    let log = post(&app, "/mcp", call(5, "get_log", json!({"since":0})), &h)
        .await
        .2;
    let entry = &log["result"]["structuredContent"]["entries"][0];
    assert_eq!(entry["author"]["kind"], "mcp");
    assert_eq!(entry["lines"].as_array().unwrap().len(), 2);
    assert_eq!(
        post(
            &app,
            "/api/cmd/set_tempo",
            json!({"cmd":"stop","bpm":88}),
            &[]
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let rest = post(&app, "/api/cmd/set_tempo", json!({"bpm":88}), &[])
        .await
        .2;
    assert_eq!(rest["rev"], 2);
}

fn msg(address: &str, args: Vec<OscType>) -> OscPacket {
    OscPacket::Message(OscMessage {
        addr: address.into(),
        args,
    })
}
fn bundle(content: Vec<OscPacket>) -> OscPacket {
    OscPacket::Bundle(OscBundle {
        timetag: (0, 1).into(),
        content,
    })
}

#[test]
fn osc_groups_commands_checks_the_complete_packet_and_authenticates_remote_writes() {
    let actions = vec![
        msg("/kapellmeister/track/1/pan", vec![OscType::Float(0.25)]),
        msg("/kapellmeister/next_bar/set_tempo", vec![OscType::Int(132)]),
    ];
    let tx = crate::osc::translate(bundle(actions.clone()), &guard(true)).unwrap();
    assert_eq!(tx.at, At::NextBar);
    assert_eq!(tx.author, Author::Osc);
    assert!(matches!(
        tx.cmds[0],
        Command::SetMix {
            track: TrackId(1),
            pan: Some(0.25),
            ..
        }
    ));
    assert!(matches!(tx.cmds[1], Command::SetTempo { bpm: 132.0 }));
    let mut invalid = actions.clone();
    invalid.push(msg("/unknown", Vec::new()));
    assert!(crate::osc::translate(bundle(invalid), &guard(true)).is_err());
    assert!(crate::osc::translate(bundle(actions.clone()), &guard(false)).is_err());
    let mut authenticated = vec![msg(
        "/kapellmeister/auth",
        vec![OscType::String("test-token".into())],
    )];
    authenticated.extend(actions);
    assert_eq!(
        crate::osc::translate(bundle(authenticated), &guard(false))
            .unwrap()
            .cmds,
        tx.cmds
    );
}
