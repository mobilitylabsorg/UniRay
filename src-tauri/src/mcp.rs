//! An MCP server (Model Context Protocol, Streamable HTTP) for AI agents:
//! the state of the VPN and the corporate networks, and turning a corporate
//! network on or off as its switch does. Off unless the user turns it on in
//! the settings; it listens on 127.0.0.1 only and wants the token the
//! settings show (`Authorization: Bearer <token>`), so neither a web page
//! nor another user's process can drive it.
//!
//! It answers each JSON-RPC request with JSON (no SSE stream), which the
//! protocol allows: `initialize`, `tools/list`, `tools/call`, `ping`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::app::App;
use crate::core::Status;
use crate::corp::CorpState;

const PROTOCOL_VERSION: &str = "2025-06-18";
/// How long corp_connect waits for the tunnel to come up or fail.
const WAIT_UP: Duration = Duration::from_secs(60);

/// The running server, with the port and token it was started with.
#[derive(Default)]
pub struct Mcp {
    running: Mutex<Option<(Arc<Server>, u16, String)>>,
}

/// Starts, restarts or stops the server as the settings say; makes the token
/// when there is none.
pub fn apply(app: &AppHandle) {
    let state = app.state::<App>();
    let (enabled, port, token) = {
        let mut store = state.store.lock().unwrap();
        if store.data.settings.mcp_enabled && store.data.settings.mcp_token.is_empty() {
            store.data.settings.mcp_token = uniray_core::engine::secret();
            let _ = store.save();
        }
        let settings = &store.data.settings;
        (settings.mcp_enabled, settings.mcp_port, settings.mcp_token.clone())
    };
    let mcp = app.state::<Mcp>();
    let mut running = mcp.running.lock().unwrap();
    if let Some((_, current_port, current_token)) = running.as_ref() {
        if enabled && *current_port == port && *current_token == token {
            return;
        }
    }
    if let Some((server, _, _)) = running.take() {
        server.unblock();
    }
    if !enabled {
        return;
    }
    let server = match Server::http(("127.0.0.1", port)) {
        Ok(server) => Arc::new(server),
        Err(err) => {
            crate::logs::push(app, &format!("[Error] MCP: cannot listen on 127.0.0.1:{port}: {err}"));
            return;
        }
    };
    *running = Some((server.clone(), port, token.clone()));
    let handle = app.clone();
    let spawned = std::thread::Builder::new().name("mcp".into()).spawn(move || {
        for request in server.incoming_requests() {
            let (app, token) = (handle.clone(), token.clone());
            // Each on its own thread: corp_connect waits for the tunnel.
            std::thread::spawn(move || serve(&app, &token, request));
        }
    });
    if spawned.is_ok() {
        crate::logs::push(app, &format!("[Info] MCP: listening on http://127.0.0.1:{port}/mcp"));
    }
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("a valid header")
}

fn serve(app: &AppHandle, token: &str, mut request: Request) {
    let respond = |request: Request, status: u16, body: Option<Value>| {
        let response = match body {
            Some(body) => Response::from_string(body.to_string()).with_header(header("Content-Type", "application/json")),
            None => Response::from_string(String::new()),
        };
        let _ = request.respond(response.with_status_code(status));
    };
    let header_value = |name: &str| {
        request
            .headers()
            .iter()
            .find(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str().to_owned())
    };
    // A page in a browser could reach a loopback port; it would send its Origin.
    if header_value("Origin").is_some_and(|origin| !is_local_origin(&origin)) {
        return respond(request, 403, None);
    }
    let authorized = header_value("Authorization")
        .and_then(|value| value.strip_prefix("Bearer ").map(|given| constant_time_eq(given.trim(), token)))
        .unwrap_or(false);
    if !authorized {
        return respond(request, 401, Some(json!({ "error": "the UniRay MCP token is missing or wrong" })));
    }
    let path = request.url().split('?').next().unwrap_or_default().to_owned();
    if path != "/mcp" {
        return respond(request, 404, None);
    }
    match request.method() {
        Method::Post => {}
        // No server-sent events stream; sessions are not kept.
        Method::Get | Method::Delete => return respond(request, 405, None),
        _ => return respond(request, 405, None),
    }
    let mut body = String::new();
    if std::io::Read::read_to_string(&mut request.as_reader(), &mut body).is_err() {
        return respond(request, 400, None);
    }
    let Ok(message) = serde_json::from_str::<Value>(&body) else {
        return respond(request, 400, Some(rpc_error(Value::Null, -32700, "parse error")));
    };
    // A notification or a response from the client: accepted, nothing to say.
    let Some(id) = message.get("id").cloned().filter(|_| message.get("method").is_some()) else {
        return respond(request, 202, None);
    };
    let method = message["method"].as_str().unwrap_or_default();
    let reply = match method {
        "initialize" => {
            let version = message["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION);
            rpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "uniray", "version": app.package_info().version.to_string() },
                    "instructions": "UniRay's VPN and corporate networks (OpenVPN, Check Point) on this computer. \
                        `status` lists them; `corp_connect` and `corp_disconnect` turn one on or off by its name or id. \
                        A corporate network can be up without the VPN.",
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": tools() })),
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let arguments = message["params"]["arguments"].clone();
            match call(app, name, &arguments) {
                Ok(text) => rpc_result(id, json!({ "content": [{ "type": "text", "text": text }] })),
                Err(text) => rpc_result(id, json!({ "content": [{ "type": "text", "text": text }], "isError": true })),
            }
        }
        _ => rpc_error(id, -32601, "method not found"),
    };
    respond(request, 200, Some(reply));
}

fn is_local_origin(origin: &str) -> bool {
    let host = origin.split("://").nth(1).unwrap_or_default().split(['/', ':']).next().unwrap_or_default();
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools() -> Value {
    let network = json!({
        "type": "object",
        "properties": { "network": { "type": "string", "description": "The corporate network's name or id, as `status` lists them" } },
        "required": ["network"],
    });
    json!([
        {
            "name": "status",
            "description": "The VPN connection and every corporate network: whether it is connected now and its tunnel's state (connecting, up, down), address and error; and whether the main switch brings it up with the VPN (withVpn).",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true },
        },
        {
            "name": "corp_connect",
            "description": "Connects a corporate network now, as its button under UniRay's main switch does: with the VPN connected it joins it, otherwise it comes up alone (the rest of the traffic goes straight out). Waits up to a minute for the tunnel and says how it went.",
            "inputSchema": network,
        },
        {
            "name": "corp_disconnect",
            "description": "Disconnects a corporate network. With the VPN off and no other corporate network connected, the connection ends.",
            "inputSchema": network,
            "annotations": { "destructiveHint": false, "idempotentHint": true },
        },
    ])
}

fn call(app: &AppHandle, name: &str, arguments: &Value) -> Result<String, String> {
    match name {
        "status" => Ok(status(app).to_string()),
        "corp_connect" | "corp_disconnect" => {
            let wanted = arguments["network"].as_str().unwrap_or_default().trim().to_owned();
            let id = find(app, &wanted)?;
            let on = name == "corp_connect";
            // On the app's runtime, not this request's thread: the core and the
            // engines get SIGTERM when the thread that started them ends
            // (PR_SET_PDEATHSIG, see core::desktop), and this one ends with the
            // request.
            let (handle, network) = (app.clone(), id.clone());
            tauri::async_runtime::block_on(tauri::async_runtime::spawn(async move {
                crate::corp::switch(&handle, &network, on).await
            }))
            .map_err(|err| err.to_string())?
            .map_err(|err| err.message)?;
            if on {
                wait_up(app, &id);
            }
            Ok(status(app).to_string())
        }
        _ => Err(format!("no tool named {name}")),
    }
}

/// The network named or with id `wanted` (case does not matter for names).
fn find(app: &AppHandle, wanted: &str) -> Result<String, String> {
    let state = app.state::<App>();
    let store = state.store.lock().unwrap();
    let corps = &store.data.corps;
    corps
        .iter()
        .find(|corp| corp.id == wanted)
        .or_else(|| corps.iter().find(|corp| corp.name.eq_ignore_ascii_case(wanted)))
        .or_else(|| {
            let matching: Vec<_> = corps.iter().filter(|corp| corp.name.to_lowercase().contains(&wanted.to_lowercase())).collect();
            (matching.len() == 1).then(|| matching[0])
        })
        .map(|corp| corp.id.clone())
        .ok_or_else(|| {
            let names: Vec<_> = corps.iter().map(|corp| corp.name.as_str()).collect();
            format!("no corporate network named {wanted:?}; there are: {}", names.join(", "))
        })
}

/// Until network `id`'s tunnel is up or down for good, or the wait is over.
fn wait_up(app: &AppHandle, id: &str) {
    let started = Instant::now();
    while started.elapsed() < WAIT_UP {
        let app_state = app.state::<App>();
        let state = {
            let connection = app_state.connection.lock().unwrap();
            (connection.status, connection.corps.get(id).map(|corp| corp.state))
        };
        match state {
            (Status::Connected, Some(CorpState::Up | CorpState::Down)) | (Status::Disconnected, _) => return,
            _ => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

fn status(app: &AppHandle) -> Value {
    let state = app.state::<App>();
    let connection = state.connection.lock().unwrap().clone();
    let store = state.store.lock().unwrap();
    let server = connection
        .server_id
        .as_ref()
        .and_then(|id| store.data.servers.iter().find(|server| &server.id == id))
        .map(|server| server.name.clone());
    let corps: Vec<Value> = store
        .data
        .corps
        .iter()
        .map(|corp| {
            let tunnel = connection.corps.get(&corp.id);
            json!({
                "id": corp.id,
                "name": corp.name,
                "kind": match corp.kind { uniray_core::corp::CorpKind::OpenVpn => "OpenVPN", uniray_core::corp::CorpKind::CheckPoint => "Check Point", uniray_core::corp::CorpKind::WireGuard => "WireGuard" },
                "connected": tunnel.is_some(),
                "withVpn": corp.enabled,
                "tunnel": tunnel.map(|tunnel| json!({ "state": tunnel.state, "address": tunnel.address, "error": tunnel.error })),
            })
        })
        .collect();
    json!({
        "connection": connection.status,
        "vpn": server.map(|name| json!({ "server": name })),
        "error": connection.error.map(|error| error.message),
        "corporateNetworks": corps,
    })
}
