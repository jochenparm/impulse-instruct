// ─── api/guard.rs ────────────────────────────────────────────────────────────
// Who may talk to the HTTP API.  A prompt costs money and some routes write
// files, so:
//
//   • the server binds loopback unless `--api-host` says otherwise;
//   • a request from a browser page on another origin is refused (`Origin`
//     check — this also covers blind POSTs and the WebSocket, which CORS does
//     not), as is a request that reaches a loopback-bound server under a
//     foreign `Host` name (DNS rebinding);
//   • when bound beyond loopback, every request needs a Bearer token.
//
// Non-browser clients (curl, scripts, MCP clients) send no `Origin`, so local
// use needs no configuration.  Everything but the middleware itself is pure.

use axum::{
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Name of the environment / `.env` variable holding the API token.
pub const TOKEN_VAR: &str = "KAPELLMEISTER_API_TOKEN";

#[derive(Clone)]
pub struct Guard {
    /// The listener is bound to a loopback address.
    pub loopback_bind: bool,
    /// Required as `Authorization: Bearer <token>` when set.
    pub token: Option<String>,
}

impl Guard {
    /// Decide how the API may start on `host`.  Exposing it beyond this
    /// machine without a token is refused; on loopback the token is unused.
    pub fn for_host(host: IpAddr, token: Option<String>) -> Result<Self, String> {
        match (host.is_loopback(), token) {
            (true, _) => Ok(Self {
                loopback_bind: true,
                token: None,
            }),
            (false, Some(token)) => Ok(Self {
                loopback_bind: false,
                token: Some(token),
            }),
            (false, None) => Err(format!(
                "--api-host {host} exposes the HTTP API beyond this machine. \
                 Refusing to start without {TOKEN_VAR} (environment or .env)."
            )),
        }
    }
}

/// Parse the `--api-host` value: an IP address, or `localhost`.
pub fn parse_api_host(s: &str) -> Result<IpAddr, String> {
    if s.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    s.parse()
        .map_err(|_| format!("--api-host: '{s}' is not an IP address"))
}

fn is_port(s: &str) -> bool {
    !s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit())
}

/// True for `localhost`, 127.0.0.0/8 and `[::1]`, each with an optional
/// numeric port — the forms a `Host` header takes for a local request.
pub fn is_loopback_host(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        let Some((v6, after)) = rest.split_once(']') else {
            return false;
        };
        let port_ok = after.is_empty() || after.strip_prefix(':').is_some_and(is_port);
        return port_ok && v6.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
    }
    let name = match host.split_once(':') {
        Some((name, port)) if is_port(port) => name,
        Some(_) => return false,
        None => host,
    };
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// True for an `Origin` of a page served from this machine.  `null` (file
/// pages, sandboxed frames) and anything without an http(s) scheme are not.
pub fn is_loopback_origin(origin: &str) -> bool {
    origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .is_some_and(is_loopback_host)
}

/// `Authorization: Bearer <token>` with the exact token, compared without an
/// early exit on the first differing byte.
pub fn bearer_matches(header: Option<&str>, token: &str) -> bool {
    let Some(given) = header.and_then(|h| h.strip_prefix("Bearer ")) else {
        return false;
    };
    given.len() == token.len()
        && given
            .bytes()
            .zip(token.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

/// Admit or refuse one request from its `Host`, `Origin` and
/// `Authorization` headers.
pub fn check_request(
    guard: &Guard,
    host: Option<&str>,
    origin: Option<&str>,
    authorization: Option<&str>,
) -> Result<(), StatusCode> {
    if origin.is_some_and(|o| !is_loopback_origin(o)) {
        return Err(StatusCode::FORBIDDEN);
    }
    if guard.loopback_bind && !host.is_some_and(is_loopback_host) {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some(token) = &guard.token
        && !bearer_matches(authorization, token)
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

pub async fn guard_mw(State(guard): State<Guard>, req: Request, next: Next) -> Response {
    let verdict = {
        // A header that is present but not valid text must not pass as absent.
        let text = |name| req.headers().get(name).map(|v| v.to_str().unwrap_or("\0"));
        let host = text(header::HOST).or_else(|| req.uri().authority().map(|a| a.as_str()));
        check_request(
            &guard,
            host,
            text(header::ORIGIN),
            text(header::AUTHORIZATION),
        )
    };
    match verdict {
        Ok(()) => next.run(req).await,
        Err(code) => code.into_response(),
    }
}
