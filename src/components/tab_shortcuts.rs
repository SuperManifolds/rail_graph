use leptos::{ReadSignal, SignalGet, SignalWithUntracked};
use crate::models::GraphView;
use railgraph_core::ops::ObjectId;
use railgraph_core::ui_actions::{TabRef, UiAction};
use wasm_bindgen::JsCast;

/// The tab digit keys switch to: 1 is the infrastructure, 2-9 and 0 the
/// views in project order.
fn digit_tab(code: &str, views: &[GraphView]) -> Option<TabRef> {
    let index = match code {
        "Digit1" => 0, // Infrastructure tab
        "Digit2" => 1, // First view
        "Digit3" => 2,
        "Digit4" => 3,
        "Digit5" => 4,
        "Digit6" => 5,
        "Digit7" => 6,
        "Digit8" => 7,
        "Digit9" => 8,
        "Digit0" => 9, // 10th tab (9th view)
        _ => return None,
    };
    if index == 0 {
        return Some(TabRef::Infrastructure);
    }
    views.get(index - 1).map(|view| TabRef::View {
        view: ObjectId::View(view.id),
    })
}

/// Setup keyboard shortcuts for tab switching (1-0 keys)
pub fn setup_tab_switching(is_capturing_shortcut: ReadSignal<bool>, views: ReadSignal<Vec<GraphView>>) {
    leptos::leptos_dom::helpers::window_event_listener(leptos::ev::keydown, move |ev| {
        // Don't handle shortcuts when capturing in the shortcuts editor
        if is_capturing_shortcut.get() {
            return;
        }

        // Don't handle keyboard shortcuts when typing in input fields
        let Some(target) = ev.target() else { return };
        let Ok(element) = target.dyn_into::<web_sys::HtmlElement>() else { return };
        let tag_name = element.tag_name().to_lowercase();
        if tag_name == "input" || tag_name == "textarea" {
            return;
        }

        // Ignore repeat events
        if ev.repeat() {
            return;
        }

        // Only handle number keys without modifiers
        if ev.ctrl_key() || ev.shift_key() || ev.alt_key() || ev.meta_key() {
            return;
        }

        if let Some(tab) = views.with_untracked(|views| digit_tab(&ev.code(), views)) {
            ev.prevent_default();
            crate::ui_dispatch::run(UiAction::SwitchTab { tab });
        }
    });
}
