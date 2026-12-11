use tauri::menu::{CheckMenuItem, CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder, SubmenuBuilder};

pub const CHECK_UPDATES_ID: &str = "check_updates";
pub const AGENT_API_ID: &str = "agent_api";

/// Build the app menu. Returns the "Agent API" checkbox so its state can follow
/// the server.
pub fn setup(app: &tauri::AppHandle, agent_api_enabled: bool) -> tauri::Result<CheckMenuItem<tauri::Wry>> {
    let agent_api_item = CheckMenuItemBuilder::new("Agent API")
        .id(AGENT_API_ID)
        .checked(agent_api_enabled)
        .build(app)?;
    let app_submenu = SubmenuBuilder::new(app, "RailGraph")
        .about(None)
        .separator()
        .item(
            &MenuItemBuilder::new("Check for Updates...")
                .id(CHECK_UPDATES_ID)
                .build(app)?,
        )
        .item(&agent_api_item)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;

    let edit_submenu = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;

    let window_submenu = SubmenuBuilder::new(app, "Window")
        .minimize()
        .separator()
        .close_window()
        .build()?;

    let menu = MenuBuilder::new(app)
        .items(&[&app_submenu, &edit_submenu, &window_submenu])
        .build()?;

    app.set_menu(menu)?;
    Ok(agent_api_item)
}
