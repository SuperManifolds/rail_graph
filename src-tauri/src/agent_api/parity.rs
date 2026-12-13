//! Parity tests: every user action has an agent-side target, every op group
//! and view action has a tool, and every default shortcut has an action.

use std::collections::{BTreeSet, HashMap};

use railgraph_core::models::{
    get_all_shortcut_definitions, is_new_window_shortcut, KeyboardShortcut, Project,
};
use railgraph_core::ops::{
    is_op_path, FolderOp, ImportOp, InfraOp, LayoutOp, LegendOp, LineOp, Op, ProjectOp, ScheduleOp,
    SettingsOp, ViewOp, GROUPS, HOOKS,
};
use railgraph_core::ui_actions::UiAction;
use rmcp::schemars::{schema_for, JsonSchema};

use super::presence::tests::FakeHost;
use super::read_tools::AgentServer;
use crate::file_access::SharedRoots;
use crate::project_state::tests::state_with_events;

/// The action catalogue, one table row per user action.
const ACTIONS_MD: &str = include_str!("../../../docs/agent-api/actions.md");
/// The op sources, which must not leave any op unimplemented.
const OPS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../core/src/ops");
const NOT_IMPLEMENTED_MARKER: &str = "NotYetImplemented";
/// Columns of the catalogue table: id, action, kind, target.
const TABLE_COLUMNS: usize = 4;
const UI_ACTION_PREFIX: &str = "UiAction::";
const HOOK_PREFIX: &str = "hook:";
const TOOL_PREFIX: &str = "tool:";
const LIMIT_PREFIX: &str = "limit:";
/// Separator of a two-op batch target.
const BATCH_SEPARATOR: &str = " + ";
/// Tag of an op's variant, and of a UI action's.
const OP_TAG: &str = "op";
const ACTION_TAG: &str = "action";

/// The tool that applies each op group, and the one that sends UI actions.
const GROUP_TOOLS: &[(&str, &str)] = &[
    ("InfraOp", "edit_infrastructure"),
    ("LayoutOp", "edit_layout"),
    ("LineOp", "edit_line"),
    ("ScheduleOp", "edit_schedule"),
    ("FolderOp", "edit_folders"),
    ("ViewOp", "edit_views"),
    ("SettingsOp", "edit_settings"),
    ("LegendOp", "edit_legend"),
    ("ProjectOp", "manage_projects"),
    ("ImportOp", "import"),
];
const UI_ACTION_TOOL: &str = "ui_action";

/// Default shortcuts that share a key because they work in different views.
const VIEW_SCOPED_PAIRS: &[(&str, &str)] = &[
    ("horizontal_scale_decrease", "multi_select_decrease_spacing"),
    ("horizontal_scale_increase", "multi_select_increase_spacing"),
];

/// One catalogue row.
struct Row {
    id: String,
    target: String,
}

/// The data rows of the catalogue table (header and separator skipped).
fn catalogue_rows() -> Vec<Row> {
    ACTIONS_MD
        .lines()
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            line.trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect::<Vec<_>>()
        })
        .filter(|cells| cells.len() == TABLE_COLUMNS)
        .filter(|cells| cells[0] != "id" && !cells[0].starts_with('-'))
        .map(|cells| Row {
            id: cells[0].to_string(),
            target: cells[3].to_string(),
        })
        .collect()
}

/// The registered MCP tools by name, with their input schemas.
fn registered_tools() -> HashMap<String, serde_json::Value> {
    let (state, _events) = state_with_events(Project::empty());
    let presence = FakeHost::with_windows(&[("main", true)]).presence();
    let server = AgentServer::new(state, SharedRoots::default(), presence);
    server
        .tool_router
        .list_all()
        .into_iter()
        .map(|tool| {
            let schema = serde_json::Value::Object((*tool.input_schema).clone());
            (tool.name.to_string(), schema)
        })
        .collect()
}

/// Every string a schema allows for the property `tag` of an object, at any
/// depth: the variant names of an enum tagged by `tag`.
fn tagged_names(schema: &serde_json::Value, tag: &str, names: &mut BTreeSet<String>) {
    match schema {
        serde_json::Value::Object(object) => {
            if let Some(property) = object.get("properties").and_then(|p| p.get(tag)) {
                if let Some(name) = property.get("const").and_then(serde_json::Value::as_str) {
                    names.insert(name.to_string());
                }
                let listed = property.get("enum").and_then(serde_json::Value::as_array);
                names.extend(
                    listed
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_string)),
                );
            }
            object
                .values()
                .for_each(|value| tagged_names(value, tag, names));
        }
        serde_json::Value::Array(items) => items
            .iter()
            .for_each(|value| tagged_names(value, tag, names)),
        _ => {}
    }
}

fn schema_names<T: JsonSchema>(tag: &str) -> BTreeSet<String> {
    let schema = serde_json::to_value(schema_for!(T)).expect("schema as JSON");
    let mut names = BTreeSet::new();
    tagged_names(&schema, tag, &mut names);
    names
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(ToString::to_string).collect()
}

/// Why `target` names nothing that exists, or `None` when it does.
fn target_problem(target: &str, tools: &HashMap<String, serde_json::Value>) -> Option<String> {
    if let Some(variant) = target.strip_prefix(UI_ACTION_PREFIX) {
        return (!UiAction::VARIANTS.contains(&variant)).then(|| format!("no UiAction::{variant}"));
    }
    if let Some(hook) = target.strip_prefix(HOOK_PREFIX) {
        return (!HOOKS.contains(&hook)).then(|| format!("no commit hook {hook}"));
    }
    if let Some(tool) = target.strip_prefix(TOOL_PREFIX) {
        return (!tools.contains_key(tool)).then(|| format!("no registered tool {tool}"));
    }
    if let Some(reason) = target.strip_prefix(LIMIT_PREFIX) {
        return reason
            .trim()
            .is_empty()
            .then(|| "limit without a reason".to_string());
    }
    target
        .split(BATCH_SEPARATOR)
        .find(|path| !is_op_path(path))
        .map(|path| format!("no op {path}"))
}

/// Settings only the owner changes: update checks, crash reporting and the
/// agent API's own access.
const OWNER_ONLY_ROWS: [&str; 7] = ["P15", "P16", "P17", "P18", "P19", "P20", "P23"];
const OWNER_ONLY_PREFIX: &str = "limit: owner-only";

#[test]
fn undo_and_redo_take_an_integer_expected_rev() {
    let tools = registered_tools();
    for name in ["undo", "redo"] {
        let schema = &tools[name];
        assert_eq!(
            schema["properties"]["expected_rev"]["type"],
            serde_json::json!("integer"),
            "{name}: {schema}"
        );
        assert!(
            schema["required"].as_array().is_some_and(|required| required.contains(&serde_json::json!("expected_rev"))),
            "{name}: {schema}"
        );
    }
}

#[test]
fn owner_only_settings_have_no_agent_target() {
    let rows = catalogue_rows();
    for id in OWNER_ONLY_ROWS {
        let row = rows.iter().find(|row| row.id == id).expect("row");
        assert!(row.target.starts_with(OWNER_ONLY_PREFIX), "{id}: {}", row.target);
    }
}

#[test]
fn every_catalogue_row_names_an_existing_target() {
    let tools = registered_tools();
    let rows = catalogue_rows();
    assert!(
        rows.len() > 100,
        "catalogue table not found: {} rows",
        rows.len()
    );
    let mut ids = BTreeSet::new();
    let problems: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            if !ids.insert(row.id.clone()) {
                return Some(format!("{}: duplicate id", row.id));
            }
            target_problem(&row.target, &tools).map(|problem| format!("{}: {problem}", row.id))
        })
        .collect();
    assert!(
        problems.is_empty(),
        "catalogue rows without a target:\n{}",
        problems.join("\n")
    );
}

#[test]
fn no_op_is_left_unimplemented() {
    let mut pending = Vec::new();
    let mut dirs = vec![std::path::PathBuf::from(OPS_DIR)];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("ops dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("op source");
            if source.contains(NOT_IMPLEMENTED_MARKER) {
                pending.push(path.display().to_string());
            }
        }
    }
    assert!(
        pending.is_empty(),
        "{NOT_IMPLEMENTED_MARKER} left in {pending:?}"
    );
}

#[test]
fn variant_lists_match_the_enums() {
    let groups: [(&str, BTreeSet<String>); 10] = [
        ("InfraOp", schema_names::<InfraOp>(OP_TAG)),
        ("LayoutOp", schema_names::<LayoutOp>(OP_TAG)),
        ("LineOp", schema_names::<LineOp>(OP_TAG)),
        ("ScheduleOp", schema_names::<ScheduleOp>(OP_TAG)),
        ("FolderOp", schema_names::<FolderOp>(OP_TAG)),
        ("ViewOp", schema_names::<ViewOp>(OP_TAG)),
        ("SettingsOp", schema_names::<SettingsOp>(OP_TAG)),
        ("LegendOp", schema_names::<LegendOp>(OP_TAG)),
        ("ProjectOp", schema_names::<ProjectOp>(OP_TAG)),
        ("ImportOp", schema_names::<ImportOp>(OP_TAG)),
    ];
    for (group, from_schema) in &groups {
        let listed = GROUPS
            .iter()
            .find(|(name, _)| name == group)
            .map_or_else(|| panic!("{group} missing from GROUPS"), |(_, variants)| names(variants));
        assert_eq!(
            &listed, from_schema,
            "{group}::VARIANTS differs from the enum"
        );
    }
    assert_eq!(GROUPS.len(), groups.len(), "GROUPS lists another group");
    assert_eq!(
        schema_names::<Op>("group").len(),
        GROUPS.len(),
        "Op has a group GROUPS lacks"
    );
    assert_eq!(
        names(UiAction::VARIANTS),
        schema_names::<UiAction>(ACTION_TAG),
        "UiAction::VARIANTS differs from the enum"
    );
}

#[test]
fn every_op_group_and_ui_action_has_a_tool() {
    let tools = registered_tools();
    let reachable = |tool: &str, tag: &str| {
        let schema = tools
            .get(tool)
            .unwrap_or_else(|| panic!("tool {tool} is not registered"));
        let mut found = BTreeSet::new();
        tagged_names(schema, tag, &mut found);
        found
    };
    for (group, variants) in GROUPS {
        let tool = GROUP_TOOLS
            .iter()
            .find(|(name, _)| name == group)
            .map_or_else(|| panic!("{group} has no tool in GROUP_TOOLS"), |(_, tool)| *tool);
        let found = reachable(tool, OP_TAG);
        let missing: Vec<_> = variants.iter().filter(|v| !found.contains(**v)).collect();
        assert!(missing.is_empty(), "{tool} cannot send {group} {missing:?}");
    }
    let found = reachable(UI_ACTION_TOOL, ACTION_TAG);
    let missing: Vec<_> = UiAction::VARIANTS
        .iter()
        .filter(|v| !found.contains(**v))
        .collect();
    assert!(
        missing.is_empty(),
        "{UI_ACTION_TOOL} cannot send {missing:?}"
    );
}

#[test]
fn every_default_shortcut_has_an_action_and_a_key_of_its_own() {
    let tools = registered_tools();
    for is_mac in [true, false] {
        let entries = get_all_shortcut_definitions(is_mac);
        let mut by_key: HashMap<KeyboardShortcut, Vec<&str>> = HashMap::new();
        for entry in &entries {
            if let Some(problem) = target_problem(entry.target, &tools) {
                panic!("shortcut {} targets nothing: {problem}", entry.id);
            }
            assert!(
                entry.target.starts_with(UI_ACTION_PREFIX)
                    || entry.target.starts_with(TOOL_PREFIX)
                    || is_op_path(entry.target),
                "shortcut {} must map to a UiAction, an op or a tool, not {}",
                entry.id,
                entry.target
            );
            let key = &entry.default_shortcut;
            if key.code.is_empty() {
                continue;
            }
            assert!(
                !is_new_window_shortcut(key),
                "shortcut {} takes the new-window key",
                entry.id
            );
            by_key.entry(key.clone()).or_default().push(entry.id);
        }
        let mut shared: Vec<(&str, &str)> = Vec::new();
        for ids in by_key.values().filter(|ids| ids.len() > 1) {
            let mut ids = ids.clone();
            ids.sort_unstable();
            assert_eq!(ids.len(), 2, "more than two shortcuts share a key: {ids:?}");
            let pair = (ids[0], ids[1]);
            assert!(
                VIEW_SCOPED_PAIRS.contains(&pair),
                "shortcuts {pair:?} share a key and are not view-scoped"
            );
            let scope = |id: &str| {
                entries
                    .iter()
                    .find(|e| e.id == id)
                    .map(|e| e.scope)
                    .expect("entry")
            };
            assert!(
                !scope(pair.0).overlaps(scope(pair.1)),
                "{pair:?} share a key in the same view"
            );
            shared.push(pair);
        }
        shared.sort_unstable();
        assert_eq!(
            shared, VIEW_SCOPED_PAIRS,
            "the allow-list names pairs that no longer share a key"
        );
    }
}
