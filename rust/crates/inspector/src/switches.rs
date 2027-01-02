//! Loopback HTTP endpoints for runtime test switches (`/api/debug/v1/switches`).
//!
//! Preserves EURYDICE's loopback-only, exact `Host` / `Origin`, `Sec-Fetch-Site`,
//! and `Content-Type: application/json` guards while exposing the `list`, `get`,
//! and `set` contract modeled after OpenWatch `internal/switches/switches.go`
//! (`LicenseRef-OpenWatch-Snapshot-1.0`).

use std::io;

use orpheus_core::{SwitchEntry, SwitchError, SwitchSet};
use serde::{Deserialize, Serialize};

use super::{
    ParsedHeaders, PeerStream, error_response, error_response_allow, read_json_post, respond,
};

pub(super) const ROUTE: &str = "/api/debug/v1/switches";

/// Allows a JSON-encoded 4096-byte UTF-8 switch value plus name and envelope
/// overhead while rejecting oversized request bodies.
const MAX_SWITCH_BODY_BYTES: usize = 16 * 1024 + 512;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetSwitchRequest {
    name: String,
    value: String,
}

#[derive(Serialize)]
struct ListSwitchesReply {
    switches: Vec<SwitchEntry>,
    generation: u64,
}

#[derive(Serialize)]
struct GetSwitchReply {
    name: String,
    value: String,
    set: bool,
    generation: u64,
}

#[derive(Serialize)]
struct SetSwitchReply {
    ok: bool,
    name: String,
    value: String,
    generation: u64,
}

#[derive(Serialize)]
struct ErrorReply {
    ok: bool,
    error: String,
}

pub(super) fn is_route(route: &str) -> bool {
    route == ROUTE
}

pub(super) fn serve(
    socket: &mut PeerStream,
    store: &SwitchSet,
    method: Option<&str>,
    query: Option<&str>,
    headers: &ParsedHeaders,
    initial_body: &[u8],
) -> io::Result<()> {
    match method {
        Some("GET") => {
            if headers.content_length.unwrap_or(0) != 0 || !initial_body.is_empty() {
                return error_response(socket, "400 Bad Request");
            }
            match query {
                None => {
                    let body = serde_json::to_vec(&ListSwitchesReply {
                        switches: store.list(),
                        generation: store.generation(),
                    })
                    .map_err(io::Error::other)?;
                    respond(socket, "200 OK", "application/json", &body)
                }
                Some(raw_query) => {
                    let Some(name) = parse_name_query(raw_query) else {
                        return error_response(socket, "400 Bad Request");
                    };
                    if !store.is_registered(name) {
                        return respond_json_error(
                            socket,
                            "404 Not Found",
                            format!("switches: no such switch: {name:?}"),
                        );
                    }
                    let value = store.get(name);
                    let set = value.is_some();
                    let body = serde_json::to_vec(&GetSwitchReply {
                        name: name.to_owned(),
                        value: value.unwrap_or_default(),
                        set,
                        generation: store.generation(),
                    })
                    .map_err(io::Error::other)?;
                    respond(socket, "200 OK", "application/json", &body)
                }
            }
        }
        Some("POST") => {
            if query.is_some() {
                return error_response(socket, "400 Bad Request");
            }
            let Some(body) =
                read_json_post::<{ MAX_SWITCH_BODY_BYTES + 1 }>(socket, headers, initial_body)?
            else {
                return Ok(());
            };
            let Ok(req) = serde_json::from_slice::<SetSwitchRequest>(&body) else {
                return error_response(socket, "400 Bad Request");
            };
            match store.set(&req.name, &req.value) {
                Ok(()) => {
                    let reply = SetSwitchReply {
                        ok: true,
                        value: store.lookup(&req.name),
                        name: req.name,
                        generation: store.generation(),
                    };
                    let bytes = serde_json::to_vec(&reply).map_err(io::Error::other)?;
                    respond(socket, "200 OK", "application/json", &bytes)
                }
                Err(err @ SwitchError::Unknown(_)) => {
                    respond_json_error(socket, "404 Not Found", err.to_string())
                }
                Err(err @ SwitchError::InvalidValue { .. }) => {
                    respond_json_error(socket, "400 Bad Request", err.to_string())
                }
            }
        }
        _ => error_response_allow(socket, "405 Method Not Allowed", Some("GET, POST")),
    }
}

fn parse_name_query(query: &str) -> Option<&str> {
    let name = query.strip_prefix("name=")?;
    if name.is_empty() || name.contains('&') {
        return None;
    }
    Some(name)
}

fn respond_json_error(socket: &mut PeerStream, status: &str, error: String) -> io::Result<()> {
    let body = serde_json::to_vec(&ErrorReply { ok: false, error }).map_err(io::Error::other)?;
    respond(socket, status, "application/json", &body)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpStream,
        sync::Arc,
    };

    use orpheus_core::{MAX_SWITCH_VALUE_BYTES, SwitchDescriptor, SwitchSet};

    use crate::{DebugHttp, InspectorGeometry, InspectorOptions};

    struct StubGeometry;
    impl InspectorGeometry for StubGeometry {
        fn initial_view_json(&self) -> std::io::Result<Vec<u8>> {
            Ok(br#"{"ok":true}"#.to_vec())
        }
        fn region_view_json(
            &self,
            _center: [f64; 3],
            _half_extent: f64,
        ) -> Option<std::io::Result<Vec<u8>>> {
            None
        }
        fn collision_compare_json(
            &self,
            _origin: [f64; 3],
            _direction: [f64; 3],
            _length: f64,
            _mask: Option<u16>,
            _radius: f32,
            _top: f32,
        ) -> Option<std::io::Result<Vec<u8>>> {
            None
        }
    }

    fn send_http(addr: std::net::SocketAddr, request: &[u8]) -> (String, String) {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream.write_all(request).expect("write");
        let mut resp = String::new();
        stream.read_to_string(&mut resp).expect("read");
        let (head, body) = resp.split_once("\r\n\r\n").expect("http framing");
        let status = head.lines().next().unwrap_or_default().to_owned();
        (status, body.to_owned())
    }

    fn post_switch(addr: std::net::SocketAddr, json: &str) -> (String, String) {
        let req = format!(
            "POST /api/debug/v1/switches HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Origin: http://{addr}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{json}",
            json.len()
        );
        send_http(addr, req.as_bytes())
    }

    #[test]
    fn switches_endpoints_list_get_set_reset_and_reject_invalid() {
        let store = Arc::new(SwitchSet::with_descriptors([
            SwitchDescriptor::new("zeta", "last switch", ""),
            SwitchDescriptor::new("alpha", "first switch", "off"),
        ]));
        let mut http = DebugHttp::bind_with_options(
            0,
            StubGeometry,
            || Ok(serde_json::json!({"ok": true})),
            InspectorOptions {
                switches: Some(Arc::clone(&store)),
                ..InspectorOptions::default()
            },
        )
        .expect("bind");
        let addr = http.addr();

        // Initial sorted list.
        let req = format!("GET /api/debug/v1/switches HTTP/1.1\r\nHost: {addr}\r\n\r\n");
        let (status, body) = send_http(addr, req.as_bytes());
        assert_eq!(status, "HTTP/1.1 200 OK");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
        let switches = parsed["switches"].as_array().expect("switches array");
        assert_eq!(switches.len(), 2);
        assert_eq!(switches[0]["name"], "alpha");
        assert_eq!(switches[1]["name"], "zeta");
        assert_eq!(parsed["generation"], 0);

        // Set alpha.
        let (status, body) = post_switch(addr, r#"{"name":"alpha","value":"  on  "}"#);
        assert_eq!(status, "HTTP/1.1 200 OK");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["value"], "on");
        assert_eq!(parsed["generation"], 1);

        // Get alpha.
        let req = format!("GET /api/debug/v1/switches?name=alpha HTTP/1.1\r\nHost: {addr}\r\n\r\n");
        let (status, body) = send_http(addr, req.as_bytes());
        assert_eq!(status, "HTTP/1.1 200 OK");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed["set"], true);
        assert_eq!(parsed["value"], "on");

        // Unknown switch rejected on GET and POST without mutation.
        let req =
            format!("GET /api/debug/v1/switches?name=unknown HTTP/1.1\r\nHost: {addr}\r\n\r\n");
        let (status, _) = send_http(addr, req.as_bytes());
        assert_eq!(status, "HTTP/1.1 404 Not Found");

        let (status, _) = post_switch(addr, r#"{"name":"unknown","value":"1"}"#);
        assert_eq!(status, "HTTP/1.1 404 Not Found");

        // Control char rejected without mutation.
        let (status, _) = post_switch(addr, r#"{"name":"alpha","value":"bad\nval"}"#);
        assert_eq!(status, "HTTP/1.1 400 Bad Request");

        // > 4096 bytes rejected without mutation.
        let too_long = serde_json::json!({
            "name": "alpha",
            "value": "a".repeat(MAX_SWITCH_VALUE_BYTES + 1)
        })
        .to_string();
        let (status, _) = post_switch(addr, &too_long);
        assert_eq!(status, "HTTP/1.1 400 Bad Request");
        assert_eq!(store.lookup("alpha"), "on");

        // Empty value resets to default.
        let (status, body) = post_switch(addr, r#"{"name":"alpha","value":""}"#);
        assert_eq!(status, "HTTP/1.1 200 OK");
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(parsed["value"], "");
        assert_eq!(store.get("alpha"), None);

        // Cross-site POST refused.
        let xsite = format!(
            "POST /api/debug/v1/switches HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Origin: http://{addr}\r\n\
             Sec-Fetch-Site: cross-site\r\n\
             Content-Type: application/json\r\n\
             Content-Length: 27\r\n\r\n{{\"name\":\"alpha\",\"value\":\"x\"}}"
        );
        let (status, _) = send_http(addr, xsite.as_bytes());
        assert_eq!(status, "HTTP/1.1 403 Forbidden");
        assert_eq!(store.get("alpha"), None);

        http.stop().expect("stop");
    }
}
