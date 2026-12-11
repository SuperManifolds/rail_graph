use super::{close_window, commit, commit_and_close};
use crate::components::routing_rule_editor::RoutingRuleEditor;
use crate::models::Junction;
use crate::state_sync::ProjectMirror;
use crate::window_protocol::EditJunctionInit;
use leptos::{
    component, create_memo, create_rw_signal, create_signal, event_target_value, view, IntoView,
    Show, Signal, SignalGet, SignalGetUntracked, SignalSet, SignalWith, SignalWithUntracked,
};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use railgraph_core::ops::{InfraOp, ObjectId, Op, RoutingRuleSpec};
use std::rc::Rc;

/// The edited junction as the backend has it, while the editor's id still
/// names it.
fn backend_junction(project: ProjectMirror, junction: NodeIndex, id: ObjectId) -> Signal<Option<Junction>> {
    create_memo(move |_| {
        let current = project.generations.with(|generations| generations.node_id(junction));
        if current != id {
            return None;
        }
        project.graph.with(|graph| {
            graph
                .graph
                .node_weight(junction)
                .and_then(|node| node.as_junction())
                .cloned()
        })
    })
    .into()
}

/// The junction's routing rules with one rule changed, as op specs.
fn rules_with_change(
    project: ProjectMirror,
    junction: &Junction,
    (from, to, allowed): (EdgeIndex, EdgeIndex, bool),
) -> Vec<RoutingRuleSpec> {
    let mut changed = junction.clone();
    changed.set_routing_rule(from, to, allowed);
    project.generations.with_untracked(|generations| {
        changed
            .routing_rules
            .iter()
            .map(|rule| RoutingRuleSpec {
                from_edge: generations.edge_id(rule.from_edge),
                to_edge: generations.edge_id(rule.to_edge),
                allowed: rule.allowed,
            })
            .collect()
    })
}

/// The junction editor window. It mirrors the backend's project, so its
/// routing rules follow changes made elsewhere; a rule change applies at once
/// and a new name on Save, each as an op on the junction id it was opened with.
#[component]
#[must_use]
pub fn EditJunctionChild(init: EditJunctionInit) -> impl IntoView {
    let node = init.node;
    let junction_idx = NodeIndex::new(init.junction_idx);
    let window_label = crate::tauri_bridge::get_current_window_label().unwrap_or_default();
    let project = crate::state_sync::mirror(&window_label);
    let backend = backend_junction(project, junction_idx, node);
    let (shown_junction, _) = create_signal(Some(junction_idx));
    let junction_name = create_rw_signal(init.junction_name);
    crate::state_sync::follow(
        Signal::derive(move || backend.with(|j| j.as_ref().map(|j| j.name.clone().unwrap_or_default()))),
        junction_name,
    );
    let (error, set_error) = create_signal(None::<String>);

    let handle_routing_rule_change = Rc::new(move |from_edge: EdgeIndex, to_edge: EdgeIndex, allowed: bool| {
        let Some(junction) = backend.get_untracked() else {
            set_error.set(Some(format!("{node} no longer exists")));
            return;
        };
        let rules = rules_with_change(project, &junction, (from_edge, to_edge, allowed));
        let op = InfraOp::EditJunction {
            node,
            name: None,
            routing_rules: Some(rules),
        };
        commit(vec![Op::Infra(op)], "Edit routing rule", set_error);
    });

    let handle_save = move |_| {
        let name = junction_name.get_untracked();
        let unchanged = backend.with_untracked(|junction| {
            junction
                .as_ref()
                .is_some_and(|j| j.name.clone().unwrap_or_default() == name)
        });
        let ops = if unchanged {
            Vec::new()
        } else {
            vec![Op::Infra(InfraOp::EditJunction {
                node,
                name: Some(name),
                routing_rules: None,
            })]
        };
        commit_and_close(ops, "Edit junction", set_error);
    };

    let handle_delete = move |_| {
        commit_and_close(vec![Op::Infra(InfraOp::DeleteJunction { node })], "Delete junction", set_error);
    };

    let handle_cancel = move |_| close_window();

    view! {
        <div class="add-station-form">
            <div class="form-field">
                <label>"Junction Name (optional)"</label>
                <input
                    type="text"
                    placeholder="Unnamed Junction"
                    prop:value=move || junction_name.get()
                    on:input=move |ev| junction_name.set(event_target_value(&ev))
                />
            </div>

            <RoutingRuleEditor
                junction_idx=shown_junction
                graph=project.graph
                on_rule_change=handle_routing_rule_change
            />

            <Show when=move || error.with(Option::is_some)>
                <div class="mapper-error">{move || error.get().unwrap_or_default()}</div>
            </Show>

            <div class="form-buttons">
                <button class="danger" on:click=handle_delete>"Delete"</button>
                <div class="flex-spacer"></div>
                <button on:click=handle_cancel>"Cancel"</button>
                <button class="primary" on:click=handle_save>"Save"</button>
            </div>
        </div>
    }
}
