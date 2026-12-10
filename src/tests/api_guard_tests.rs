// ─── tests/api_guard_tests.rs ─────────────────────────────────────────────────
// Who may talk to the HTTP API (src/api/guard.rs): loopback Host / Origin
// forms, the Bearer token for exposed binds, and one end-to-end check that
// the guard really sits in front of every route, the WebSocket included.

use crate::api::guard::{
    Guard, bearer_matches, check_request, is_loopback_host, is_loopback_origin, parse_api_host,
};
use axum::http::StatusCode;
use std::net::IpAddr;

fn local() -> Guard {
    Guard::for_host("127.0.0.1".parse().unwrap(), None).unwrap()
}

#[test]
fn loopback_host_forms() {
    for ok in [
        "localhost",
        "LOCALHOST:8765",
        "127.0.0.1",
        "127.0.0.1:8765",
        "127.8.9.10",
        "[::1]",
        "[::1]:8765",
    ] {
        assert!(is_loopback_host(ok), "{ok}");
    }
    for bad in [
        "",
        "evil.example",
        "localhost.evil.example",
        "evil.example:8765",
        "192.168.1.10:8765",
        "localhost:abc",
        "localhost:",
        "127.0.0.1:8765:1",
        "[::1",
        "[::1]x",
        "[2001:db8::1]:8765",
        "::1",
    ] {
        assert!(!is_loopback_host(bad), "{bad}");
    }
}

#[test]
fn loopback_origin_forms() {
    for ok in [
        "http://localhost:3000",
        "https://127.0.0.1",
        "http://[::1]:5173",
    ] {
        assert!(is_loopback_origin(ok), "{ok}");
    }
    for bad in [
        "https://evil.example",
        "null",
        "localhost",
        "file://localhost",
        "http://localhost.evil.example",
        "http://localhost:3000/path",
    ] {
        assert!(!is_loopback_origin(bad), "{bad}");
    }
}

#[test]
fn api_host_parses_addresses_and_localhost() {
    assert_eq!(
        parse_api_host("localhost").unwrap(),
        "127.0.0.1".parse::<IpAddr>().unwrap()
    );
    assert_eq!(
        parse_api_host("0.0.0.0").unwrap(),
        "0.0.0.0".parse::<IpAddr>().unwrap()
    );
    assert!(parse_api_host("::1").unwrap().is_loopback());
    assert!(parse_api_host("my-host.lan").is_err());
}

#[test]
fn exposing_the_api_requires_a_token() {
    let lan: IpAddr = "0.0.0.0".parse().unwrap();
    let err = Guard::for_host(lan, None).err().expect("must refuse");
    assert!(err.contains("IMPULSE_API_TOKEN"), "{err}");
    let guard = Guard::for_host(lan, Some("s3cret".into())).unwrap();
    assert!(!guard.loopback_bind);
    assert_eq!(guard.token.as_deref(), Some("s3cret"));
    // On loopback a configured token is not enforced.
    assert!(
        Guard::for_host("127.0.0.1".parse().unwrap(), Some("x".into()))
            .unwrap()
            .token
            .is_none()
    );
}

#[test]
fn bearer_must_match_exactly() {
    assert!(bearer_matches(Some("Bearer s3cret"), "s3cret"));
    for bad in [
        None,
        Some("s3cret"),
        Some("Bearer "),
        Some("Bearer s3cre"),
        Some("Bearer s3cretX"),
        Some("bearer s3cret"),
        Some("Bearer S3CRET"),
    ] {
        assert!(!bearer_matches(bad, "s3cret"), "{bad:?}");
    }
}

#[test]
fn local_requests_without_origin_pass_and_browser_cross_origin_is_refused() {
    let g = local();
    // curl / scripts / MCP clients: loopback Host, no Origin.
    assert_eq!(
        check_request(&g, Some("127.0.0.1:8765"), None, None),
        Ok(())
    );
    assert_eq!(
        check_request(
            &g,
            Some("localhost:8765"),
            Some("http://localhost:3000"),
            None
        ),
        Ok(())
    );
    // A page on another origin, also when it only fires a blind request.
    assert_eq!(
        check_request(
            &g,
            Some("127.0.0.1:8765"),
            Some("https://evil.example"),
            None
        ),
        Err(StatusCode::FORBIDDEN)
    );
    assert_eq!(
        check_request(&g, Some("127.0.0.1:8765"), Some("null"), None),
        Err(StatusCode::FORBIDDEN)
    );
    // DNS rebinding: the request reaches loopback under a foreign name.
    assert_eq!(
        check_request(&g, Some("evil.example:8765"), None, None),
        Err(StatusCode::FORBIDDEN)
    );
    assert_eq!(
        check_request(&g, None, None, None),
        Err(StatusCode::FORBIDDEN)
    );
}

#[test]
fn exposed_bind_needs_the_token_and_still_refuses_foreign_origins() {
    let g = Guard::for_host("0.0.0.0".parse().unwrap(), Some("s3cret".into())).unwrap();
    let host = Some("192.168.1.10:8765");
    assert_eq!(
        check_request(&g, host, None, None),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(
        check_request(&g, host, None, Some("Bearer wrong")),
        Err(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(check_request(&g, host, None, Some("Bearer s3cret")), Ok(()));
    assert_eq!(
        check_request(
            &g,
            host,
            Some("https://evil.example"),
            Some("Bearer s3cret")
        ),
        Err(StatusCode::FORBIDDEN),
        "a correct token does not admit a foreign browser origin"
    );
}

// ─── wiring: the guard sits in front of every route ───────────────────────────

fn api() -> crate::api::ApiState {
    let (llm_tx, _llm_rx) = crossbeam_channel::unbounded();
    let (api_log_tx, _log_rx) = crossbeam_channel::unbounded();
    crate::api::ApiState {
        app_state: std::sync::Arc::new(parking_lot::RwLock::new(crate::state::AppState::default())),
        llm_tx,
        api_log_tx,
        params_dirty: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }
}

async fn serve(guard: Guard) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, crate::api::build_router(api(), guard))
            .await
            .unwrap();
    });
    addr
}

/// Send one raw HTTP/1.1 request and return the response status code.
async fn status(addr: std::net::SocketAddr, method: &str, path: &str, headers: &str) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("{method} {path} HTTP/1.1\r\n{headers}Content-Length: 0\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).await.unwrap();
    let line = String::from_utf8_lossy(&buf[..n]);
    line.split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0)
}

#[tokio::test]
async fn guard_fronts_http_blind_post_and_websocket_routes() {
    let addr = serve(local()).await;
    let host = format!("Host: 127.0.0.1:{}\r\n", addr.port());
    let evil = format!("{host}Origin: https://evil.example\r\n");

    assert_eq!(status(addr, "GET", "/api/state", &host).await, 200);
    assert_eq!(status(addr, "GET", "/api/state", &evil).await, 403);
    // A body-less POST needs no CORS preflight in a browser: it must be refused here.
    assert_eq!(
        status(addr, "POST", "/api/sequencer/stop", &evil).await,
        403
    );
    assert_eq!(
        status(addr, "POST", "/api/sequencer/stop", &host).await,
        200
    );
    // The WebSocket handshake is not covered by CORS at all.
    let ws = "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    assert_eq!(
        status(addr, "GET", "/api/ws/state", &format!("{evil}{ws}")).await,
        403
    );
    assert_eq!(
        status(addr, "GET", "/api/ws/state", &format!("{host}{ws}")).await,
        101
    );
    // DNS rebinding.
    assert_eq!(
        status(addr, "GET", "/api/state", "Host: evil.example\r\n").await,
        403
    );
}

#[tokio::test]
async fn exposed_server_enforces_the_bearer_token() {
    let guard = Guard {
        loopback_bind: false,
        token: Some("s3cret".into()),
    };
    let addr = serve(guard).await;
    let host = format!("Host: 192.168.1.10:{}\r\n", addr.port());
    assert_eq!(status(addr, "GET", "/api/state", &host).await, 401);
    assert_eq!(
        status(
            addr,
            "GET",
            "/api/state",
            &format!("{host}Authorization: Bearer nope\r\n")
        )
        .await,
        401
    );
    assert_eq!(
        status(
            addr,
            "GET",
            "/api/state",
            &format!("{host}Authorization: Bearer s3cret\r\n")
        )
        .await,
        200
    );
}
