//! An outside controller edits the project over the real REST, MCP and OSC listeners.

use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, UdpSocket};

use rosc::{OscMessage, OscPacket, OscType};
use serde_json::{Value, json};

use crate::app::{App, Opts};

struct Mcp<'a> {
    app: &'a App,
    session: Option<String>,
    version: Option<String>,
    id: u64,
}

impl Mcp<'_> {
    fn send(&mut self, message: Value) -> ureq::http::Response<ureq::Body> {
        let mut req = self
            .app
            .http
            .post(self.app.url("/mcp"))
            .header("Accept", "application/json, text/event-stream");
        if let Some(session) = &self.session {
            req = req.header("Mcp-Session-Id", session);
        }
        if let Some(version) = &self.version {
            req = req.header("MCP-Protocol-Version", version);
        }
        let response = req.send_json(message).expect("MCP HTTP response");
        if let Some(id) = response.headers().get("Mcp-Session-Id") {
            self.session = Some(id.to_str().unwrap().to_owned());
        }
        response
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let mut response = self.send(json!({
            "jsonrpc":"2.0", "id":self.id, "method":method, "params":params
        }));
        assert_eq!(response.status(), 200, "{method}");
        let reply: Value = if response.body().mime_type() == Some("text/event-stream") {
            BufReader::new(response.body_mut().as_reader())
                .lines()
                .map(|line| line.expect("MCP event stream"))
                .find_map(|line| {
                    let data = line.strip_prefix("data:")?.trim();
                    if data.is_empty() {
                        return None;
                    }
                    let message: Value = serde_json::from_str(data).expect("MCP event JSON");
                    (message["id"] == self.id).then_some(message)
                })
                .expect("MCP reply with matching id")
        } else {
            response.body_mut().read_json().expect("MCP JSON reply")
        };
        assert_eq!(reply["jsonrpc"], "2.0");
        assert_eq!(reply["id"], self.id);
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply.get("result").expect("MCP result").clone()
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":arguments}))
    }
}

#[test]
#[ignore = "runs the real app and its private listeners on a virtual display"]
fn ci_13_outside_control() {
    let app = App::start(Opts {
        osc: true,
        ui: "next",
        ..Opts::default()
    });
    assert_eq!(app.get("/api/status").1["name"], "Kapellmeister");
    let foreign = app
        .http
        .get(app.url("/api/status"))
        .header("Origin", "https://example.invalid")
        .call()
        .unwrap();
    assert_eq!(foreign.status(), 403, "foreign Origin must be refused");

    let mut mcp = Mcp {
        app: &app,
        session: None,
        version: None,
        id: 0,
    };
    let init = mcp.request(
        "initialize",
        json!({
            "protocolVersion":"2025-11-25","capabilities":{},
            "clientInfo":{"name":"km-acceptance","version":"1"}
        }),
    );
    assert_eq!(init["serverInfo"]["name"], "Kapellmeister");
    mcp.version = Some(
        init["protocolVersion"]
            .as_str()
            .expect("negotiated version")
            .to_owned(),
    );
    let ack = mcp.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    assert_eq!(ack.status(), 202, "MCP initialization notification");
    let tools = mcp.request("tools/list", json!({}));
    for name in ["get_project", "set_tempo", "apply_transaction"] {
        assert!(
            tools["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == name),
            "{name} missing"
        );
    }

    let (status, added) = app.post("/api/cmd/add_track", json!({"name":"From REST"}));
    assert_eq!(status, 200, "{added}");
    let track = added["created"][0]["track"].as_u64().unwrap();
    let project = mcp.tool("get_project", json!({}));
    assert!(
        project["structuredContent"]["project"]["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == track && t["name"] == "From REST")
    );
    let refused = mcp.tool("set_tempo", json!({"bpm":0}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(refused["structuredContent"]["error"].is_string());
    assert_eq!(
        app.get("/api/project").1["project"]["tempo"],
        project["structuredContent"]["project"]["tempo"]
    );

    let label = "MCP mix and rename";
    let edited = mcp.tool(
        "apply_transaction",
        json!({"at":"now","label":label,"cmds":[
            {"cmd":"set_mix","track":track,"pan":0.25},
            {"cmd":"rename_track","track":track,"name":"From MCP"}
        ]}),
    );
    assert_ne!(edited["isError"], true, "{edited}");
    let rev = edited["structuredContent"]["rev"].as_u64().unwrap();
    let (status, log) = app.get(&format!("/api/log?since={}", rev - 1));
    assert_eq!(status, 200);
    assert!(
        log.as_array()
            .unwrap()
            .iter()
            .any(|e| e["rev"] == rev && e["label"] == label && e["author"]["kind"] == "mcp")
    );
    let state = app.get("/api/project").1;
    assert!(
        state["project"]["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == track && t["name"] == "From MCP" && t["mix"]["pan"] == 0.25)
    );

    // The listener has bound port zero before the HTTP server starts.
    let log = std::fs::read_to_string(app.dir.join("app.log")).unwrap();
    let addr: SocketAddr = log
        .lines()
        .find_map(|line| {
            line.split_once("OSC listening on ")
                .map(|(_, addr)| addr.trim())
        })
        .expect("bound OSC address")
        .parse()
        .unwrap();
    assert!(addr.ip().is_loopback() && addr.port() != 0, "{addr}");
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let packet = rosc::encoder::encode(&OscPacket::Message(OscMessage {
        addr: "/kapellmeister/tempo".into(),
        args: vec![OscType::Int(137)],
    }))
    .unwrap();
    socket.send_to(&packet, addr).unwrap();
    app.until("OSC tempo in the project and command log", 5.0, |app| {
        let bpm = app.get("/api/project").1["project"]["tempo"]["bpm"].as_f64()?;
        let log = app.get(&format!("/api/log?since={rev}")).1;
        (bpm == 137.0 && log.as_array()?.iter().any(|e| e["author"]["kind"] == "osc")).then_some(())
    });
    app.until("the window shows the OSC tempo", 5.0, |app| {
        let tree = app.tree();
        let value = tree.by_id("transport.tempo")?.value.as_deref()?;
        (value.strip_suffix(" BPM")?.parse::<f64>().ok()? == 137.0).then_some(())
    });
    app.shot("outside-control");
    assert_eq!(
        app.post("/api/cmd/remove_track", json!({"track":track})).0,
        200
    );
}
