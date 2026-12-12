use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Keyboard shortcut definition
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[allow(clippy::struct_excessive_bools)]
pub struct KeyboardShortcut {
    /// The key code (e.g., `"KeyW"`, `"Equal"`, `"Space"`)
    pub code: String,
    /// Whether Ctrl (or Cmd on Mac) is required
    pub ctrl: bool,
    /// Whether Shift is required
    pub shift: bool,
    /// Whether Alt is required
    pub alt: bool,
    /// Whether Meta (Cmd on Mac) is required
    pub meta: bool,
}

impl KeyboardShortcut {
    /// Create a new keyboard shortcut
    #[must_use]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn new(code: String, ctrl: bool, shift: bool, alt: bool, meta: bool) -> Self {
        Self {
            code,
            ctrl,
            shift,
            alt,
            meta,
        }
    }

    /// Create a shortcut with just a key code (no modifiers)
    #[must_use]
    pub fn key_only(code: &str) -> Self {
        Self::new(code.to_string(), false, false, false, false)
    }

    /// Create a shortcut with Ctrl + Shift + key
    #[must_use]
    pub fn ctrl_shift(code: &str) -> Self {
        Self::new(code.to_string(), true, true, false, false)
    }

    /// Create a shortcut with Cmd (Meta) + Shift + key
    #[must_use]
    pub fn meta_shift(code: &str) -> Self {
        Self::new(code.to_string(), false, true, false, true)
    }

    /// Create an empty/unassigned shortcut (used for shortcuts with no default binding)
    #[must_use]
    pub fn none() -> Self {
        Self::new(String::new(), false, false, false, false)
    }

    /// Format the shortcut for display
    #[must_use]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn format(&self, is_mac: bool, is_windows: bool) -> String {
        let mut parts = Vec::new();

        let (ctrl_name, alt_name, shift_name, meta_name, separator) = match (is_mac, is_windows) {
            (true, _) => ("⌃", "⌥", "⇧", "⌘", ""),
            (false, true) => ("Ctrl", "Alt", "Shift", "Win", "+"),
            (false, false) => ("Ctrl", "Alt", "Shift", "Meta", "+"),
        };

        if self.meta {
            parts.push(meta_name);
        }
        if self.ctrl {
            parts.push(ctrl_name);
        }
        if self.alt {
            parts.push(alt_name);
        }
        if self.shift {
            parts.push(shift_name);
        }

        // Convert key code to display name
        let key_name = self.code_to_display_name();
        parts.push(&key_name);

        parts.join(separator)
    }

    /// Convert a key code to a display name
    fn code_to_display_name(&self) -> String {
        match self.code.as_str() {
            "Space" => "Space".to_string(),
            "Equal" => "=".to_string(),
            "Minus" => "-".to_string(),
            "Comma" => ",".to_string(),
            "Period" => ".".to_string(),
            "Semicolon" => ";".to_string(),
            "Quote" => "'".to_string(),
            "Backquote" => "`".to_string(),
            "Slash" => "/".to_string(),
            "Backslash" => "\\".to_string(),
            "BracketLeft" => "[".to_string(),
            "BracketRight" => "]".to_string(),
            "ArrowUp" => "↑".to_string(),
            "ArrowDown" => "↓".to_string(),
            "ArrowLeft" => "←".to_string(),
            "ArrowRight" => "→".to_string(),
            "NumpadAdd" => "Numpad+".to_string(),
            "NumpadSubtract" => "Numpad-".to_string(),
            "NumpadMultiply" => "Numpad*".to_string(),
            "NumpadDivide" => "Numpad/".to_string(),
            "NumpadDecimal" => "Numpad.".to_string(),
            code if code.starts_with("Key") => code[3..].to_string(),
            code if code.starts_with("Digit") => code[5..].to_string(),
            _ => self.code.clone(),
        }
    }

    /// Check if this shortcut conflicts with another
    #[must_use]
    pub fn conflicts_with(&self, other: &KeyboardShortcut) -> bool {
        self == other
    }

    /// Check if this shortcut is likely to conflict with common browser/OS shortcuts
    #[must_use]
    pub fn is_likely_browser_conflict(&self) -> bool {
        // Common browser shortcuts that should be warned about
        let conflicts = [
            // Ctrl/Cmd + single key
            ("KeyT", true, false, false), // New tab
            ("KeyW", true, false, false), // Close tab
            ("KeyN", true, false, false), // New window
            ("KeyR", true, false, false), // Reload
            ("KeyF", true, false, false), // Find
            ("KeyP", true, false, false), // Print
            ("KeyS", true, false, false), // Save
            ("KeyO", true, false, false), // Open
            ("KeyA", true, false, false), // Select all
            ("KeyC", true, false, false), // Copy
            ("KeyV", true, false, false), // Paste
            ("KeyX", true, false, false), // Cut
            ("KeyZ", true, false, false), // Undo
            ("KeyY", true, false, false), // Redo
        ];

        for (code, ctrl, shift, alt) in conflicts {
            if self.code == code
                && ctrl && (self.ctrl || self.meta)
                && self.shift == shift
                && self.alt == alt
            {
                return true;
            }
        }

        false
    }
}

/// Shortcut category
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutCategory {
    Navigation,
    Infrastructure,
    Project,
}

impl ShortcutCategory {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            ShortcutCategory::Navigation => "Navigation",
            ShortcutCategory::Infrastructure => "Infrastructure",
            ShortcutCategory::Project => "Project",
        }
    }
}

/// Where a shortcut works. Shortcuts of different views may share a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutScope {
    /// Every view.
    Global,
    /// Graph (time-distance) views only.
    GraphView,
    /// The infrastructure view only.
    Infrastructure,
}

impl ShortcutScope {
    /// Whether shortcuts of both scopes can fire in the same view.
    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        self == Self::Global || other == Self::Global || self == other
    }
}

/// Shortcut entry with metadata
pub struct ShortcutEntry {
    pub id: &'static str,
    pub description: &'static str,
    pub category: ShortcutCategory,
    pub scope: ShortcutScope,
    /// What the shortcut does, as a target in `docs/agent-api/actions.md`:
    /// `UiAction::<Variant>`, `<Group>Op::<Variant>` or `tool:<name>`.
    pub target: &'static str,
    pub default_shortcut: KeyboardShortcut,
}

/// Key of the hard-coded new-window shortcut, pressed with Cmd or Ctrl and
/// Shift.
const NEW_WINDOW_KEY_CODE: &str = "KeyN";

/// Whether `shortcut` is the hard-coded new-window shortcut
/// (Cmd/Ctrl+Shift+N).
#[must_use]
pub fn is_new_window_shortcut(shortcut: &KeyboardShortcut) -> bool {
    shortcut.code == NEW_WINDOW_KEY_CODE
        && shortcut.shift
        && (shortcut.ctrl || shortcut.meta)
        && !shortcut.alt
}

/// Why a shortcut cannot be bound to a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebindError {
    /// The key is the hard-coded new-window shortcut, which the app handles
    /// before any other shortcut.
    NewWindowKey,
    /// Ids already bound to the key in the same view.
    Conflicts(Vec<String>),
}

impl std::fmt::Display for RebindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NewWindowKey => {
                write!(f, "Cmd/Ctrl+Shift+N opens a new window and cannot be bound")
            }
            Self::Conflicts(ids) => write!(f, "conflicts with {}", ids.join(", ")),
        }
    }
}

impl std::error::Error for RebindError {}

/// The scope of the shortcut `id`; unknown ids are global.
fn scope_of(id: &str) -> ShortcutScope {
    get_all_shortcut_definitions(false)
        .into_iter()
        .find(|entry| entry.id == id)
        .map_or(ShortcutScope::Global, |entry| entry.scope)
}

/// Get all shortcut definitions
/// TO ADD A NEW SHORTCUT: Just add one entry to this function!
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn get_all_shortcut_definitions(is_mac: bool) -> Vec<ShortcutEntry> {
    let primary_shift = if is_mac {
        KeyboardShortcut::meta_shift
    } else {
        KeyboardShortcut::ctrl_shift
    };

    vec![
        // Navigation
        ShortcutEntry {
            id: "pan_up",
            description: "Pan Up",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::Pan",
            default_shortcut: KeyboardShortcut::key_only("KeyW"),
        },
        ShortcutEntry {
            id: "pan_left",
            description: "Pan Left",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::Pan",
            default_shortcut: KeyboardShortcut::key_only("KeyA"),
        },
        ShortcutEntry {
            id: "pan_down",
            description: "Pan Down",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::Pan",
            default_shortcut: KeyboardShortcut::key_only("KeyS"),
        },
        ShortcutEntry {
            id: "pan_right",
            description: "Pan Right",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::Pan",
            default_shortcut: KeyboardShortcut::key_only("KeyD"),
        },
        ShortcutEntry {
            id: "pan_toggle",
            description: "Toggle Pan Mode",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::Pan",
            default_shortcut: KeyboardShortcut::key_only("Space"),
        },
        ShortcutEntry {
            id: "zoom_in",
            description: "Zoom In",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::Zoom",
            default_shortcut: KeyboardShortcut::key_only("Equal"),
        },
        ShortcutEntry {
            id: "zoom_out",
            description: "Zoom Out",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::Zoom",
            default_shortcut: KeyboardShortcut::key_only("Minus"),
        },
        ShortcutEntry {
            id: "horizontal_scale_increase",
            description: "Horizontal Scale Increase",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::GraphView,
            target: "UiAction::SetTimeScale",
            default_shortcut: KeyboardShortcut::key_only("BracketRight"),
        },
        ShortcutEntry {
            id: "horizontal_scale_decrease",
            description: "Horizontal Scale Decrease",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::GraphView,
            target: "UiAction::SetTimeScale",
            default_shortcut: KeyboardShortcut::key_only("BracketLeft"),
        },
        ShortcutEntry {
            id: "reset_view",
            description: "Reset View",
            category: ShortcutCategory::Navigation,
            scope: ShortcutScope::Global,
            target: "UiAction::ResetView",
            default_shortcut: KeyboardShortcut::key_only("KeyR"),
        },
        // Infrastructure
        ShortcutEntry {
            id: "add_station",
            description: "Add Station",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Global,
            target: "UiAction::OpenAddStation",
            default_shortcut: primary_shift("KeyS"),
        },
        ShortcutEntry {
            id: "add_track",
            description: "Add Track",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Global,
            target: "UiAction::SetEditMode",
            default_shortcut: primary_shift("KeyT"),
        },
        ShortcutEntry {
            id: "add_junction",
            description: "Add Junction",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Global,
            target: "UiAction::SetEditMode",
            default_shortcut: primary_shift("KeyJ"),
        },
        ShortcutEntry {
            id: "create_view",
            description: "Create View",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Global,
            target: "UiAction::SetEditMode",
            default_shortcut: primary_shift("KeyV"),
        },
        // Multi-select
        ShortcutEntry {
            id: "multi_select_rotate_cw",
            description: "Rotate Selected Clockwise",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "LayoutOp::RotateNodes",
            default_shortcut: KeyboardShortcut::key_only("Period"),
        },
        ShortcutEntry {
            id: "multi_select_rotate_ccw",
            description: "Rotate Selected Counter-Clockwise",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "LayoutOp::RotateNodes",
            default_shortcut: KeyboardShortcut::key_only("Comma"),
        },
        ShortcutEntry {
            id: "multi_select_align",
            description: "Align Selected Stations",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "LayoutOp::AlignNodes",
            default_shortcut: KeyboardShortcut::key_only("Slash"),
        },
        ShortcutEntry {
            id: "multi_select_increase_spacing",
            description: "Increase Spacing Between Selected",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "LayoutOp::AdjustSpacing",
            default_shortcut: KeyboardShortcut::key_only("BracketRight"),
        },
        ShortcutEntry {
            id: "multi_select_decrease_spacing",
            description: "Decrease Spacing Between Selected",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "LayoutOp::AdjustSpacing",
            default_shortcut: KeyboardShortcut::key_only("BracketLeft"),
        },
        ShortcutEntry {
            id: "multi_select_delete",
            description: "Delete Selected Stations",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "InfraOp::DeleteNodes",
            default_shortcut: KeyboardShortcut::key_only("Backspace"),
        },
        ShortcutEntry {
            id: "multi_select_add_platform",
            description: "Add Platform to Selected",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "InfraOp::AddPlatformToNodes",
            default_shortcut: KeyboardShortcut::none(),
        },
        ShortcutEntry {
            id: "multi_select_remove_platform",
            description: "Remove Platform from Selected",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "InfraOp::RemovePlatformFromNodes",
            default_shortcut: KeyboardShortcut::none(),
        },
        ShortcutEntry {
            id: "multi_select_add_track",
            description: "Add Track Between Selected",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "InfraOp::AddTrackBetween",
            default_shortcut: KeyboardShortcut::none(),
        },
        ShortcutEntry {
            id: "multi_select_remove_track",
            description: "Remove Track Between Selected",
            category: ShortcutCategory::Infrastructure,
            scope: ShortcutScope::Infrastructure,
            target: "InfraOp::RemoveTrackBetween",
            default_shortcut: KeyboardShortcut::none(),
        },
        // Project
        ShortcutEntry {
            id: "manage_projects",
            description: "Manage Projects",
            category: ShortcutCategory::Project,
            scope: ShortcutScope::Global,
            target: "UiAction::OpenProjectManager",
            default_shortcut: primary_shift("KeyM"),
        },
        ShortcutEntry {
            id: "create_line",
            description: "Create Line",
            category: ShortcutCategory::Project,
            scope: ShortcutScope::Global,
            target: "LineOp::CreateLine",
            default_shortcut: primary_shift("KeyL"),
        },
        ShortcutEntry {
            id: "import_data",
            description: "Import Data",
            category: ShortcutCategory::Project,
            scope: ShortcutScope::Global,
            target: "ImportOp::ImportNimby",
            default_shortcut: primary_shift("KeyO"),
        },
        ShortcutEntry {
            id: "open_settings",
            description: "Open Settings",
            category: ShortcutCategory::Project,
            scope: ShortcutScope::Global,
            target: "UiAction::OpenSettings",
            default_shortcut: KeyboardShortcut::new("Comma".to_string(), true, false, false, false),
        },
        ShortcutEntry {
            id: "undo",
            description: "Undo",
            category: ShortcutCategory::Project,
            scope: ShortcutScope::Global,
            target: "tool:undo",
            default_shortcut: if is_mac {
                KeyboardShortcut::new("KeyZ".to_string(), false, false, false, true)
            } else {
                KeyboardShortcut::new("KeyZ".to_string(), true, false, false, false)
            },
        },
        ShortcutEntry {
            id: "redo",
            description: "Redo",
            category: ShortcutCategory::Project,
            scope: ShortcutScope::Global,
            target: "tool:redo",
            default_shortcut: if is_mac {
                KeyboardShortcut::new("KeyZ".to_string(), false, true, false, true)
            } else {
                KeyboardShortcut::new("KeyY".to_string(), true, false, false, false)
            },
        },
    ]
}

/// Shortcut metadata (description and category)
#[derive(Debug, Clone)]
pub struct ShortcutMetadata {
    pub description: &'static str,
    pub category: ShortcutCategory,
}

/// All available keyboard shortcuts
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeyboardShortcuts {
    pub shortcuts: HashMap<String, Option<KeyboardShortcut>>,
    /// Ids by key, sorted. Shortcuts of different views share a key.
    #[serde(skip)]
    index: HashMap<KeyboardShortcut, Vec<String>>,
}

// Custom Deserialize implementation to rebuild index after deserialization
impl<'de> Deserialize<'de> for KeyboardShortcuts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct KeyboardShortcutsHelper {
            shortcuts: HashMap<String, Option<KeyboardShortcut>>,
        }

        let helper = KeyboardShortcutsHelper::deserialize(deserializer)?;
        let mut instance = KeyboardShortcuts {
            shortcuts: helper.shortcuts,
            index: HashMap::new(),
        };
        instance.rebuild_index();
        Ok(instance)
    }
}

impl KeyboardShortcuts {
    /// Get the default keyboard shortcuts for the given platform
    #[must_use]
    pub fn default_shortcuts_for_platform(is_mac: bool) -> Self {
        let shortcuts = get_all_shortcut_definitions(is_mac)
            .into_iter()
            .map(|entry| (entry.id.to_string(), Some(entry.default_shortcut)))
            .collect();

        let mut instance = Self {
            shortcuts,
            index: HashMap::new(),
        };
        instance.rebuild_index();
        instance
    }

    /// Rebuild the inverted index for fast lookups
    fn rebuild_index(&mut self) {
        self.index.clear();
        for (id, shortcut_opt) in &self.shortcuts {
            if let Some(shortcut) = shortcut_opt {
                self.index.entry(shortcut.clone()).or_default().push(id.clone());
            }
        }
        for ids in self.index.values_mut() {
            ids.sort_unstable();
        }
    }

    /// Get metadata for all shortcuts
    #[must_use]
    pub fn get_all_metadata(is_mac: bool) -> HashMap<String, ShortcutMetadata> {
        get_all_shortcut_definitions(is_mac)
            .into_iter()
            .map(|entry| {
                (
                    entry.id.to_string(),
                    ShortcutMetadata {
                        description: entry.description,
                        category: entry.category,
                    },
                )
            })
            .collect()
    }

    /// Get all shortcuts in the order they were defined, grouped by category
    #[must_use]
    pub fn get_all_ordered(is_mac: bool) -> HashMap<ShortcutCategory, Vec<(String, ShortcutMetadata)>> {
        let mut grouped: HashMap<ShortcutCategory, Vec<(String, ShortcutMetadata)>> = HashMap::new();

        for entry in get_all_shortcut_definitions(is_mac) {
            grouped.entry(entry.category)
                .or_default()
                .push((
                    entry.id.to_string(),
                    ShortcutMetadata {
                        description: entry.description,
                        category: entry.category,
                    },
                ));
        }

        grouped
    }

    /// Get a shortcut by ID
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&KeyboardShortcut> {
        self.shortcuts.get(id).and_then(|opt| opt.as_ref())
    }

    /// Set a shortcut by ID and rebuild the index
    pub fn set(&mut self, id: &str, shortcut: Option<KeyboardShortcut>) {
        self.shortcuts.insert(id.to_string(), shortcut);
        self.rebuild_index();
    }

    /// Find which action the given keyboard event triggers in a view of
    /// `scope` (O(1) lookup): the id bound to the key whose scope overlaps
    /// `scope`.
    #[must_use]
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn find_action(
        &self,
        code: &str,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
        scope: ShortcutScope,
    ) -> Option<&str> {
        let shortcut = KeyboardShortcut::new(code.to_string(), ctrl, shift, alt, meta);
        self.index
            .get(&shortcut)?
            .iter()
            .find(|id| scope_of(id).overlaps(scope))
            .map(String::as_str)
    }

    /// Ids bound to `new_shortcut` that would fire in the same view as
    /// `exclude_id` (every bound id when `exclude_id` is `None`), other than
    /// `exclude_id` itself.
    #[must_use]
    pub fn check_conflicts(&self, new_shortcut: &KeyboardShortcut, exclude_id: Option<&str>) -> Vec<String> {
        let scope = exclude_id.map_or(ShortcutScope::Global, scope_of);
        self.index
            .get(new_shortcut)
            .into_iter()
            .flatten()
            .filter(|id| Some(id.as_str()) != exclude_id && scope_of(id).overlaps(scope))
            .cloned()
            .collect()
    }

    /// Whether `id` can be bound to `shortcut`.
    ///
    /// # Errors
    /// `NewWindowKey` for the new-window shortcut, else `Conflicts` with the
    /// ids already bound to `shortcut` in the same view.
    pub fn check_rebind(&self, id: &str, shortcut: &KeyboardShortcut) -> Result<(), RebindError> {
        if is_new_window_shortcut(shortcut) {
            return Err(RebindError::NewWindowKey);
        }
        let conflicts = self.check_conflicts(shortcut, Some(id));
        if conflicts.is_empty() {
            Ok(())
        } else {
            Err(RebindError::Conflicts(conflicts))
        }
    }

    /// Bind `id` to `shortcut`.
    ///
    /// # Errors
    /// Why `shortcut` cannot be bound (see [`Self::check_rebind`]); nothing
    /// changes.
    pub fn rebind(&mut self, id: &str, shortcut: KeyboardShortcut) -> Result<(), RebindError> {
        self.check_rebind(id, &shortcut)?;
        self.set(id, Some(shortcut));
        Ok(())
    }

    /// Put `id` back on its default key. Returns false for an unknown id.
    pub fn reset(&mut self, id: &str, is_mac: bool) -> bool {
        let defaults = Self::default_shortcuts_for_platform(is_mac);
        let Some(default_shortcut) = defaults.shortcuts.get(id) else {
            return false;
        };
        self.set(id, default_shortcut.clone());
        true
    }

    /// Merge in any new shortcuts from defaults that aren't in the current settings
    /// This is used for migrating settings when new shortcuts are added to the codebase.
    /// A saved binding on the new-window key (Create View's old default),
    /// which that key always overrides, goes back to its default.
    pub fn merge_with_defaults(&mut self, is_mac: bool) {
        let defaults = Self::default_shortcuts_for_platform(is_mac);
        let mut needs_rebuild = false;

        for (id, default_shortcut) in defaults.shortcuts {
            match self.shortcuts.entry(id) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(default_shortcut);
                    needs_rebuild = true;
                }
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if e.get().as_ref().is_some_and(is_new_window_shortcut) {
                        e.insert(default_shortcut);
                        needs_rebuild = true;
                    }
                }
            }
        }

        if needs_rebuild {
            self.rebuild_index();
        }
    }
}

impl Default for KeyboardShortcuts {
    fn default() -> Self {
        Self::default_shortcuts_for_platform(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLATFORMS: [bool; 2] = [true, false];

    fn shortcut_of(shortcuts: &KeyboardShortcuts, id: &str) -> KeyboardShortcut {
        shortcuts.get(id).cloned().expect("bound by default")
    }

    #[test]
    fn create_view_is_cmd_shift_v_and_leaves_cmd_shift_n_to_new_window() {
        for is_mac in PLATFORMS {
            let shortcuts = KeyboardShortcuts::default_shortcuts_for_platform(is_mac);
            let create_view = shortcut_of(&shortcuts, "create_view");
            assert_eq!(create_view.code, "KeyV");
            assert!(create_view.shift && (create_view.ctrl || create_view.meta));
            assert!(shortcuts
                .shortcuts
                .values()
                .flatten()
                .all(|shortcut| !is_new_window_shortcut(shortcut)));
        }
    }

    #[test]
    fn brackets_pick_the_shortcut_of_the_active_view() {
        let shortcuts = KeyboardShortcuts::default_shortcuts_for_platform(false);
        let find = |code, scope| shortcuts.find_action(code, false, false, false, false, scope);
        assert_eq!(
            find("BracketRight", ShortcutScope::GraphView),
            Some("horizontal_scale_increase")
        );
        assert_eq!(
            find("BracketRight", ShortcutScope::Infrastructure),
            Some("multi_select_increase_spacing")
        );
        assert_eq!(
            find("BracketLeft", ShortcutScope::GraphView),
            Some("horizontal_scale_decrease")
        );
        assert_eq!(
            find("BracketLeft", ShortcutScope::Infrastructure),
            Some("multi_select_decrease_spacing")
        );
        assert_eq!(find("KeyR", ShortcutScope::Infrastructure), Some("reset_view"));
        assert_eq!(find("Period", ShortcutScope::GraphView), None);
    }

    #[test]
    fn conflicts_count_only_shortcuts_of_overlapping_views() {
        let mut shortcuts = KeyboardShortcuts::default_shortcuts_for_platform(false);
        let bracket = KeyboardShortcut::key_only("BracketRight");
        assert_eq!(
            shortcuts.check_conflicts(&bracket, Some("horizontal_scale_increase")),
            Vec::<String>::new()
        );
        assert_eq!(
            shortcuts.check_conflicts(&bracket, Some("zoom_in")).len(),
            2,
            "a global shortcut clashes with both views"
        );
        let reset_key = KeyboardShortcut::key_only("KeyR");
        assert_eq!(
            shortcuts.rebind("zoom_in", reset_key),
            Err(RebindError::Conflicts(vec!["reset_view".to_string()]))
        );
        let free_key = KeyboardShortcut::key_only("KeyQ");
        assert_eq!(shortcuts.rebind("zoom_in", free_key.clone()), Ok(()));
        assert_eq!(
            shortcuts.find_action("KeyQ", false, false, false, false, ShortcutScope::GraphView),
            Some("zoom_in")
        );
        assert!(shortcuts.reset("zoom_in", false));
        assert_eq!(shortcuts.get("zoom_in"), Some(&KeyboardShortcut::key_only("Equal")));
        assert!(!shortcuts.reset("no_such_shortcut", false));
    }

    #[test]
    fn the_new_window_key_cannot_be_bound() {
        let mut shortcuts = KeyboardShortcuts::default_shortcuts_for_platform(true);
        let before = shortcuts.get("zoom_in").cloned();
        for key in [KeyboardShortcut::meta_shift("KeyN"), KeyboardShortcut::ctrl_shift("KeyN")] {
            assert_eq!(shortcuts.check_rebind("zoom_in", &key), Err(RebindError::NewWindowKey));
            assert_eq!(shortcuts.rebind("zoom_in", key), Err(RebindError::NewWindowKey));
        }
        assert_eq!(shortcuts.get("zoom_in").cloned(), before, "the binding is unchanged");
        let with_alt = KeyboardShortcut::new("KeyN".to_string(), false, true, true, true);
        assert_eq!(shortcuts.rebind("zoom_in", with_alt), Ok(()));
    }

    #[test]
    fn merging_defaults_moves_create_view_off_the_new_window_key() {
        for (is_mac, old_key) in [
            (true, KeyboardShortcut::meta_shift("KeyN")),
            (false, KeyboardShortcut::ctrl_shift("KeyN")),
        ] {
            let mut saved = KeyboardShortcuts::default_shortcuts_for_platform(is_mac);
            saved.set("create_view", Some(old_key));
            saved.set("zoom_in", Some(KeyboardShortcut::key_only("KeyQ")));
            saved.set("add_junction", None);
            saved.shortcuts.remove("redo");
            saved.merge_with_defaults(is_mac);
            let defaults = KeyboardShortcuts::default_shortcuts_for_platform(is_mac);
            assert_eq!(saved.get("create_view"), defaults.get("create_view"));
            assert_eq!(
                saved.find_action("KeyV", !is_mac, true, false, is_mac, ShortcutScope::Global),
                Some("create_view")
            );
            assert_eq!(saved.get("zoom_in"), Some(&KeyboardShortcut::key_only("KeyQ")));
            assert_eq!(saved.get("add_junction"), None, "an unbound shortcut stays unbound");
            assert!(saved.get("redo").is_some(), "missing ids get their default");
        }
    }

    #[test]
    fn deserialized_shortcuts_index_shared_keys() {
        let shortcuts = KeyboardShortcuts::default_shortcuts_for_platform(false);
        let json = serde_json::to_string(&shortcuts).expect("serialize");
        let back: KeyboardShortcuts = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            back.find_action("BracketLeft", false, false, false, false, ShortcutScope::Infrastructure),
            Some("multi_select_decrease_spacing")
        );
    }
}
