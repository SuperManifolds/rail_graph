//! End-to-end checks of the agent API server over HTTP on 127.0.0.1.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use railgraph_core::models::{Line, Project, RouteSegment, Stations, Track, TrackDirection, Tracks};

use std::sync::Arc;

use railgraph_core::ui_actions::ActivityKind;

use super::presence::{tests::FakeHost, Presence};
use super::read_tools::tests::crowded_single_track;
use super::server;
use crate::file_access::SharedRoots;
use crate::project_state::tests::{bergensbanen, rev, state_with_events, state_with_library};

const TOKEN: &str = "known-test-token-for-the-agent-api";
const IO_TIMEOUT: Duration = Duration::from_secs(20);
const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"railgraph-test","version":"1.0"}}}"#;
const TOOLS_LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
const SUMMARY_CALL: &str = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_project_summary","arguments":{}}}"#;
const WRITE_TOOLS: [&str; 15] = [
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
    "undo",
    "redo",
];
const UI_TOOLS: [&str; 3] = ["get_ui_state", "ui_action", "agent_status"];
const READ_TOOLS: [&str; 19] = [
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
    "list_station_sections",
    "list_projects",
    "list_trash",
    "analyze_csv",
    "solve_timetable",
    "export_nimby_timetable",
];

/// Stop a test server and wait for its listener to close.
fn stop(handle: server::ServerHandle) {
    tauri::async_runtime::block_on(handle.stop_and_wait());
}

/// Presence over a fake app with one focused main window, `main`.
fn presence() -> (Arc<FakeHost>, Arc<Presence>) {
    let host = FakeHost::with_windows(&[("main", true)]);
    let presence = host.presence();
    (host, presence)
}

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

/// The token test servers require.
fn token() -> super::auth::SharedToken {
    let token = super::auth::SharedToken::default();
    token.set(TOKEN);
    token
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
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), presence().1, 0, token())).expect("start");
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
    for tool in READ_TOOLS.iter().chain(&WRITE_TOOLS).chain(&UI_TOOLS) {
        assert!(names.contains(tool), "{tool} missing from {names:?}");
    }

    // (e) get_project_summary reports the fixture
    let summary = json(&post(addr, SUMMARY_CALL, &auth));
    let content = &summary["result"]["structuredContent"];
    assert_eq!(content["nodes"], node_count, "summary: {summary}");
    assert_eq!(content["stations"], 3);
    assert_eq!(content["sections"], 2);
    assert_eq!(content["lines"], 1);

    stop(handle);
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

/// Every read of project data, with its arguments.
fn project_reads(line_id: &str) -> Vec<(&'static str, serde_json::Value)> {
    let none = serde_json::json!({});
    vec![
        ("get_project_summary", none.clone()),
        ("list_nodes", none.clone()),
        ("list_sections", none.clone()),
        ("list_station_sections", none.clone()),
        ("list_lines", none.clone()),
        ("get_line", serde_json::json!({"line": line_id})),
        ("list_views", none.clone()),
        ("list_folders", none.clone()),
        ("get_settings", none.clone()),
        ("get_legend", none.clone()),
        ("get_undo_history", none.clone()),
        ("get_journeys", none.clone()),
        ("get_conflicts", none.clone()),
        ("get_conflicts", serde_json::json!({"group": true})),
        ("get_station_crossings", none.clone()),
        ("export_nimby_timetable", none),
    ]
}

#[test]
fn every_project_read_returns_the_rev_it_read() {
    let project = fixture();
    let line_id = format!("line:{}", project.lines[0].id);
    let (state, _events) = state_with_events(project);
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), presence().1, 0, token())).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: &serde_json::Value| json(&post(handle.addr, &tool_call(id, name, arguments), &auth));
    let reads = project_reads(&line_id);
    let revs_read = |first_id: u64| -> Vec<(&str, serde_json::Value)> {
        reads
            .iter()
            .zip(first_id..)
            .map(|((name, arguments), id)| {
                let response = call(id, name, arguments);
                assert_eq!(response["result"]["isError"], false, "{name}: {response}");
                (*name, response["result"]["structuredContent"]["rev"].clone())
            })
            .collect()
    };
    for (name, read) in revs_read(100) {
        assert_eq!(read, rev(0), "{name}");
    }
    let margin = serde_json::json!({"ops": [{"group": "settings", "op": "SetStationMargin", "seconds": 45}], "label": "Margin", "expected_rev": rev(0)});
    let applied = call(120, "apply_ops", &margin);
    assert_eq!(applied["result"]["isError"], false, "apply: {applied}");
    for (name, read) in revs_read(130) {
        assert_eq!(read, rev(1), "{name}");
    }

    stop(handle);
}

#[test]
fn edit_line_commits_one_agent_undo_entry() {
    let project = fixture();
    let line_id = format!("line:{}", project.lines[0].id);
    let (state, _events) = state_with_events(project);
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), presence().1, 0, token())).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    let rename = |expected_rev: Option<u64>| {
        let mut call = serde_json::json!({
            "ops": [{"op": "SetLineField", "line": line_id, "field": {"field": "name", "value": "R10"}}],
            "label": "Rename L1 to R10"
        });
        if let Some(expected_rev) = expected_rev {
            call["expected_rev"] = expected_rev.into();
        }
        call
    };
    let unguarded = call(9, "edit_line", rename(None));
    assert_eq!(unguarded["result"]["isError"], true, "a write without expected_rev: {unguarded}");
    let message = unguarded["result"]["content"][0]["text"].as_str().unwrap_or_default();
    assert!(message.contains("expected_rev is required"), "{message}");
    let unchanged = call(8, "get_line", serde_json::json!({"line": line_id}));
    assert_eq!(unchanged["result"]["structuredContent"]["name"], "L1", "nothing changed");
    assert_eq!(unchanged["result"]["structuredContent"]["rev"], rev(0));

    let edited = call(10, "edit_line", rename(Some(rev(0))));
    assert_eq!(edited["result"]["isError"], false, "edit: {edited}");
    assert_eq!(edited["result"]["structuredContent"]["rev"], rev(1));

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
        "ops": [{"op": "DeleteLine", "line": format!("line:{}", uuid::Uuid::nil())}],
        "expected_rev": rev(1)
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

    stop(handle);
}

#[test]
fn edit_infrastructure_round_trips_and_stale_ids_fail() {
    let project = fixture();
    let (state, _events) = state_with_events(project);
    let arna = state.read(|view| {
        let index = view.project.graph.get_station_index("Arna").expect("arna");
        view.generations.node_id(index).to_string()
    });
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), presence().1, 0, token())).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    let rename = serde_json::json!({
        "ops": [{"op": "EditStation", "node": arna, "field": {"field": "name", "value": "Arna stasjon"}}],
        "label": "Rename Arna",
        "expected_rev": rev(0)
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

    let delete = |expected_rev: u64| serde_json::json!({"ops": [{"op": "DeleteStation", "node": arna}], "expected_rev": expected_rev});
    let deleted = call(22, "edit_infrastructure", delete(rev(1)));
    assert_eq!(deleted["result"]["isError"], false, "delete: {deleted}");
    let again = call(23, "edit_infrastructure", delete(rev(2)));
    assert_eq!(again["result"]["isError"], true, "stale: {again}");

    let layout = serde_json::json!({"ops": [{"op": "AutoLayout", "scope": "all"}], "expected_rev": rev(2)});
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

    stop(handle);
}

#[test]
fn edit_folders_round_trips_and_file_tools_need_a_root() {
    let project = fixture();
    let line_id = format!("line:{}", project.lines[0].id);
    let (state, _events) = state_with_events(project);
    let roots = SharedRoots::default();
    let handle = tauri::async_runtime::block_on(server::start(state, roots.clone(), presence().1, 0, token()))
        .expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    let create = serde_json::json!({
        "ops": [{"op": "CreateFolder", "name": "Vossebanen", "color": "#cc3300", "parent": null}],
        "label": "Add Vossebanen folder",
        "expected_rev": rev(0)
    });
    let created = call(30, "edit_folders", create);
    assert_eq!(created["result"]["isError"], false, "create: {created}");
    let folder_id = created["result"]["structuredContent"]["created"][0]
        .as_str()
        .expect("folder id")
        .to_string();
    assert!(folder_id.starts_with("folder:"), "{folder_id}");

    let move_line = serde_json::json!({
        "ops": [{"op": "MoveItem", "item": line_id, "into": folder_id}],
        "expected_rev": rev(1)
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

    let settings = serde_json::json!({"ops": [{"op": "SetStationMargin", "seconds": 90}], "expected_rev": rev(2)});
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

    stop(handle);
}

#[test]
fn ui_tools_reach_windows_and_feed_the_activity_log() {
    let project = fixture();
    let line_id = format!("line:{}", project.lines[0].id);
    let (state, _events) = state_with_events(project);
    let (host, presence) = presence();
    let handle = tauri::async_runtime::block_on(server::start(
        state,
        SharedRoots::default(),
        Arc::clone(&presence),
        0,
        token(),
    ))
    .expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    // A window that does not exist is an error the agent can read.
    let missing = call(
        40,
        "ui_action",
        serde_json::json!({"window": "main-404", "action": {"action": "ResetView"}}),
    );
    assert_eq!(missing["result"]["isError"], true, "missing: {missing}");
    assert!(host.sent.lock().expect("sent").is_empty());

    // Without a window, the action goes to the focused main window.
    let open = call(
        41,
        "ui_action",
        serde_json::json!({"action": {"action": "OpenLineEditor", "line": line_id, "tab": "schedule"}}),
    );
    assert_eq!(open["result"]["isError"], false, "open: {open}");
    assert_eq!(open["result"]["structuredContent"]["window"], "main");
    let sent = host.sent.lock().expect("sent").clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].action.name(), "OpenLineEditor");

    // The window's error, or no answer, comes back to the agent.
    *host.action_answer.lock().expect("answer") = Some(Err("the conflict list is empty".to_string()));
    let failed = call(141, "ui_action", serde_json::json!({"action": {"action": "OpenConflictList"}}));
    assert_eq!(failed["result"]["isError"], true, "failed: {failed}");
    assert!(failed["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("the conflict list is empty"));
    *host.action_answer.lock().expect("answer") = Some(Ok(()));

    // Bad arguments are refused before anything reaches a window.
    let bad = call(
        42,
        "ui_action",
        serde_json::json!({"action": {"action": "OpenNodeEditor", "node": line_id}}),
    );
    assert_eq!(bad["result"]["isError"], true, "bad: {bad}");

    let status = call(
        43,
        "agent_status",
        serde_json::json!({"message": "Checking crossings at Arna", "focus": "node:1@0"}),
    );
    assert_eq!(status["result"]["isError"], false, "status: {status}");

    presence.report(
        "main",
        railgraph_core::ui_actions::UiState {
            focused: true,
            sidebar_visible: true,
            ..Default::default()
        },
    );
    let ui_state = call(44, "get_ui_state", serde_json::json!({}));
    let content = &ui_state["result"]["structuredContent"];
    assert_eq!(content["window"], "main", "ui state: {ui_state}");
    assert_eq!(content["state"]["sidebar_visible"], true);
    assert_eq!(content["windows"][0]["reported"], true);

    // Undo with nothing to undo reports no step.
    let undo = call(45, "undo", serde_json::json!({"expected_rev": rev(0)}));
    assert_eq!(undo["result"]["isError"], false, "undo: {undo}");
    assert!(undo["result"]["structuredContent"]["step"].is_null());

    let paged = call(46, "list_nodes", serde_json::json!({"limit": 2}));
    let page = &paged["result"]["structuredContent"];
    assert_eq!(page["total"], 3, "nodes: {paged}");
    assert_eq!(page["items"].as_array().map(Vec::len), Some(2));
    assert_eq!(page["rev"], rev(0), "a read returns its rev");
    let cursor = page["next_cursor"].as_str().expect("cursor").to_string();
    assert!(cursor.starts_with("list_nodes:"), "the cursor names its tool: {cursor}");
    assert!(cursor.ends_with(&format!(":{}:2", rev(0))), "the cursor holds the rev and offset: {cursor}");
    let elsewhere = call(146, "list_sections", serde_json::json!({"limit": 2, "cursor": cursor}));
    assert_eq!(elsewhere["result"]["isError"], true, "a list_nodes cursor on list_sections: {elsewhere}");
    assert!(elsewhere["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("belongs to list_nodes"));
    let filtered = call(147, "list_nodes", serde_json::json!({"limit": 2, "kind": "station", "cursor": cursor}));
    assert_eq!(filtered["result"]["isError"], true, "the cursor with other filters: {filtered}");
    assert!(filtered["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("other filters"));
    let sections = call(47, "list_sections", serde_json::json!({"limit": 5}));
    assert_eq!(sections["result"]["structuredContent"]["total"], 2, "sections: {sections}");
    assert!(sections["result"]["structuredContent"]["next_cursor"].is_null());
    let chains = call(48, "list_station_sections", serde_json::json!({"limit": 1}));
    let chains = &chains["result"]["structuredContent"];
    assert_eq!(chains["total"], 2, "Bergen - Arna and Arna - Voss: {chains}");
    assert_eq!((chains["items"][0]["from_name"].clone(), chains["items"][0]["to_name"].clone()), ("Bergen".into(), "Arna".into()));
    assert_eq!(chains["items"][0]["distance_km"], 8.0);
    let rename = serde_json::json!({"group": "settings", "op": "SetStationMargin", "seconds": 45});
    let renamed = call(49, "apply_ops", serde_json::json!({"ops": [rename], "label": "Margin", "expected_rev": rev(0)}));
    assert_eq!(renamed["result"]["isError"], false, "apply: {renamed}");
    let old_cursor = call(50, "list_nodes", serde_json::json!({"limit": 2, "cursor": cursor}));
    assert_eq!(old_cursor["result"]["isError"], true, "a cursor from before a change: {old_cursor}");
    assert!(old_cursor["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("start again"));

    let kinds: Vec<ActivityKind> = presence.activity().iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [ActivityKind::UiAction, ActivityKind::Status, ActivityKind::Commit]);
    assert_eq!(presence.activity()[1].source, "agent:railgraph-test");

    stop(handle);
}

#[test]
fn agent_commits_and_project_file_ops_show_in_the_activity_log() {
    let project = fixture();
    let line_id = format!("line:{}", project.lines[0].id);
    let open_id = project.metadata.id.clone();
    let (state, _events, _library) = state_with_library(project);
    let (host, presence) = presence();
    let handle = tauri::async_runtime::block_on(server::start(
        state,
        SharedRoots::default(),
        Arc::clone(&presence),
        0,
        token(),
    ))
    .expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };

    let rename = serde_json::json!({
        "ops": [{"op": "SetLineField", "line": line_id, "field": {"field": "name", "value": "R10"}}],
        "label": "Rename L1 to R10",
        "expected_rev": rev(0)
    });
    let edited = call(50, "edit_line", rename);
    assert_eq!(edited["result"]["isError"], false, "edit: {edited}");
    let log = presence.activity();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].kind, ActivityKind::Commit);
    assert_eq!(log[0].message, "Rename L1 to R10");
    assert_eq!(log[0].touched, vec![line_id.clone()]);
    assert_eq!(host.broadcast.lock().expect("broadcast").len(), 1);

    let unguarded = call(54, "undo", serde_json::json!({}));
    assert_eq!(unguarded["result"]["isError"], true, "undo without expected_rev: {unguarded}");
    let old_rev_undo = call(55, "undo", serde_json::json!({"expected_rev": rev(0)}));
    assert_eq!(old_rev_undo["result"]["isError"], true, "undo at an old rev: {old_rev_undo}");
    assert_eq!(presence.activity().len(), 1, "nothing undone");
    let undone = call(51, "undo", serde_json::json!({"expected_rev": rev(1)}));
    assert_eq!(
        undone["result"]["structuredContent"]["step"], "agent: Rename L1 to R10",
        "undo: {undone}"
    );
    assert_eq!(presence.activity().len(), 2);

    // File-level project ops emit no project change, so the log records them.
    let duplicate = serde_json::json!({"op": {"op": "Duplicate", "id": open_id, "name": "Vossebanen copy"}});
    let copied = call(52, "manage_projects", duplicate);
    assert_eq!(copied["result"]["isError"], false, "duplicate: {copied}");
    let copy = copied["result"]["structuredContent"]["created"][0]
        .as_str()
        .expect("copy id")
        .to_string();
    let copy_id = copy.trim_start_matches("project:").to_string();
    let delete = serde_json::json!({"op": {"op": "DeleteProject", "id": copy_id}});
    let deleted = call(53, "manage_projects", delete);
    assert_eq!(deleted["result"]["isError"], false, "delete: {deleted}");
    let last = presence.activity().last().cloned().expect("entry");
    assert_eq!(last.kind, ActivityKind::ProjectFile);
    assert_eq!(last.message, "ProjectOp::DeleteProject");
    assert_eq!(last.touched, vec![copy]);

    stop(handle);
}

#[test]
fn import_tool_reads_a_sidecar_only_inside_the_file_roots() {
    let export = include_str!("../../../core/tests/fixtures/nimby_bergensbanen_export.json");
    let sidecar = include_str!("../../../core/tests/fixtures/nimby_bergensbanen_sidecar.json");
    let base = std::env::temp_dir().join(format!("railgraph-sidecar-{}", uuid::Uuid::new_v4()));
    let (inside, outside) = (base.join("inside"), base.join("outside"));
    for dir in [&inside, &outside] {
        std::fs::create_dir_all(dir).expect("dir");
    }
    std::fs::write(inside.join("export.json"), export).expect("export");
    std::fs::write(inside.join("sidecar.json"), sidecar).expect("sidecar");
    std::fs::write(outside.join("sidecar.json"), sidecar).expect("sidecar");
    let path = |dir: &std::path::Path, name: &str| dir.join(name).to_string_lossy().into_owned();

    let (state, _events) = state_with_events(Project::empty());
    let roots = SharedRoots::default();
    roots.set(vec![inside.clone()]);
    let handle = tauri::async_runtime::block_on(server::start(state, roots, presence().1, 0, token()))
        .expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, "import", &arguments), &auth))
    };
    let import = |sidecar_path: String| {
        serde_json::json!({"op": {
            "op": "ImportNimby",
            "path": path(&inside, "export.json"),
            "sidecar_path": sidecar_path
        }, "expected_rev": rev(0)})
    };

    let refused = call(60, import(path(&outside, "sidecar.json")));
    assert_eq!(refused["result"]["isError"], true, "sidecar outside the roots: {refused}");

    let imported = call(61, import(path(&inside, "sidecar.json")));
    assert_eq!(imported["result"]["isError"], false, "import: {imported}");
    let warnings = imported["result"]["structuredContent"]["warnings"]
        .as_array()
        .expect("warnings")
        .len();
    assert_eq!(warnings, 5, "import: {imported}");

    let apply = serde_json::json!({"op": {"op": "ApplySidecar", "path": path(&inside, "sidecar.json")}, "expected_rev": rev(1)});
    let applied = call(62, apply);
    assert_eq!(applied["result"]["isError"], false, "apply: {applied}");
    let outside_apply = serde_json::json!({"op": {"op": "ApplySidecar", "path": path(&outside, "sidecar.json")}, "expected_rev": rev(2)});
    let refused = call(63, outside_apply);
    assert_eq!(refused["result"]["isError"], true, "apply outside the roots: {refused}");

    stop(handle);
    std::fs::remove_dir_all(&base).ok();
}

#[test]
fn get_conflicts_groups_and_caps_over_http() {
    let (state, _events) = state_with_events(crowded_single_track(1));
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), presence().1, 0, token())).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, "get_conflicts", &arguments), &auth))
    };

    let grouped = call(
        40,
        serde_json::json!({"day": "monday", "from": "06:00", "to": "06:59:59", "group": true, "cap": 2}),
    );
    assert_eq!(grouped["result"]["isError"], false, "grouped: {grouped}");
    let content = &grouped["result"]["structuredContent"];
    assert_eq!(content["listed"], 2, "grouped: {content}");
    assert!(content["total"].as_u64().is_some_and(|n| n > 2), "every group counts: {content}");
    assert_eq!(content["truncated"], true);
    assert!(content["conflicts"].as_u64().is_some_and(|n| n > 2));
    let items = content["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    for item in items {
        assert!(item["count"].as_u64().is_some_and(|n| n >= 1), "item: {item}");
        assert!(item["first_time"].is_string());
        assert!(item.get("period").is_some());
        assert!(item["line1"].as_str().is_some_and(|l| l.starts_with("line:")));
        assert!(item["line2"].as_str().is_some_and(|l| l.starts_with("line:")));
        assert!(item["direction1"].is_string() && item["direction2"].is_string());
        assert!(item["overlap_s"].is_i64());
    }

    let capped = call(41, serde_json::json!({"day": "monday", "cap": 50}));
    let content = &capped["result"]["structuredContent"];
    assert_eq!(content["listed"], 50, "capped: {content}");
    assert!(content["total"].as_u64().is_some_and(|n| n > 50), "every conflict counts: {content}");
    assert_eq!(content["truncated"], true);
    assert!(content.get("conflicts").is_none());
    assert!(content["items"][0]["line1"].is_string());

    let refused = call(42, serde_json::json!({"cap": 0}));
    assert_eq!(refused["result"]["isError"], true, "refused: {refused}");

    stop(handle);
}

/// Two hourly lines Bergen - Arna - Voss on single track, both leaving each
/// end at 06:00, forward trains on platform 1 and return trains on 2.
fn clashing_single_track_lines() -> Project {
    let mut project = Project::empty();
    let single = || {
        vec![Track {
            direction: TrackDirection::Bidirectional,
        }]
    };
    let graph = &mut project.graph;
    let (a, b, c) = (
        graph.add_or_get_station("Bergen".to_string()),
        graph.add_or_get_station("Arna".to_string()),
        graph.add_or_get_station("Voss".to_string()),
    );
    let ab = graph.add_track(a, b, single(), Some(8.0));
    let bc = graph.add_track(b, c, single(), Some(60.0));
    let segment = |edge: petgraph::stable_graph::EdgeIndex, platform: usize, wait_s: i64| RouteSegment {
        edge_index: edge.index(),
        track_index: 0,
        origin_platform: platform,
        destination_platform: platform,
        duration: Some(chrono::Duration::minutes(5)),
        wait_time: chrono::Duration::seconds(wait_s),
        external_stop_idx: None,
        alternative_platforms: railgraph_core::models::AlternativePlatforms::default(),
    };
    project.lines = Line::create_from_ids(&["R10".to_string(), "R11".to_string()], 0)
        .into_iter()
        .map(|mut line| {
            line.sync_routes = false;
            line.forward_route = vec![segment(ab, 0, 60), segment(bc, 0, 30)];
            line.return_route = vec![segment(bc, 1, 60), segment(ab, 1, 30)];
            let day = line.first_departure.date();
            line.first_departure = day.and_hms_opt(6, 0, 0).expect("time");
            line.return_first_departure = line.first_departure;
            line.last_departure = day.and_hms_opt(20, 0, 0).expect("time");
            line.return_last_departure = line.last_departure;
            line
        })
        .collect();
    project
}

#[test]
fn solve_timetable_proposes_ops_that_apply_ops_takes() {
    let project = clashing_single_track_lines();
    let line_ids: Vec<String> = project.lines.iter().map(|l| format!("line:{}", l.id)).collect();
    let (state, _events) = state_with_events(project);
    let handle = tauri::async_runtime::block_on(server::start(Arc::clone(&state), SharedRoots::default(), presence().1, 0, token())).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };
    let running = state.try_begin_solve().expect("no solve runs yet");
    let busy = call(69, "solve_timetable", serde_json::json!({"line_ids": line_ids, "time_limit_s": 20}));
    assert_eq!(busy["result"]["isError"], true, "a second solve: {busy}");
    assert!(busy["result"]["content"][0]["text"].as_str().unwrap_or_default().starts_with("busy"));
    drop(running);
    let conflicts = |id| {
        let found = call(id, "get_conflicts", serde_json::json!({"line_ids": line_ids, "cap": 1000}));
        found["result"]["structuredContent"]["total"].as_u64().expect("total")
    };
    assert!(conflicts(70) > 0);

    let solved = call(71, "solve_timetable", serde_json::json!({"line_ids": line_ids, "time_limit_s": 20}));
    assert_eq!(solved["result"]["isError"], false, "solve: {solved}");
    let content = &solved["result"]["structuredContent"];
    assert_eq!(content["status"], "optimal", "solve: {content}");
    assert_eq!(content["unresolved"].as_array().map(Vec::len), Some(0));
    assert_eq!(content["fleet"].as_array().map(Vec::len), Some(2));
    let ops = content["ops"].as_array().expect("ops").clone();
    assert!(!ops.is_empty());
    for op in &ops {
        assert_eq!(op["group"], "line", "op: {op}");
        assert!(["ShiftLine", "SetWaitTime", "SetSegmentDuration"].contains(&op["op"].as_str().unwrap_or_default()), "op: {op}");
    }
    let history = call(72, "get_undo_history", serde_json::json!({}));
    assert_eq!(history["result"]["structuredContent"]["undo"].as_array().map(Vec::len), Some(0), "solving applies nothing");

    assert_eq!(content["unchanged"], false);
    let solved_at = content["rev"].as_u64().expect("the rev it solved at");
    let apply = serde_json::json!({"ops": ops, "label": "Solved timetable", "expected_rev": solved_at});
    let applied = call(73, "apply_ops", apply.clone());
    assert_eq!(applied["result"]["isError"], false, "apply: {applied}");
    assert_eq!(conflicts(74), 0);
    let twice = call(76, "apply_ops", apply);
    assert_eq!(twice["result"]["isError"], true, "the same proposal again: {twice}");
    assert!(twice["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("not the expected rev"));

    let again = call(77, "solve_timetable", serde_json::json!({"line_ids": line_ids, "time_limit_s": 20}));
    let again = &again["result"]["structuredContent"];
    assert_eq!((again["unchanged"].clone(), again["ops"].as_array().map(Vec::len)), (true.into(), Some(0)), "solve: {again}");
    assert!(again["note"].as_str().is_some_and(|note| note.contains("nothing to apply")), "solve: {again}");

    let unknown = call(75, "solve_timetable", serde_json::json!({"line_ids": ["line:00000000-0000-0000-0000-000000000000"]}));
    assert_eq!(unknown["result"]["isError"], true, "unknown line: {unknown}");

    stop(handle);
}

#[test]
fn a_second_solve_while_one_runs_is_busy_and_the_first_finishes() {
    let project = clashing_single_track_lines();
    let line_ids: Vec<String> = project.lines.iter().map(|l| format!("line:{}", l.id)).collect();
    let (state, _events) = state_with_events(project);
    let handle = tauri::async_runtime::block_on(server::start(Arc::clone(&state), SharedRoots::default(), presence().1, 0, token())).expect("start");
    let addr = handle.addr;
    let solve = serde_json::json!({"line_ids": line_ids, "time_limit_s": 20});
    let send = move |id: u64, arguments: &serde_json::Value| {
        let (auth_name, auth_value) = authorized();
        json(&post(addr, &tool_call(id, "solve_timetable", arguments), &[(auth_name, auth_value.as_str())]))
    };

    // Hold the project lock so the first solve stops right after it takes
    // the solve slot, where it reads the project.
    let (holding, held) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = {
        let state = Arc::clone(&state);
        std::thread::spawn(move || {
            state.read(|_| {
                holding.send(()).expect("holding");
                released.recv_timeout(IO_TIMEOUT).expect("released");
            });
        })
    };
    held.recv_timeout(IO_TIMEOUT).expect("lock held");
    let first = {
        let solve = solve.clone();
        std::thread::spawn(move || send(90, &solve))
    };
    let deadline = std::time::Instant::now() + IO_TIMEOUT;
    while !state.is_solving() {
        assert!(std::time::Instant::now() < deadline, "the first solve never started");
        std::thread::sleep(Duration::from_millis(10));
    }

    let second = send(91, &solve);
    assert_eq!(second["result"]["isError"], true, "the second solve: {second}");
    assert!(second["result"]["content"][0]["text"].as_str().unwrap_or_default().starts_with("busy"));

    release.send(()).expect("release");
    holder.join().expect("holder");
    let first = first.join().expect("first solve");
    assert_eq!(first["result"]["isError"], false, "the first solve: {first}");
    assert_eq!(first["result"]["structuredContent"]["status"], "optimal");
    assert!(!state.is_solving(), "the slot is free again");

    stop(handle);
}

#[test]
fn export_nimby_timetable_returns_changes_since_the_import_or_a_rev() {
    let mut project = bergensbanen();
    let r40 = project
        .lines
        .iter()
        .find(|line| line.external_id.as_deref() == Some("0x10"))
        .map(|line| format!("line:{}", line.id))
        .expect("R40");
    let mut own = Line::create_from_ids(&["Airport express".to_string()], 0).remove(0);
    own.name = "Airport express".to_string();
    project.lines.push(own);
    let (state, _events) = state_with_events(project);
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), presence().1, 0, token())).expect("start");
    let (auth_name, auth_value) = authorized();
    let auth = [(auth_name, auth_value.as_str())];
    let call = |id, name, arguments: serde_json::Value| {
        json(&post(handle.addr, &tool_call(id, name, &arguments), &auth))
    };
    let export = |id, arguments: serde_json::Value| {
        let response = call(id, "export_nimby_timetable", arguments);
        assert_eq!(response["result"]["isError"], false, "export: {response}");
        response["result"]["structuredContent"].clone()
    };
    let changed = |content: &serde_json::Value| -> Vec<String> {
        content["lines"]
            .as_object()
            .expect("lines")
            .iter()
            .filter(|(_, line)| line["changed"] == true)
            .map(|(id, _)| id.clone())
            .collect()
    };

    let imported = export(80, serde_json::json!({}));
    assert_eq!(imported["rev"], rev(0));
    assert_eq!(imported["total"], 2);
    let lines = imported["lines"].as_object().expect("lines");
    assert_eq!(lines.keys().collect::<Vec<_>>(), ["0x10", "0x11"], "keyed by NIMBY line id");
    let r40_export = &lines["0x10"];
    assert_eq!(r40_export["line"], r40.as_str());
    assert_eq!(r40_export["changed"], false);
    assert_eq!(r40_export["template"].as_array().map(Vec::len), Some(11));
    assert_eq!(r40_export["template"][5], serde_json::json!([5400, 6000]));
    assert_eq!(r40_export["runs"]["0x6000000010001"]["0x1dc1e0d"], serde_json::json!([[0, 21660]]));
    assert_eq!(imported["not_exportable"][0]["name"], "Airport express");
    assert!(imported["not_exportable"][0]["reason"].as_str().unwrap_or_default().starts_with("created in Rail Graph"));

    let shift = serde_json::json!({"group": "line", "op": "ShiftLine", "line": r40, "direction": null, "delta_s": 240});
    let applied = call(81, "apply_ops", serde_json::json!({"ops": [shift], "label": "Shift R40", "expected_rev": rev(0)}));
    assert_eq!(applied["result"]["isError"], false, "apply: {applied}");
    let shifted_rev = applied["result"]["structuredContent"]["rev"].as_u64().expect("rev");

    let against_import = export(82, serde_json::json!({"changed_only": true}));
    assert_eq!(changed(&against_import), ["0x10"]);
    assert_eq!(against_import["total"], 1);
    let shifted = &against_import["lines"]["0x10"];
    assert_eq!((shifted["template_changed"].clone(), shifted["departures_changed"].clone()), (false.into(), true.into()));
    assert_eq!(shifted["runs"]["0x6000000010001"]["0x1dc1e0d"], serde_json::json!([[0, 21900]]));
    assert_eq!(changed(&export(83, serde_json::json!({"since_rev": rev(0)}))), ["0x10"]);

    let since_shift = export(84, serde_json::json!({"since_rev": shifted_rev, "changed_only": true}));
    assert_eq!(since_shift["total"], 0);
    assert_eq!(since_shift["rev"], shifted_rev);

    let ahead = call(85, "export_nimby_timetable", serde_json::json!({"since_rev": shifted_rev + 1}));
    assert_eq!(ahead["result"]["isError"], true, "since_rev ahead: {ahead}");

    let first_page = export(86, serde_json::json!({"limit": 1}));
    assert_eq!(first_page["lines"].as_object().map(serde_json::Map::len), Some(1));
    let cursor = first_page["next_cursor"].as_str().expect("cursor").to_string();
    assert!(cursor.ends_with(&format!(":{shifted_rev}:1")), "cursor: {cursor}");
    assert_eq!(first_page["broken_shifts_total"], 0, "a 240 s shift keeps every shift");
    let second_page = export(87, serde_json::json!({"limit": 1, "cursor": cursor}));
    assert!(second_page["lines"].get("0x11").is_some());

    let other_session = call(89, "export_nimby_timetable", serde_json::json!({"since_rev": rev(0) + railgraph_core::ops::REV_EPOCH_STRIDE}));
    assert_eq!(other_session["result"]["isError"], true, "since_rev from another session: {other_session}");
    assert!(other_session["result"]["content"][0]["text"].as_str().unwrap_or_default().contains("another app session"));

    let one = export(88, serde_json::json!({"line_ids": [r40]}));
    assert_eq!(one["total"], 1);

    stop(handle);
}

#[test]
fn a_new_token_locks_the_old_one_out_at_once() {
    const NEW_TOKEN: &str = "regenerated-test-token-for-the-agent-api";
    let (state, _events) = state_with_events(fixture());
    let shared = token();
    let handle = tauri::async_runtime::block_on(server::start(state, SharedRoots::default(), presence().1, 0, shared.clone())).expect("start");
    let (auth_name, old_value) = authorized();
    assert_eq!(post(handle.addr, INITIALIZE, &[(auth_name, old_value.as_str())]).status, 200);
    shared.set(NEW_TOKEN);
    assert_eq!(post(handle.addr, INITIALIZE, &[(auth_name, old_value.as_str())]).status, 401, "the old token");
    let new_value = format!("Bearer {NEW_TOKEN}");
    assert_eq!(post(handle.addr, INITIALIZE, &[(auth_name, new_value.as_str())]).status, 200, "the new token");
    stop(handle);
}

#[test]
fn a_stopped_server_frees_its_port_for_a_restart_at_once() {
    let (state, _events) = state_with_events(fixture());
    let start = |port| {
        tauri::async_runtime::block_on(server::start(Arc::clone(&state), SharedRoots::default(), presence().1, port, token()))
    };
    let first = start(0).expect("start");
    let port = first.addr.port();
    let in_use = start(port).map(|handle| handle.addr);
    assert!(in_use.is_err_and(|e| e.contains(&format!("127.0.0.1:{port}"))), "a taken port is an error");
    stop(first);
    let second = start(port).expect("the same port binds again right after the stop");
    assert_eq!(second.addr.port(), port);
    stop(second);
}
