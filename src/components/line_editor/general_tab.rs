use super::EditTarget;
use crate::components::duration_input::DurationInput;
use crate::components::tab_view::TabPanel;
use crate::models::{Line, LineStyle};
use leptos::{
    component, event_target_checked, event_target_value, view, IntoView, RwSignal, Show, Signal,
    SignalGet,
};
use railgraph_core::ops::LineField;
use railgraph_core::ui_actions::LineEditorTab;

/// Thickness the slider shows before the line loads, and falls back to.
const DEFAULT_THICKNESS: f64 = 2.0;

/// Check if line view feature is enabled via localStorage
fn is_line_view_enabled() -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item("enable_line_view").ok().flatten())
        .is_some()
}

fn parse_style(value: &str) -> LineStyle {
    match value {
        "Double" => LineStyle::Double,
        "CenterLined" => LineStyle::CenterLined,
        _ => LineStyle::Solid,
    }
}

#[component]
#[allow(clippy::too_many_lines)]
pub fn GeneralTab(
    edited_line: Signal<Option<Line>>,
    target: EditTarget,
    active_tab: RwSignal<String>,
) -> impl IntoView {
    view! {
        <TabPanel when=Signal::derive(move || active_tab.get() == LineEditorTab::General.id())>
            <div class="line-editor-content">
                <div class="form-group">
                    <label>"Name"</label>
                    <input
                        type="text"
                        class="line-name-input"
                        value=move || edited_line.get().map(|l| l.name.clone()).unwrap_or_default()
                        on:change=move |ev| {
                            target.set_field("Rename line", LineField::Name(event_target_value(&ev)));
                        }
                    />
                </div>

                <div class="form-group">
                    <label>"Code"</label>
                    <input
                        type="text"
                        class="line-code-input"
                        value=move || edited_line.get().map(|l| l.code.clone()).unwrap_or_default()
                        on:change=move |ev| {
                            target.set_field("Set line code", LineField::Code(event_target_value(&ev)));
                        }
                    />
                </div>

                <div class="form-group">
                    <label>"Color"</label>
                    <input
                        type="color"
                        value=move || edited_line.get().map(|l| l.color).unwrap_or_default()
                        on:change=move |ev| {
                            target.set_field("Set line colour", LineField::Color(event_target_value(&ev)));
                        }
                    />
                </div>

                <div class="form-group">
                    <label>"Line Thickness"</label>
                    <div class="thickness-control">
                        {move || {
                            let current_thickness = edited_line.get().map_or(DEFAULT_THICKNESS, |l| l.thickness);
                            view! {
                                <input
                                    type="range"
                                    min="0.5"
                                    max="8.0"
                                    step="0.25"
                                    value=current_thickness
                                    on:change=move |ev| {
                                        let thickness = event_target_value(&ev).parse::<f64>().unwrap_or(DEFAULT_THICKNESS);
                                        target.set_field("Set line thickness", LineField::Thickness(thickness));
                                    }
                                />
                                <span class="thickness-value">
                                    {format!("{current_thickness:.2}")}
                                </span>
                            }
                        }}
                    </div>
                </div>

                <Show when=is_line_view_enabled>
                    <div class="form-group">
                        <label>"Line Style"</label>
                        <select
                            value=move || {
                                edited_line.get().map_or("Solid".to_string(), |l| {
                                    match l.style {
                                        LineStyle::Solid => "Solid",
                                        LineStyle::Double => "Double",
                                        LineStyle::CenterLined => "CenterLined",
                                    }.to_string()
                                })
                            }
                            on:change=move |ev| {
                                let style = parse_style(&event_target_value(&ev));
                                target.set_field("Set line style", LineField::Style(style));
                            }
                        >
                            <option value="Solid">"Solid"</option>
                            <option value="Double">"Double track"</option>
                            <option value="CenterLined">"Center line"</option>
                        </select>
                    </div>
                </Show>

                <div class="form-group">
                    <label>"Default Wait Time"</label>
                    <DurationInput
                        duration=Signal::derive(move || edited_line.get().map(|l| l.default_wait_time).unwrap_or_default())
                        on_change=move |new_duration: chrono::Duration| {
                            target.set_field(
                                "Set default wait time",
                                LineField::DefaultWaitS(new_duration.num_seconds()),
                            );
                        }
                    />
                    <p class="form-help">"Default wait time used when adding new stops to this line"</p>
                </div>

                <div class="form-group">
                    <label class="checkbox-label">
                        <input
                            type="checkbox"
                            checked=move || edited_line.get().is_none_or(|l| l.sync_routes)
                            on:change=move |ev| {
                                target.set_field("Set route sync", LineField::SyncRoutes(event_target_checked(&ev)));
                            }
                        />
                        "Keep forward and return routes in sync"
                    </label>
                    <p class="form-help">"When enabled, changes to forward route automatically update return route"</p>
                </div>
            </div>
        </TabPanel>
    }
}
