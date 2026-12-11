use super::{EditTarget, PlatformSelect};
use crate::models::RouteDirection;
use leptos::{component, view, IntoView};
use railgraph_core::ops::PlatformEnd;

#[component]
pub fn PlatformColumn(
    platforms: Vec<crate::models::Platform>,
    current_platform_origin: Option<usize>,
    current_platform_dest: Option<usize>,
    index: usize,
    is_first: bool,
    is_last: bool,
    route_direction: RouteDirection,
    target: EditTarget,
) -> impl IntoView {
    if platforms.is_empty() {
        return view! { <span class="platform-placeholder">"-"</span> }.into_view();
    }

    if is_first {
        if let Some(current_platform) = current_platform_origin {
            return view! {
                <PlatformSelect
                    platforms=platforms
                    current_platform=current_platform
                    index=index
                    field=PlatformEnd::Origin
                    route_direction=route_direction
                    target=target
                />
            }
            .into_view();
        }
    } else if is_last {
        if let Some(current_platform) = current_platform_dest {
            return view! {
                <PlatformSelect
                    platforms=platforms
                    current_platform=current_platform
                    index=index - 1
                    field=PlatformEnd::Destination
                    route_direction=route_direction
                    target=target
                />
            }
            .into_view();
        }
    } else if !is_first && !is_last {
        if let Some(current_platform) = current_platform_dest {
            return view! {
                <PlatformSelect
                    platforms=platforms
                    current_platform=current_platform
                    index=index
                    field=PlatformEnd::Both
                    route_direction=route_direction
                    target=target
                />
            }
            .into_view();
        }
    }

    view! { <span class="platform-placeholder">"-"</span> }.into_view()
}
