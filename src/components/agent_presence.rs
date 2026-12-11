use leptos::{component, event_target_checked, view, For, IntoView, Show, SignalGet, SignalSet, SignalWith, use_context};
use railgraph_core::ui_actions::ActivityEntry;

use crate::presence::{agent_name, PresenceSignals};

/// Clock time of an activity entry, in local time.
fn entry_time(entry: &ActivityEntry) -> String {
    i64::try_from(entry.at_ms)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|time| time.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

/// The agent's latest step as one line.
fn status_line(entry: &ActivityEntry) -> String {
    format!("{}: {}", agent_name(entry), entry.message)
}

/// What the agent is doing: its latest step, a Follow agent toggle and the
/// activity log, newest first. Hidden until an agent has done something.
#[component]
#[must_use]
pub fn AgentPresence() -> impl IntoView {
    let Some(presence) = use_context::<PresenceSignals>() else {
        return ().into_view();
    };
    let activity = presence.activity;
    let follow_agent = presence.follow_agent;
    let latest = move || activity.with(|entries| entries.last().map(status_line)).unwrap_or_default();
    let newest_first = move || activity.with(|entries| entries.iter().rev().cloned().collect::<Vec<_>>());

    view! {
        <Show when=move || activity.with(|entries| !entries.is_empty())>
            <footer class="agent-presence">
                <p class="agent-status" title=latest>
                    <i class="fa-solid fa-robot"></i>
                    " "
                    {latest}
                </p>
                <label class="agent-follow">
                    <input
                        type="checkbox"
                        prop:checked=move || follow_agent.get()
                        on:change=move |ev| follow_agent.set(event_target_checked(&ev))
                    />
                    "Follow agent"
                </label>
                <details class="agent-activity">
                    <summary>{move || format!("Agent activity ({})", activity.with(Vec::len))}</summary>
                    <ol>
                        <For
                            each=newest_first
                            key=|entry| entry.seq
                            children=|entry| view! {
                                <li>
                                    <time>{entry_time(&entry)}</time>
                                    " "
                                    <strong>{agent_name(&entry)}</strong>
                                    " "
                                    {entry.message.clone()}
                                </li>
                            }
                        />
                    </ol>
                </details>
            </footer>
        </Show>
    }
    .into_view()
}
