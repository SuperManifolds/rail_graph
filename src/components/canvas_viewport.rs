use leptos::{batch, create_signal, ReadSignal, WriteSignal, SignalGet, SignalSet, SignalGetUntracked, create_effect, store_value, on_cleanup};
use std::time::Duration;
use wasm_bindgen::JsCast;
use web_sys::WheelEvent;
use crate::models::{ShortcutScope, UserSettings};
use railgraph_core::ui_actions::{UiAction, ViewportReport};

// WASD panning speed (pixels per frame at 60fps)
const WASD_PAN_SPEED: f64 = 10.0;
/// Zoom and time-scale factors of one key press.
const ZOOM_IN_FACTOR: f64 = 1.1;
const ZOOM_OUT_FACTOR: f64 = 0.9;
/// Closest zoom a canvas allows.
pub const MAX_ZOOM: f64 = 25.0;
/// Share of the canvas a fitted view fills.
const FIT_FILL: f64 = 0.9;

/// What Reset View does on a canvas.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewReset {
    /// Zoom 1 with no pan.
    Origin,
    /// The view handles it itself.
    ByView,
}

/// The canvas's laid-out size, or its drawing size before layout gives it
/// one (a canvas that has not been drawn yet keeps the default 300 x 150).
#[must_use]
pub fn canvas_size(canvas: &web_sys::HtmlCanvasElement) -> (f64, f64) {
    let (width, height) = (canvas.client_width(), canvas.client_height());
    if width > 0 && height > 0 {
        (f64::from(width), f64::from(height))
    } else {
        (f64::from(canvas.width()), f64::from(canvas.height()))
    }
}

/// Zoom and pan that show `bounds` (min x, min y, max x, max y) centred
/// on a canvas of `size`, filling most of it, with the zoom held between
/// `min_zoom` and [`MAX_ZOOM`].
#[must_use]
pub fn fit_view(bounds: (f64, f64, f64, f64), size: (f64, f64), min_zoom: f64) -> (f64, f64, f64) {
    let (min_x, min_y, max_x, max_y) = bounds;
    let (width, height) = size;
    let span = |extent: f64, room: f64| if extent > 0.0 { room * FIT_FILL / extent } else { MAX_ZOOM };
    let zoom = span(max_x - min_x, width).min(span(max_y - min_y, height)).clamp(min_zoom, MAX_ZOOM);
    let pan_x = width / 2.0 - (min_x + max_x) / 2.0 * zoom;
    let pan_y = height / 2.0 - (min_y + max_y) / 2.0 * zoom;
    (zoom, pan_x, pan_y)
}

#[derive(Clone, Copy)]
pub struct ViewportSignals {
    pub zoom_level: ReadSignal<f64>,
    pub set_zoom_level: WriteSignal<f64>,
    pub zoom_level_x: Option<(ReadSignal<f64>, WriteSignal<f64>)>,
    pub pan_offset_x: ReadSignal<f64>,
    pub set_pan_offset_x: WriteSignal<f64>,
    pub pan_offset_y: ReadSignal<f64>,
    pub set_pan_offset_y: WriteSignal<f64>,
    pub is_panning: ReadSignal<bool>,
    pub set_is_panning: WriteSignal<bool>,
    pub last_mouse_pos: ReadSignal<(f64, f64)>,
    pub set_last_mouse_pos: WriteSignal<(f64, f64)>,
}

#[must_use]
pub fn create_viewport_signals(enable_horizontal_zoom: bool) -> ViewportSignals {
    let (zoom_level, set_zoom_level) = create_signal(1.0);
    let (pan_offset_x, set_pan_offset_x) = create_signal(0.0);
    let (pan_offset_y, set_pan_offset_y) = create_signal(0.0);
    let (is_panning, set_is_panning) = create_signal(false);
    let (last_mouse_pos, set_last_mouse_pos) = create_signal((0.0, 0.0));

    let zoom_level_x = if enable_horizontal_zoom {
        let (zoom_x, set_zoom_x) = create_signal(1.0);
        Some((zoom_x, set_zoom_x))
    } else {
        None
    };

    ViewportSignals {
        zoom_level,
        set_zoom_level,
        zoom_level_x,
        pan_offset_x,
        set_pan_offset_x,
        pan_offset_y,
        set_pan_offset_y,
        is_panning,
        set_is_panning,
        last_mouse_pos,
        set_last_mouse_pos,
    }
}

#[must_use]
pub fn create_viewport_signals_with_initial(enable_horizontal_zoom: bool, initial: crate::models::ViewportState) -> ViewportSignals {
    let (zoom_level, set_zoom_level) = create_signal(initial.zoom_level);
    let (pan_offset_x, set_pan_offset_x) = create_signal(initial.pan_offset_x);
    let (pan_offset_y, set_pan_offset_y) = create_signal(initial.pan_offset_y);
    let (is_panning, set_is_panning) = create_signal(false);
    let (last_mouse_pos, set_last_mouse_pos) = create_signal((0.0, 0.0));

    let zoom_level_x = if enable_horizontal_zoom {
        let initial_zoom_x = initial.zoom_level_x.unwrap_or(1.0);
        let (zoom_x, set_zoom_x) = create_signal(initial_zoom_x);
        Some((zoom_x, set_zoom_x))
    } else {
        None
    };

    ViewportSignals {
        zoom_level,
        set_zoom_level,
        zoom_level_x,
        pan_offset_x,
        set_pan_offset_x,
        pan_offset_y,
        set_pan_offset_y,
        is_panning,
        set_is_panning,
        last_mouse_pos,
        set_last_mouse_pos,
    }
}

pub fn handle_pan_start(
    x: f64,
    y: f64,
    viewport: &ViewportSignals,
) {
    viewport.set_is_panning.set(true);
    viewport.set_last_mouse_pos.set((x, y));
}

pub fn handle_pan_move(
    x: f64,
    y: f64,
    viewport: &ViewportSignals,
) {
    if !viewport.is_panning.get() {
        return;
    }

    let (last_x, last_y) = viewport.last_mouse_pos.get();
    let dx = x - last_x;
    let dy = y - last_y;

    let current_pan_x = viewport.pan_offset_x.get();
    let current_pan_y = viewport.pan_offset_y.get();

    batch(move || {
        viewport.set_pan_offset_x.set(current_pan_x + dx);
        viewport.set_pan_offset_y.set(current_pan_y + dy);
        viewport.set_last_mouse_pos.set((x, y));
    });
}

pub fn handle_pan_end(viewport: &ViewportSignals) {
    viewport.set_is_panning.set(false);
}

pub fn handle_zoom(
    ev: &WheelEvent,
    mouse_x: f64,
    mouse_y: f64,
    viewport: &ViewportSignals,
    min_zoom: Option<f64>,
    canvas_dimensions: Option<(f64, f64)>,
    horizontal_zoom: bool,
) {
    let delta = ev.delta_y();

    // Scroll wheel zoom controls:
    // - Cursor over time labels = horizontal zoom (X-axis only, time-based views)
    // - Cursor elsewhere = vertical zoom (Y-axis only)
    // Note: Shift+scroll horizontal panning was removed due to momentum scrolling conflicts.
    // Use Space+mouse or WASD keys for panning instead.
    if horizontal_zoom && viewport.zoom_level_x.is_some() {
        // Horizontal zoom
        let zoom_factor = if delta < 0.0 { 1.1 } else { 0.9 };
        apply_horizontal_zoom(zoom_factor, mouse_x, viewport);
    } else if !horizontal_zoom {
        // Normal zoom
        let zoom_factor = if delta < 0.0 { 1.1 } else { 0.9 };
        apply_normal_zoom(zoom_factor, mouse_x, mouse_y, viewport, min_zoom, canvas_dimensions);
    }
}

fn apply_horizontal_zoom(
    zoom_factor: f64,
    mouse_x: f64,
    viewport: &ViewportSignals,
) {
    let Some((zoom_x_signal, set_zoom_x)) = viewport.zoom_level_x else {
        return;
    };

    let old_zoom_x = zoom_x_signal.get();
    let new_zoom_x = (old_zoom_x * zoom_factor).clamp(0.1, 25.0);

    let pan_x = viewport.pan_offset_x.get();
    let new_pan_x = mouse_x - (mouse_x - pan_x) * (new_zoom_x / old_zoom_x);

    batch(move || {
        set_zoom_x.set(new_zoom_x);
        viewport.set_pan_offset_x.set(new_pan_x);
    });
}

fn apply_normal_zoom(
    zoom_factor: f64,
    mouse_x: f64,
    mouse_y: f64,
    viewport: &ViewportSignals,
    min_zoom: Option<f64>,
    canvas_dimensions: Option<(f64, f64)>,
) {
    let old_zoom = viewport.zoom_level.get();
    let min = min_zoom.unwrap_or(0.1);
    let new_zoom = (old_zoom * zoom_factor).clamp(min, MAX_ZOOM);

    let pan_x = viewport.pan_offset_x.get();
    let pan_y = viewport.pan_offset_y.get();

    // Check if we hit the minimum zoom cap
    let hit_min_cap = new_zoom == min && old_zoom * zoom_factor < min;

    let new_pan_x = mouse_x - (mouse_x - pan_x) * (new_zoom / old_zoom);
    let new_pan_y = if let (true, Some((_, graph_height))) = (hit_min_cap, canvas_dimensions) {
        // When hitting the zoom cap, center the content vertically
        // At zoom < 1.0, content is smaller than viewport
        // We want to position it so: pan_y = graph_height * (1 - zoom) / 2
        graph_height * (1.0 - new_zoom) / 2.0
    } else {
        // Normal zoom-around-cursor behavior
        mouse_y - (mouse_y - pan_y) * (new_zoom / old_zoom)
    };

    batch(move || {
        viewport.set_zoom_level.set(new_zoom);
        viewport.set_pan_offset_x.set(new_pan_x);
        viewport.set_pan_offset_y.set(new_pan_y);
    });
}

fn calculate_wasd_pan_delta(
    w_pressed: ReadSignal<bool>,
    a_pressed: ReadSignal<bool>,
    s_pressed: ReadSignal<bool>,
    d_pressed: ReadSignal<bool>,
) -> (f64, f64) {
    let mut dx = 0.0;
    let mut dy = 0.0;

    if w_pressed.get_untracked() {
        dy += WASD_PAN_SPEED;
    }
    if s_pressed.get_untracked() {
        dy -= WASD_PAN_SPEED;
    }
    if a_pressed.get_untracked() {
        dx += WASD_PAN_SPEED;
    }
    if d_pressed.get_untracked() {
        dx -= WASD_PAN_SPEED;
    }

    (dx, dy)
}

pub fn setup_wasd_panning(
    w_pressed: ReadSignal<bool>,
    a_pressed: ReadSignal<bool>,
    s_pressed: ReadSignal<bool>,
    d_pressed: ReadSignal<bool>,
    set_pan_offset_x: WriteSignal<f64>,
    set_pan_offset_y: WriteSignal<f64>,
    pan_offset_x: ReadSignal<f64>,
    pan_offset_y: ReadSignal<f64>,
) {
    use leptos::leptos_dom::helpers::IntervalHandle;
    let interval_handle = store_value(None::<IntervalHandle>);

    create_effect(move |_| {
        // Check key states and only create interval if at least one key is pressed.
        // This avoids unnecessary timer overhead when no keys are active.
        let any_key_pressed = w_pressed.get() || a_pressed.get() || s_pressed.get() || d_pressed.get();

        if any_key_pressed && interval_handle.get_value().is_none() {
            // Start interval for continuous panning
            let update_pan = move || {
                let (dx, dy) = calculate_wasd_pan_delta(w_pressed, a_pressed, s_pressed, d_pressed);

                // Safety check: skip update if no movement (e.g., key released mid-frame)
                if dx.abs() <= f64::EPSILON && dy.abs() <= f64::EPSILON {
                    return;
                }

                batch(move || {
                    set_pan_offset_x.set(pan_offset_x.get_untracked() + dx);
                    set_pan_offset_y.set(pan_offset_y.get_untracked() + dy);
                });
            };

            let handle = leptos::leptos_dom::helpers::set_interval_with_handle(
                update_pan,
                Duration::from_millis(16) // ~60fps
            ).ok();
            interval_handle.set_value(handle);
        } else if !any_key_pressed {
            // Clear interval when no keys are pressed
            if let Some(handle) = interval_handle.get_value() {
                handle.clear();
                interval_handle.set_value(None);
            }
        }
    });

    on_cleanup(move || {
        if let Some(handle) = interval_handle.get_value() {
            handle.clear();
        }
    });
}

/// The action a discrete view shortcut runs, if `action_id` is one.
fn view_shortcut_action(action_id: &str) -> Option<UiAction> {
    match action_id {
        "zoom_in" => Some(UiAction::Zoom { factor: ZOOM_IN_FACTOR }),
        "zoom_out" => Some(UiAction::Zoom { factor: ZOOM_OUT_FACTOR }),
        "horizontal_scale_increase" => Some(UiAction::SetTimeScale { factor: ZOOM_IN_FACTOR }),
        "horizontal_scale_decrease" => Some(UiAction::SetTimeScale { factor: ZOOM_OUT_FACTOR }),
        "reset_view" => Some(UiAction::ResetView),
        _ => None,
    }
}

/// Apply a viewport action to this canvas. Zooms keep the canvas centre in
/// place.
fn apply_view_action(
    action: &UiAction,
    viewport: &ViewportSignals,
    canvas_dimensions: leptos::Signal<Option<(f64, f64)>>,
    min_zoom: Option<f64>,
    reset: ViewReset,
) {
    let center = canvas_dimensions.get_untracked().map(|(width, height)| (width / 2.0, height / 2.0, width, height));
    match action {
        UiAction::Pan { dx, dy } => batch(|| {
            viewport.set_pan_offset_x.set(viewport.pan_offset_x.get_untracked() + dx);
            viewport.set_pan_offset_y.set(viewport.pan_offset_y.get_untracked() + dy);
        }),
        UiAction::Zoom { factor } => {
            if let Some((x, y, width, height)) = center {
                apply_normal_zoom(*factor, x, y, viewport, min_zoom, Some((width, height)));
            }
        }
        UiAction::SetTimeScale { factor } => {
            if let Some((x, ..)) = center {
                apply_horizontal_zoom(*factor, x, viewport);
            }
        }
        UiAction::ResetView if reset == ViewReset::Origin => batch(|| {
            viewport.set_zoom_level.set(1.0);
            viewport.set_pan_offset_x.set(0.0);
            viewport.set_pan_offset_y.set(0.0);
            if let Some((_, set_zoom_level_x)) = viewport.zoom_level_x {
                set_zoom_level_x.set(1.0);
            }
        }),
        _ => {}
    }
}

/// Run pan, zoom, time-scale and reset actions on this canvas, and report
/// its viewport in the window's UI state.
pub fn setup_view_actions(
    viewport: &ViewportSignals,
    canvas_dimensions: leptos::Signal<Option<(f64, f64)>>,
    min_zoom: Option<f64>,
    reset: ViewReset,
) {
    let actions_viewport = *viewport;
    crate::ui_dispatch::subscribe(move |action| {
        apply_view_action(action, &actions_viewport, canvas_dimensions, min_zoom, reset);
    });
    let report_viewport = *viewport;
    create_effect(move |_| {
        let report = ViewportReport {
            zoom: report_viewport.zoom_level.get(),
            time_scale: report_viewport.zoom_level_x.map(|(zoom_x, _)| zoom_x.get()),
            pan_x: report_viewport.pan_offset_x.get(),
            pan_y: report_viewport.pan_offset_y.get(),
        };
        crate::ui_dispatch::update_state(|state| state.viewport = Some(report));
    });
}

/// Keyboard shortcuts of a canvas in a view of `scope`: held keys pan, the
/// other view shortcuts run their [`UiAction`].
#[allow(clippy::too_many_arguments)]
pub fn setup_keyboard_listeners(
    set_space_pressed: WriteSignal<bool>,
    set_w_pressed: WriteSignal<bool>,
    set_a_pressed: WriteSignal<bool>,
    set_s_pressed: WriteSignal<bool>,
    set_d_pressed: WriteSignal<bool>,
    viewport: &ViewportSignals,
    scope: ShortcutScope,
    user_settings: ReadSignal<UserSettings>,
    is_capturing_shortcut: ReadSignal<bool>,
) {
    let viewport_for_keyup = *viewport;

    leptos::leptos_dom::helpers::window_event_listener(leptos::ev::keydown, move |ev| {
        // Don't handle shortcuts when capturing in the shortcuts editor
        if is_capturing_shortcut.get() {
            return;
        }

        if ev.repeat() {
            return;
        }

        // Don't handle keyboard shortcuts when typing in input fields
        let Some(target) = ev.target() else { return };
        let Ok(element) = target.dyn_into::<web_sys::HtmlElement>() else { return };
        let tag_name = element.tag_name().to_lowercase();
        if tag_name == "input" || tag_name == "textarea" {
            return;
        }

        // Look up what action this key combination maps to
        let shortcuts = user_settings.get().keyboard_shortcuts;
        let Some(action) = shortcuts.find_action(
            &ev.code(),
            ev.ctrl_key(),
            ev.shift_key(),
            ev.alt_key(),
            ev.meta_key(),
            scope,
        ) else {
            return;
        };

        match action {
            "pan_toggle" => {
                ev.prevent_default();
                set_space_pressed.set(true);
            }
            "pan_up" => set_w_pressed.set(true),
            "pan_left" => set_a_pressed.set(true),
            "pan_down" => set_s_pressed.set(true),
            "pan_right" => set_d_pressed.set(true),
            other => {
                if let Some(view_action) = view_shortcut_action(other) {
                    ev.prevent_default();
                    crate::ui_dispatch::run(view_action);
                }
            }
        }
    });

    leptos::leptos_dom::helpers::window_event_listener(leptos::ev::keyup, move |ev| {
        // Don't handle keyboard shortcuts when typing in input fields
        let Some(target) = ev.target() else { return };
        let Ok(element) = target.dyn_into::<web_sys::HtmlElement>() else { return };
        let tag_name = element.tag_name().to_lowercase();
        if tag_name == "input" || tag_name == "textarea" {
            return;
        }

        // Look up what action this key combination maps to
        let shortcuts = user_settings.get().keyboard_shortcuts;
        let action = shortcuts.find_action(
            &ev.code(),
            ev.ctrl_key(),
            ev.shift_key(),
            ev.alt_key(),
            ev.meta_key(),
            scope,
        );

        match action {
            Some("pan_toggle") => {
                set_space_pressed.set(false);
                handle_pan_end(&viewport_for_keyup);
            }
            Some("pan_up") => set_w_pressed.set(false),
            Some("pan_left") => set_a_pressed.set(false),
            Some("pan_down") => set_s_pressed.set(false),
            Some("pan_right") => set_d_pressed.set(false),
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fitted_view_shows_the_whole_network_centred() {
        // A network 6,400 x 15,900 units on a 1,200 x 800 canvas.
        let bounds = (100.0, 200.0, 6_500.0, 16_100.0);
        let (zoom, pan_x, pan_y) = fit_view(bounds, (1_200.0, 800.0), 0.01);
        assert!((zoom - 800.0 * FIT_FILL / 15_900.0).abs() < 1e-12, "the height decides");
        let screen = |x: f64, y: f64| (x * zoom + pan_x, y * zoom + pan_y);
        let (left, top) = screen(bounds.0, bounds.1);
        let (right, bottom) = screen(bounds.2, bounds.3);
        assert!(left >= 0.0 && right <= 1_200.0 && top >= 0.0 && bottom <= 800.0);
        assert!(((left + right) / 2.0 - 600.0).abs() < 1e-9 && ((top + bottom) / 2.0 - 400.0).abs() < 1e-9);
    }

    #[test]
    fn a_fitted_view_keeps_to_the_zoom_limits() {
        let (zoom, ..) = fit_view((0.0, 0.0, 1e9, 1e9), (1_000.0, 1_000.0), 0.01);
        assert!((zoom - 0.01).abs() < f64::EPSILON);
        let (zoom, ..) = fit_view((5.0, 5.0, 5.0, 5.0), (1_000.0, 1_000.0), 0.01);
        assert!((zoom - MAX_ZOOM).abs() < f64::EPSILON, "one point zooms all the way in");
    }
}
