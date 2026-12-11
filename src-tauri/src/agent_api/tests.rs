//! End-to-end checks of the agent API server over HTTP on 127.0.0.1.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use railgraph_core::models::{Line, Project, Stations, Track, TrackDirection, Tracks};

use super::server;
use crate::file_access::SharedRoots;
use crate::project_state::tests::state_with_events;

const TOKEN: &str = "known-test-token-for-the-agent-api";
const IO_TIMEOUT: Duration = Duration::from_secs(20);
const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"railgraph-test","version":"1.0"}}}"#;
const TOOLS_LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
const SUMMARY_CALL: &str = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_project_summary","arguments":{}}}"#;
const WRITE_TOOLS: [&str; 13] = [
    "edit_line",
    "edit_schedule",
    "edit_infrastructure",
    "edit_layout",
    "edit_folders",
    "edit_views",
    "edit_settings",
    "edit_legend",
    "import",
    "manage_projects",
    "export_project",
    "restore_from_trash",
    "apply_ops",
];
const READ_TOOLS: [&str; 16] = [
    "get_project_summary",
    "list_nodes",
    "list_sections",
    "list_lines",
    "get_line",
    "list_views",
    "list_folders",
    "get_settings",
    "get_legend",
    "get_undo_history",
    "get_journeys",
    "get_conflicts",
    "get_station_crossings",
    "list_projects",
    "list_trash",
    "analyze_csv",
];

fn fixture() -> Project {
    let mut project = Project::empty();
    let single = || {
        vec![Track {
            direction: TrackDirection::Bidirectional,
        }]
    };
    let a = project.graph.add_or_get_station("Bergen".to_string());
    let b = project.graph.add_or_get_station("Arna".to_string());
    let c = project.graph.add_or_get_station("Voss".to_string());
    project.graph.add_track(a, b, single(), Some(8.0));
    project.graph.add_track(b, c, single(), Some(60.0));
    project.lines = Line::create_from_ids(&["L1".to_string()], 0);
    project
}

struct HttpResponse {
    status: u16,
    body: String,
}

fn decode_chunked(mut body: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = body.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 || rest.len() < size {
            break;
        }
        out.push_str(&rest[..size]);
        body = rest[size..].trim_start_matches("\r\n");
    }
    out
}

fn post(addr: SocketAddr, body: &str, extra_headers: &[(&str, &str)]) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_read_timeout(Some(IO_TIMEOUT)).expect("timeout");
    let mut request = format!(
        "POST {} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        server::MCP_PATH,
        body.len()
    );
    for (name, value) in extra_headers {
        write!(request, "{name}: {value}\r\n").expect("format header");
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).expect("write");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read");
    let (head, payload) = raw.split_once("\r\n\r\n").expect("http response");
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("status");
    let chunked = head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");
    let body = if chunked {
        decode_chunked(payload)
    } else {
        payload.to_string()
    };
    HttpResponse { status, body }
}

fn authorized() -> (&'static str, String) {
    ("Authorization", format!("Bearer {TOKEN}"))
}

fn json(response: &HttpResponse) -> serde_json::Value {
    assert_eq!(response.status, 200, "body: {}", response.body);
    serde_json::from_str(&response.body).expect("json body")
}

#[test]
fn server_requires_token_rejects_browsers_and_serves_read_tools() {
    let project = fixture();
    let node_count = project.graph.graph.node_count();
    let (state, _events) = state_with_events(project);
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), 0, TOKEN)).expect("start");
    let addr = handle.addr;
    assert!(addr.ip().is_loopback());
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];

    // (a) no token
    assert_eq!(post(addr, INITIALIZE, &[]).status, 401);
    // (b) wrong token
    assert_eq!(
        post(
            addr,
            INITIALIZE,
            &[("Authorization", "Bearer not-the-token")]
        )
        .status,
        401
    );
    // (c) browser Origin, even with the token
    let with_origin = [
        (auth_name, auth_value.as_str()),
        ("Origin", "https://example.com"),
    ];
    assert_eq!(post(addr, INITIALIZE, &with_origin).status, 403);

    // (d) initialize and tools/list
    let init = json(&post(addr, INITIALIZE, &auth));
    assert_eq!(init["result"]["serverInfo"]["name"], "railgraph");
    let tools = json(&post(addr, TOOLS_LIST, &auth));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for tool in READ_TOOLS.iter().chain(&WRITE_TOOLS) {
        assert!(names.contains(tool), "{tool} missing from {names:?}");
    }

    // (e) get_project_summary reports the fixture
    let summary = json(&post(addr, SUMMARY_CALL, &auth));
    let content = &summary["result"]["structuredContent"];
    assert_eq!(content["nodes"], node_count, "summary: {summary}");
    assert_eq!(content["stations"], 3);
    assert_eq!(content["sections"], 2);
    assert_eq!(content["lines"], 1);

    handle.stop();
}

/// A `tools/call` request with the client's name in `_meta`, as stateless MCP
/// clients send it.
fn tool_call(id: u64, name: &str, arguments: &serde_json::Value) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
            "_meta": {
                "io.modelcontextprotocol/clientInfo": {"name": "railgraph-test", "version": "1.0"}
            }
        }
    })
    .to_string()
}

#[test]
fn edit_line_commits_one_agent_undo_entry() {
    let project = fixture();
    let line_id = format!("line:{}", project.lines[0].id);
    let (state, _events) = state_with_events(project);
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), 0, TOKEN)).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    let rename = serde_json::json!({
        "ops": [{"op": "SetLineField", "line": line_id, "field": {"field": "name", "value": "R10"}}],
        "label": "Rename L1 to R10"
    });
    let edited = call(10, "edit_line", rename);
    assert_eq!(edited["result"]["isError"], false, "edit: {edited}");
    assert_eq!(edited["result"]["structuredContent"]["rev"], 1);

    let line = call(11, "get_line", serde_json::json!({"line": line_id}));
    assert_eq!(
        line["result"]["structuredContent"]["name"], "R10",
        "line: {line}"
    );

    let history = call(12, "get_undo_history", serde_json::json!({}));
    let undo = history["result"]["structuredContent"]["undo"]
        .as_array()
        .expect("undo entries")
        .clone();
    assert_eq!(undo.len(), 1, "history: {history}");
    assert_eq!(undo[0]["label"], "agent: Rename L1 to R10");
    assert_eq!(undo[0]["source"], "agent:railgraph-test");

    // An error the agent can act on comes back as a tool error and changes nothing.
    let unknown = serde_json::json!({
        "ops": [{"op": "DeleteLine", "line": format!("line:{}", uuid::Uuid::nil())}]
    });
    let failed = call(13, "edit_line", unknown);
    assert_eq!(failed["result"]["isError"], true, "failed: {failed}");
    let history = call(14, "get_undo_history", serde_json::json!({}));
    assert_eq!(
        history["result"]["structuredContent"]["undo"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    handle.stop();
}

#[test]
fn edit_infrastructure_round_trips_and_stale_ids_fail() {
    let project = fixture();
    let (state, _events) = state_with_events(project);
    let arna = state.read(|view| {
        let index = view.project.graph.get_station_index("Arna").expect("arna");
        view.generations.node_id(index).to_string()
    });
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), 0, TOKEN)).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    let rename = serde_json::json!({
        "ops": [{"op": "EditStation", "node": arna, "field": {"field": "name", "value": "Arna stasjon"}}],
        "label": "Rename Arna"
    });
    let edited = call(20, "edit_infrastructure", rename);
    assert_eq!(edited["result"]["isError"], false, "edit: {edited}");
    assert_eq!(edited["result"]["structuredContent"]["touched"][0], arna);

    let nodes = call(
        21,
        "list_nodes",
        serde_json::json!({"name": "Arna stasjon"}),
    );
    let listed = nodes["result"]["structuredContent"].to_string();
    assert!(
        listed.contains(&arna),
        "the renamed station keeps its id: {nodes}"
    );

    let delete = serde_json::json!({"ops": [{"op": "DeleteStation", "node": arna}]});
    let deleted = call(22, "edit_infrastructure", delete.clone());
    assert_eq!(deleted["result"]["isError"], false, "delete: {deleted}");
    let again = call(23, "edit_infrastructure", delete);
    assert_eq!(again["result"]["isError"], true, "stale: {again}");

    let layout = serde_json::json!({"ops": [{"op": "AutoLayout", "scope": "all"}]});
    let laid_out = call(24, "edit_layout", layout);
    assert_eq!(laid_out["result"]["isError"], false, "layout: {laid_out}");

    let history = call(25, "get_undo_history", serde_json::json!({}));
    let labels: Vec<String> = history["result"]["structuredContent"]["undo"]
        .as_array()
        .expect("undo entries")
        .iter()
        .filter_map(|entry| entry["label"].as_str().map(str::to_string))
        .collect();
    assert_eq!(labels.len(), 3, "history: {history}");
    assert!(labels.iter().any(|label| label == "agent: Rename Arna"));

    handle.stop();
}

#[test]
fn edit_folders_round_trips_and_file_tools_need_a_root() {
    let project = fixture();
    let line_id = format!("line:{}", project.lines[0].id);
    let (state, _events) = state_with_events(project);
    let roots = SharedRoots::default();
    let handle = tauri::async_runtime::block_on(server::start(state, roots.clone(), 0, TOKEN))
        .expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    let create = serde_json::json!({
        "ops": [{"op": "CreateFolder", "name": "Vossebanen", "color": "#cc3300", "parent": null}],
        "label": "Add Vossebanen folder"
    });
    let created = call(30, "edit_folders", create);
    assert_eq!(created["result"]["isError"], false, "create: {created}");
    let folder_id = created["result"]["structuredContent"]["created"][0]
        .as_str()
        .expect("folder id")
        .to_string();
    assert!(folder_id.starts_with("folder:"), "{folder_id}");

    let move_line = serde_json::json!({
        "ops": [{"op": "MoveItem", "item": line_id, "into": folder_id}]
    });
    let moved = call(31, "edit_folders", move_line);
    assert_eq!(moved["result"]["isError"], false, "move: {moved}");
    let lines = call(32, "list_lines", serde_json::json!({}));
    assert_eq!(
        lines["result"]["structuredContent"]["lines"][0]["folder"], folder_id,
        "lines: {lines}"
    );
    let folders = call(33, "list_folders", serde_json::json!({}));
    assert_eq!(
        folders["result"]["structuredContent"]["folders"][0]["name"], "Vossebanen",
        "folders: {folders}"
    );

    let settings = serde_json::json!({"ops": [{"op": "SetStationMargin", "seconds": 90}]});
    let set = call(34, "edit_settings", settings);
    assert_eq!(set["result"]["isError"], false, "settings: {set}");

    // No file folders listed: file tools are refused.
    let csv = std::env::temp_dir().join(format!("railgraph-{}.csv", uuid::Uuid::new_v4()));
    std::fs::write(&csv, "Station,R10\nBergen,0:00:00\nArna,0:10:00\n").expect("csv");
    let analyze = serde_json::json!({"path": csv.to_string_lossy()});
    let refused = call(35, "analyze_csv", analyze.clone());
    assert_eq!(refused["result"]["isError"], true, "refused: {refused}");
    roots.set(vec![std::env::temp_dir()]);
    let analyzed = call(36, "analyze_csv", analyze);
    assert_eq!(analyzed["result"]["isError"], false, "analyzed: {analyzed}");
    assert_eq!(
        analyzed["result"]["structuredContent"]["columns"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    std::fs::remove_file(&csv).ok();

    let history = call(37, "get_undo_history", serde_json::json!({}));
    let undo = history["result"]["structuredContent"]["undo"]
        .as_array()
        .expect("undo entries")
        .clone();
    assert_eq!(undo.len(), 3, "history: {history}");
    assert_eq!(undo[2]["label"], "agent: Add Vossebanen folder");

    handle.stop();
}
