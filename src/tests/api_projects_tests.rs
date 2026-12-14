// ─── tests/api_projects_tests.rs ─────────────────────────────────────────────
// Projects by name over HTTP and MCP (src/api/projects.rs, src/api/mcp.rs)
// and through the Producer's tools (src/agent/tools/projects.rs): names only, every
// project always saved, and the handle's refusals passed on unchanged.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::api::guard::Guard;
use crate::api::{EngineApi, build_router};
use crate::command::{Author, Command, Session};
use crate::conductor::Handle;
use crate::projects::{CHECKPOINT_NEEDS_GIT, Handle as Projects};

/// A data folder of this test's own.
fn home(test: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "km-api-projects-{}-{test}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn conductor() -> Handle {
    crate::conductor::spawn(Session::default(), Box::new(|_| true)).0
}

/// Add a track as the user and wait until it is there.
fn add_track(conductor: &Handle, name: &str) {
    let tx = crate::command::Transaction {
        author: Author::User,
        label: "add".into(),
        at: crate::command::At::Now,
        cmds: vec![Command::AddTrack {
            name: name.into(),
            role: None,
        }],
    };
    let landed = conductor.submit(tx).recv_timeout(Duration::from_secs(2));
    landed.unwrap().unwrap();
}

fn track_names(conductor: &Handle) -> Vec<String> {
    let view = conductor.view();
    let tracks = view.session.project.tracks.iter();
    tracks.map(|t| t.name.clone()).collect()
}

fn app(test: &str) -> (Router, Handle, Projects) {
    let conductor = conductor();
    let projects = Projects::start(conductor.clone(), home(test)).unwrap();
    let engine = EngineApi {
        projects: Some(projects.clone()),
        ..Default::default()
    };
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    (
        build_router(guard, conductor.clone(), engine),
        conductor,
        projects,
    )
}

/// One request; the status and the JSON body (or the event-stream's data).
async fn send(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "localhost")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2025-11-25");
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = app.clone().oneshot(request.body(body).unwrap()).await;
    let response = response.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 2_000_000).await.unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let value = serde_json::from_str(text).ok().or_else(|| {
        text.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .find_map(|data| serde_json::from_str(data.trim()).ok())
    });
    (status, value.unwrap_or(Value::Null))
}

async fn post(app: &Router, route: &str, body: Value) -> (StatusCode, Value) {
    send(app, "POST", &format!("/api/projects/{route}"), Some(body)).await
}

fn recorded_track(h: &Handle, projects: &Projects) {
    use crate::engine::{bounce::Studio, registry::Registry};
    use crate::model::{AudioClip, TrackId, audio::MediaRef};
    projects.attach_renderer(Studio {
        helper: PathBuf::new(),
        registry: Registry::default(),
        exports: PathBuf::new(),
        live: None,
    });
    let mut audio = AudioClip::new(MediaRef::recorded(48_000, vec![[0.25, -0.5]; 400]).unwrap());
    audio.gain = 0.5;
    let done = h.submit(crate::command::Transaction {
        author: Author::User,
        label: "Voice".into(),
        at: crate::command::At::Now,
        cmds: vec![
            Command::AddAudioTrack {
                name: "Voice".into(),
                role: None,
            },
            Command::AddAudioClip {
                track: TrackId(0),
                name: "Pass".into(),
                len: 16,
                audio: audio.into(),
            },
        ],
    });
    done.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
}

#[tokio::test]
async fn http_freeze_and_mcp_bounce_use_the_recorded_source_and_keep_undo() {
    let (app, h, projects) = app("freeze-http");
    recorded_track(&h, &projects);
    let epoch = h.view().epoch();
    let path = "/api/tracks/freeze";
    let (status, _) = send(&app, "POST", path, Some(json!({"track":0,"epoch":epoch+1}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(&app, "POST", path, Some(json!({"track":0,"path":"x"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = send(&app, "POST", path, Some(json!({"track":0,"epoch":epoch}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let track = || h.view().session.project.tracks[0].clone();
    let frozen = track();
    assert!(frozen.frozen.is_some());
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"bounce_in_place","arguments":{"track":0,"epoch":epoch}}});
    let (_, response) = send(&app, "POST", "/mcp", Some(call)).await;
    assert!(
        response["result"]["structuredContent"]["rev"].is_u64(),
        "{response}"
    );
    let bounced = track();
    assert!(bounced.frozen.is_none());
    let audio = bounced.clips[0].audio.as_ref().unwrap();
    assert_eq!(audio.gain, 1.);
    assert_eq!(audio.media.pcm().unwrap().samples[0], [0.125, -0.25]);
    h.undo()
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    assert_eq!(track(), frozen);
    h.undo()
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap();
    assert!(track().frozen.is_none());
    assert_eq!(track().clips[0].audio.as_ref().unwrap().gain, 0.5);
    projects.close(Duration::from_secs(5)).unwrap();
}

#[tokio::test]
async fn projects_are_named_checkpointed_and_opened_over_http() {
    let (app, conductor, projects) = app("http");
    let (status, listed) = send(&app, "GET", "/api/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    let first = listed["current"]["name"].as_str().unwrap().to_owned();
    assert_eq!(listed["projects"][0]["name"], first.as_str(), "{listed}");
    assert_eq!(listed["current"]["checkpoints"], json!([]));
    assert!(listed["current"].get("dirty").is_none(), "{listed}");

    add_track(&conductor, "Bass");
    let (status, renamed) = post(&app, "rename", json!({ "name": "First" })).await;
    assert_eq!(
        (status, &renamed["name"]),
        (StatusCode::OK, &json!("First"))
    );
    // A name, never a path, and no save or discard any more.
    let (status, _) = post(&app, "rename", json!({ "name": "../First" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let path = json!({ "path": "/tmp/First.kmproj" });
    assert_eq!(post(&app, "rename", path).await.0, StatusCode::BAD_REQUEST);
    let (status, _) = post(&app, "save", json!({ "name": "First" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let discard = json!({ "discard": true });
    assert_eq!(post(&app, "new", discard).await.0, StatusCode::BAD_REQUEST);

    let (status, checkpoint) = post(&app, "checkpoint", json!({ "name": "Bass in" })).await;
    let (_, listed) = send(&app, "GET", "/api/projects", None).await;
    assert_eq!(listed["current"]["history_pending"], false);
    let history = listed["current"]["history_enabled"].as_bool().unwrap();
    if history {
        assert_eq!(status, StatusCode::OK, "{checkpoint}");
        assert_eq!(listed["current"]["checkpoints"], json!(["Bass in"]));
    } else {
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(checkpoint["error"], CHECKPOINT_NEEDS_GIT);
    }

    let (status, new) = send(&app, "POST", "/api/projects/new", None).await;
    assert_eq!(status, StatusCode::OK, "{new}");
    let untitled = new["name"].as_str().unwrap().to_owned();
    assert!(track_names(&conductor).is_empty());
    add_track(&conductor, "Lead");
    let (status, opened) = post(&app, "open", json!({ "name": "First" })).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let (_, project) = send(&app, "GET", "/api/project", None).await;
    assert_eq!(project["epoch"], opened["rev"]);
    assert_eq!(track_names(&conductor), ["Bass"]);
    // What was left is still there.
    let (status, _) = post(&app, "open", json!({ "name": untitled })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(track_names(&conductor), ["Lead"]);

    let (status, copy) = post(&app, "duplicate", json!({ "name": "First" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let refusal = projects.duplicate("First", Author::User).unwrap_err();
    assert_eq!(copy["error"], refusal.as_str(), "the handle's own words");
    let (status, copy) = post(&app, "duplicate", json!({ "name": "Second" })).await;
    assert_eq!(status, StatusCode::OK, "{copy}");
    assert_eq!(track_names(&conductor), ["Lead"]);
    let (_, listed) = send(&app, "GET", "/api/projects", None).await;
    assert_eq!(listed["current"]["name"], "Second");
    let names: Vec<_> = listed["projects"].as_array().unwrap().iter().collect();
    let names: Vec<_> = names.iter().filter_map(|p| p["name"].as_str()).collect();
    assert!(
        ["First", "Second", untitled.as_str()]
            .iter()
            .all(|n| names.contains(n)),
        "{names:?}"
    );
}

#[tokio::test]
async fn mcp_names_checkpoints_and_opens_projects() {
    let (app, conductor, projects) = app("mcp");
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}});
    assert_eq!(
        send(&app, "POST", "/mcp", Some(init)).await.0,
        StatusCode::OK
    );
    let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    send(&app, "POST", "/mcp", Some(ready)).await;
    let mut id = 1;
    let mut call = async |name: &str, args: Value| {
        id += 1;
        let call = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":args}});
        send(&app, "POST", "/mcp", Some(call)).await.1
    };

    let gone = call("save_project", json!({})).await;
    assert!(gone["error"].is_object(), "{gone}");
    add_track(&conductor, "Bass");
    let renamed = call("rename_project", json!({ "name": "Song" })).await["result"].clone();
    assert_eq!(renamed["structuredContent"]["name"], "Song", "{renamed}");
    let point = call("checkpoint_project", json!({ "name": "Bass in" })).await;
    let point = &point["result"];
    if projects.status().history_enabled {
        assert_ne!(point["isError"], true, "{point}");
        assert_eq!(projects.status().checkpoints, ["Bass in"]);
    } else {
        assert_eq!(point["structuredContent"]["error"], CHECKPOINT_NEEDS_GIT);
    }
    let path = call("open_project", json!({ "name": "../Song" })).await["result"].clone();
    assert_eq!(path["isError"], true, "{path}");

    let new = call("new_project", json!({})).await["result"].clone();
    assert_ne!(new["isError"], true, "{new}");
    add_track(&conductor, "Lead");
    let opened = call("open_project", json!({ "name": "Song" })).await["result"].clone();
    let rev = &opened["structuredContent"]["rev"];
    assert_eq!(conductor.view().epoch(), rev.as_u64().unwrap(), "{opened}");
    assert_eq!(track_names(&conductor), ["Bass"]);
    let copy = call("duplicate_project", json!({ "name": "Song" })).await["result"].clone();
    let refusal = projects.duplicate("Song", Author::User).unwrap_err();
    assert_eq!(copy["structuredContent"]["error"], refusal.as_str());
    let copy = call("duplicate_project", json!({ "name": "Song 2" })).await["result"].clone();
    assert_ne!(copy["isError"], true, "{copy}");
    let listed = call("list_projects", json!({})).await["result"].clone();
    assert_eq!(listed["structuredContent"]["current"]["name"], "Song 2");
    assert_eq!(track_names(&conductor), ["Bass"]);
}

#[tokio::test]
async fn without_a_projects_folder_the_routes_say_so() {
    let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
    let app = build_router(guard, conductor(), EngineApi::default());
    let (status, body) = send(&app, "GET", "/api/projects", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("not available"));
}

#[test]
fn a_copy_asked_for_one_project_is_not_made_of_another_opened_meanwhile() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    // One blocking thread, held, so the copy waits until B is open.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let data = home("copy-scope");
        let conductor = conductor();
        let projects = Projects::start(conductor.clone(), data.clone()).unwrap();
        add_track(&conductor, "B track");
        projects.rename("B").unwrap();
        projects.new_project(Author::User).unwrap();
        add_track(&conductor, "A track");
        projects.rename("A").unwrap();
        let engine = EngineApi {
            projects: Some(projects.clone()),
            ..Default::default()
        };
        let guard = Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap();
        let app = build_router(guard, conductor.clone(), engine);
        let (ready, entered) = std::sync::mpsc::channel();
        let (release, held_until) = std::sync::mpsc::channel::<()>();
        let held = tokio::task::spawn_blocking(move || {
            ready.send(()).unwrap();
            held_until.recv().unwrap();
        });
        entered.recv().unwrap();
        let mut copy = Box::pin(post(&app, "duplicate", json!({ "name": "A copy" })));
        poll_fn(|cx| {
            assert!(copy.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        projects.open("B", Author::User).unwrap();
        release.send(()).unwrap();
        held.await.unwrap();
        let (status, refused) = copy.await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"], crate::conductor::REPLACED);
        assert!(!data.join("projects/A copy").exists());
        assert_eq!(projects.status().name, "B");
    });
}

// ─── the Producer's project tools ─────────────────────────────────────────────

mod producer {
    use super::*;
    use crate::agent::project_files;
    use crate::agent::tools::{Effect, PluginInfo, Stage, World, project_tools, run_tool};
    use crate::llm::chat::ToolCall;

    fn tool(stage: &mut Stage, projects: &Projects, name: &str, args: Value) -> (bool, String) {
        let world = World {
            plugins: &[] as &[PluginInfo],
            params: &|_, _| None,
            players: &[],
            listen: &|_, _| Err("no engine".into()),
            insert_params: &|_| None,
            sounds: &[],
            device_dir: std::path::Path::new("/nonexistent"),
            projects: Some(projects),
        };
        let call = ToolCall {
            id: "c".into(),
            name: name.into(),
            args,
        };
        let result = run_tool(stage, &world, &call);
        (result.ok, result.content)
    }

    #[test]
    fn producer_render_is_exclusive_and_cannot_follow_a_reused_track_number() {
        let (_, h, projects) = app("freeze-producer");
        recorded_track(&h, &projects);
        let stage = || {
            Stage::new(
                h.view().session.clone(),
                Author::Agent(crate::agent::PRODUCER.into()),
            )
        };
        let mut turn = stage();
        let (ok, msg) = tool(&mut turn, &projects, "freeze_track", json!({"track":0}));
        assert!(ok, "{msg}");
        assert!(!tool(&mut turn, &projects, "new_project", json!({})).0);
        h.undo()
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        recorded_track(&h, &projects);
        project_files(&projects, turn.effects);
        assert!(h.view().session.project.tracks[0].frozen.is_none());
        let mut current = stage();
        assert!(tool(&mut current, &projects, "freeze_track", json!({"track":0})).0);
        project_files(&projects, current.effects);
        assert!(h.view().session.project.tracks[0].frozen.is_some());
        let mut turn = stage();
        assert!(
            tool(
                &mut turn,
                &projects,
                "checkpoint_project",
                json!({"name":"Before"})
            )
            .0
        );
        let (ok, why) = tool(&mut turn, &projects, "bounce_in_place", json!({"track":0}));
        assert!(!ok && why.contains("own turn"), "{why}");
        projects.close(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn the_producer_checkpoints_and_switches_projects_once_its_turn_is_over() {
        let names: Vec<_> = project_tools().iter().map(|t| t.name.clone()).collect();
        assert_eq!(
            names,
            [
                "list_projects",
                "checkpoint_project",
                "open_project",
                "new_project",
                "duplicate_project",
                "freeze_track",
                "bounce_in_place"
            ]
        );
        let conductor = conductor();
        let projects = Projects::start(conductor.clone(), home("producer")).unwrap();
        add_track(&conductor, "Bass");
        projects.rename("Song").unwrap();
        let producer = Author::Agent(crate::agent::PRODUCER.into());
        let mut stage = Stage::new(conductor.view().session.clone(), producer);

        let (ok, said) = tool(
            &mut stage,
            &projects,
            "open_project",
            json!({"name": "Hit"}),
        );
        assert!(!ok && said.contains("no project named"), "{said}");
        let (ok, said) = tool(&mut stage, &projects, "save_project", json!({"name": null}));
        assert!(!ok, "there is no save any more: {said}");
        let (ok, said) = tool(
            &mut stage,
            &projects,
            "checkpoint_project",
            json!({"name": "../x"}),
        );
        assert!(!ok, "{said}");
        let point = json!({"name": "Bass in"});
        assert!(tool(&mut stage, &projects, "checkpoint_project", point).0);
        let copy = json!({"name": "Song copy"});
        assert!(tool(&mut stage, &projects, "duplicate_project", copy).0);
        let (ok, said) = tool(&mut stage, &projects, "new_project", json!({}));
        assert!(!ok && said.contains("already replaces"), "{said}");
        assert_eq!(
            stage.effects,
            [
                Effect::CheckpointProject {
                    name: "Bass in".into()
                },
                Effect::DuplicateProject {
                    name: "Song copy".into()
                },
            ]
        );
        // A sound put in place after the turn could be missed by a checkpoint in it.
        let mut loading = Stage::new(conductor.view().session.clone(), Author::User);
        loading.effects.push(Effect::LoadSound {
            track: crate::model::TrackId(0),
            plugin: "clap:synth".into(),
            id: "s1".into(),
        });
        for name in ["checkpoint_project", "duplicate_project"] {
            let (ok, said) = tool(&mut loading, &projects, name, json!({"name": "x"}));
            assert!(!ok && said.contains("separate turns"), "{name}: {said}");
        }
        let mut player = Stage::for_player(conductor.view().session.clone(), "Drummer");
        for name in ["checkpoint_project", "duplicate_project", "new_project"] {
            let (ok, _) = tool(&mut player, &projects, name, json!({"name": "x"}));
            assert!(!ok, "a player has no project tools: {name}");
        }

        // Once the turn is over: in order, for the project it was for.
        let epoch = conductor.view().epoch();
        let lines = project_files(&projects.in_epoch(epoch), stage.effects.clone());
        let said: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        let history = projects.status().history_enabled;
        let checkpoint = match history {
            true => "Did set the checkpoint \"Bass in\".".to_owned(),
            false => format!("Could not set the checkpoint \"Bass in\": {CHECKPOINT_NEEDS_GIT}"),
        };
        let mut expected = vec![checkpoint.as_str()];
        if history {
            expected.push("Did duplicate the project as \"Song copy\".");
        }
        assert_eq!(said, expected);
        if !history {
            return;
        }
        assert_eq!(projects.status().name, "Song copy");
        assert_eq!(projects.status().checkpoints, ["Bass in"]);
        assert_eq!(track_names(&conductor), ["Bass"]);
        let (ok, listed) = tool(&mut stage, &projects, "list_projects", json!({}));
        assert!(ok && listed.contains("Song copy") && listed.contains("Bass in"));
        // What was asked for the project before does nothing now.
        let open = vec![Effect::OpenProject {
            name: "Song".into(),
        }];
        let lines = project_files(&projects.in_epoch(epoch), open);
        assert_eq!(
            lines[0].text,
            format!("Could not open \"Song\": {}.", crate::conductor::REPLACED)
        );
        assert_eq!(projects.status().name, "Song copy");
    }

    #[test]
    fn the_producer_names_projects_exactly_and_refuses_extra_arguments() {
        let conductor = conductor();
        let projects = Projects::start(conductor.clone(), home("producer-exact")).unwrap();
        projects.rename("Song").unwrap();
        let producer = Author::Agent(crate::agent::PRODUCER.into());
        // As over HTTP and MCP: the name as given, and nothing but the name.
        let cases = [
            (
                "open_project",
                json!({"name": " Song"}),
                r#"named \" Song\""#,
            ),
            (
                "checkpoint_project",
                json!({"name": "Bass in "}),
                "ends with a space",
            ),
            (
                "duplicate_project",
                json!({"name": " Copy"}),
                "starts nor ends",
            ),
            (
                "open_project",
                json!({"name": "Song", "force": 1}),
                "unknown field `force`",
            ),
            (
                "checkpoint_project",
                json!({"name": "B", "at": 1}),
                "unknown field `at`",
            ),
            (
                "duplicate_project",
                json!({"name": "C", "open": 1}),
                "unknown field `open`",
            ),
            (
                "new_project",
                json!({"name": "Fresh"}),
                "takes no arguments",
            ),
            (
                "list_projects",
                json!({"query": "Song"}),
                "takes no arguments",
            ),
        ];
        let wrong: Vec<String> = cases
            .into_iter()
            .filter_map(|(name, args, reason)| {
                let mut stage = Stage::new(conductor.view().session.clone(), producer.clone());
                let (ok, said) = tool(&mut stage, &projects, name, args.clone());
                let refused = !ok && said.contains(reason) && stage.effects.is_empty();
                (!refused).then(|| format!("{name} {args}: {said}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
