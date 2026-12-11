use super::EditTarget;
use crate::models::{Platform, RouteDirection};
use leptos::{component, event_target_value, view, IntoView};
use railgraph_core::ops::{LineOp, PlatformEnd};

/// A platform picker for one end of a route segment. `index` is the segment,
/// or for [`PlatformEnd::Both`] the stop between segments `index - 1` and
/// `index`.
#[component]
pub fn PlatformSelect(
    #[prop(into)] platforms: Vec<Platform>,
    current_platform: usize,
    index: usize,
    field: PlatformEnd,
    route_direction: RouteDirection,
    target: EditTarget,
) -> impl IntoView {
    view! {
        <select
            class="platform-select"
            on:change=move |ev| {
                let Ok(platform) = event_target_value(&ev).parse::<usize>() else { return };
                target.line_op(
                    "Set platform",
                    LineOp::SetPlatform {
                        line: target.line,
                        direction: route_direction.into(),
                        segment: index,
                        end: field,
                        platform,
                    },
                );
            }
        >
            {platforms.iter().enumerate().map(|(i, platform)| {
                view! {
                    <option value=i.to_string() selected=i == current_platform>
                        {platform.name.clone()}
                    </option>
                }
            }).collect::<Vec<_>>()}
        </select>
    }
}
