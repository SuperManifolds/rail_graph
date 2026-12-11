use crate::components::confirmation_dialog::ConfirmationDialog;
use crate::components::text_input_dialog::TextInputDialog;
use crate::models::ProjectMetadata;
use crate::tauri_bridge::TrashEntry;
use crate::{storage, storage::format_bytes, tauri_bridge};
use crate::window_protocol::{ProjectManagerInit, ProjectManagerResult};
use leptos::{
    component, create_effect, create_signal, view, IntoView, Signal, SignalGet, SignalSet,
    WriteSignal,
};
use railgraph_core::ops::{Op, ProjectOp};
use std::rc::Rc;

/// File type of saved projects.
const PROJECT_EXTENSION: &str = "rgproject";

fn emit_result(session: &str, result: &ProjectManagerResult) {
    let json = serde_json::to_string(result).unwrap_or_default();
    let event_name = format!("result:{session}");
    leptos::spawn_local(async move {
        let _ = tauri_bridge::emit_event(&event_name, &json).await;
    });
}

/// Run a project op; on success call `on_done`, on failure show `failure`
/// and the error.
fn run_project_op(
    op: ProjectOp,
    failure: &'static str,
    set_error: WriteSignal<Option<String>>,
    on_done: impl FnOnce() + 'static,
) {
    crate::state_sync::dispatch_with(vec![Op::Project(op)], failure, move |result| match result {
        Ok(_) => on_done(),
        Err(e) => set_error.set(Some(format!("{failure}: {e}"))),
    });
}

/// Ask where to save the project, then write it there.
async fn export_project(id: String, name: String, set_error: WriteSignal<Option<String>>) {
    let file_name = storage::create_export_filename(&name);
    let path = match tauri_bridge::pick_save_file("Export project", &file_name, &[PROJECT_EXTENSION]).await {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(e) => {
            set_error.set(Some(format!("Failed to export project: {e}")));
            return;
        }
    };
    run_project_op(ProjectOp::ExportProjectFile { id, path }, "Failed to export project", set_error, || {});
}

/// Ask for a `.rgproject` file and add it to the saved projects.
async fn import_project(set_error: WriteSignal<Option<String>>, on_done: impl FnOnce() + 'static) {
    let path = match tauri_bridge::pick_open_file("Import project", &[PROJECT_EXTENSION]).await {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(e) => {
            set_error.set(Some(format!("Failed to import project: {e}")));
            return;
        }
    };
    run_project_op(ProjectOp::ImportProjectFile { path }, "Failed to import project", set_error, on_done);
}

/// Deleted projects with a Restore button each.
#[component]
fn TrashList(
    trash: Signal<Vec<TrashEntry>>,
    on_restore: impl Fn(String) + Copy + 'static,
) -> impl IntoView {
    view! {
        <section class="project-list">
            <header class="project-list-header">
                <div class="project-list-col-name">"Trash"</div>
                <div class="project-list-col-date">"Deleted"</div>
                <div class="project-list-col-actions">"Actions"</div>
            </header>
            {move || {
                let entries = trash.get();
                if entries.is_empty() {
                    return view! {
                        <div class="project-list-empty">"The trash is empty. Deleted projects stay here for 30 days."</div>
                    }.into_view();
                }
                entries.into_iter().map(|entry| {
                    let date = crate::time_ext::format_rfc3339_local(&entry.deleted_at);
                    let restore_entry = entry.entry.clone();
                    view! {
                        <div class="project-list-row">
                            <div class="project-list-col-name">
                                <span class="project-name">{entry.name}</span>
                            </div>
                            <div class="project-list-col-date">{date}</div>
                            <div class="project-list-col-actions">
                                <button
                                    class="action-button"
                                    on:click=move |_| on_restore(restore_entry.clone())
                                    title="Restore project"
                                >
                                    <i class="fa-solid fa-trash-arrow-up"></i>
                                </button>
                            </div>
                        </div>
                    }
                }).collect::<Vec<_>>().into_view()
            }}
        </section>
    }
}

#[component]
#[allow(clippy::too_many_lines)]
#[must_use]
pub fn ProjectManagerChild(init: ProjectManagerInit, session: String) -> impl IntoView {
    let current_project_id = init.current_project_id;

    let (projects, set_projects) = create_signal(Vec::<ProjectMetadata>::new());
    let (trash, set_trash) = create_signal(Vec::<TrashEntry>::new());
    let (error_message, set_error_message) = create_signal(None::<String>);
    let (storage_warning, set_storage_warning) = create_signal(None::<String>);
    let (storage_quota, set_storage_quota) = create_signal(None::<(u64, u64)>);

    // Confirmation dialog state
    let (show_delete_confirm, set_show_delete_confirm) = create_signal(false);
    let (delete_target_id, set_delete_target_id) = create_signal(None::<String>);
    let (delete_target_name, set_delete_target_name) = create_signal(String::new());

    // Save As dialog state
    let (show_save_as_dialog, set_show_save_as_dialog) = create_signal(false);
    let (save_as_name, set_save_as_name) = create_signal(String::new());

    // New Project dialog state
    let (show_new_project_dialog, set_show_new_project_dialog) = create_signal(false);
    let (new_project_name, set_new_project_name) = create_signal(String::new());

    // Load the saved projects and the trash
    let load_projects = move || {
        leptos::spawn_local(async move {
            match tauri_bridge::list_projects().await {
                Ok(loaded) => set_projects.set(loaded),
                Err(e) => set_error_message.set(Some(format!("Failed to load projects: {e}"))),
            }
            match tauri_bridge::list_trash().await {
                Ok(entries) => set_trash.set(entries),
                Err(e) => set_error_message.set(Some(format!("Failed to load the trash: {e}"))),
            }
        });
    };

    // Auto-load on mount
    create_effect(move |ran_once: Option<bool>| {
        if ran_once.is_none() {
            load_projects();
            set_storage_quota.set(None);
            set_storage_warning.set(None);
        }
        true
    });

    // Opening a project closes the Project Manager.
    let session_for_open = session.clone();
    let opened = move || emit_result(&session_for_open, &ProjectManagerResult::Opened);

    // Load project action
    let open_for_load = opened.clone();
    let load_project_action = Rc::new(move |project_id: String| {
        let open = open_for_load.clone();
        run_project_op(ProjectOp::Load { id: project_id }, "Failed to load project", set_error_message, open);
    });

    // Duplicate project action
    let duplicate_project_action = move |project_id: String, project_name: String| {
        let op = ProjectOp::Duplicate { id: project_id, name: format!("{project_name} (Copy)") };
        run_project_op(op, "Failed to duplicate project", set_error_message, load_projects);
    };

    // Export project action
    let export_project_action = move |project_id: String, project_name: String| {
        leptos::spawn_local(export_project(project_id, project_name, set_error_message));
    };

    // Confirm delete: the project moves to the trash
    let confirm_delete = Rc::new(move || {
        if let Some(id) = delete_target_id.get() {
            run_project_op(ProjectOp::DeleteProject { id }, "Failed to delete project", set_error_message, move || {
                set_show_delete_confirm.set(false);
                load_projects();
            });
        }
    });

    let cancel_delete = Rc::new(move || {
        set_show_delete_confirm.set(false);
        set_delete_target_id.set(None);
    });

    let restore_action = move |entry: String| {
        run_project_op(ProjectOp::RestoreFromTrash { entry }, "Failed to restore project", set_error_message, load_projects);
    };

    // New project
    let open_for_new = opened.clone();
    let handle_new_project = Rc::new(move || {
        let name = new_project_name.get().trim().to_string();
        if name.is_empty() {
            set_error_message.set(Some("Project name cannot be empty".to_string()));
            return;
        }
        run_project_op(ProjectOp::New { name }, "Failed to create project", set_error_message, open_for_new.clone());
        set_show_new_project_dialog.set(false);
        set_new_project_name.set(String::new());
    });

    let cancel_new_project = Rc::new(move || {
        set_show_new_project_dialog.set(false);
        set_new_project_name.set(String::new());
    });

    // Save As: the backend copies its project under the new name and switches to it
    let open_for_save_as = opened;
    let handle_save_as = Rc::new(move || {
        let name = save_as_name.get().trim().to_string();
        if name.is_empty() {
            set_error_message.set(Some("Project name cannot be empty".to_string()));
            return;
        }
        run_project_op(ProjectOp::SaveAs { name }, "Failed to save project", set_error_message, open_for_save_as.clone());
        set_show_save_as_dialog.set(false);
        set_save_as_name.set(String::new());
    });

    let cancel_save_as = Rc::new(move || {
        set_show_save_as_dialog.set(false);
        set_save_as_name.set(String::new());
    });

    let current_project_id_for_rows = current_project_id.clone();
    let load_project_for_rows = load_project_action.clone();

    view! {
        <div class="project-manager">
            {move || error_message.get().map(|msg| view! {
                <div class="error-banner">
                    <i class="fa-solid fa-exclamation-triangle"></i>
                    " "
                    {msg}
                    <button
                        class="error-close"
                        on:click=move |_| set_error_message.set(None)
                    >
                        "x"
                    </button>
                </div>
            })}

            {move || storage_warning.get().map(|msg| view! {
                <div class="storage-warning-banner">
                    <i class="fa-solid fa-database"></i>
                    " "
                    {msg}
                    <button
                        class="error-close"
                        on:click=move |_| set_storage_warning.set(None)
                    >
                        "x"
                    </button>
                </div>
            })}

            <div class="project-manager-actions">
                <button
                    class="primary"
                    on:click=move |_| set_show_new_project_dialog.set(true)
                >
                    <i class="fa-solid fa-file"></i>
                    " New Project"
                </button>
                <button
                    on:click=move |_| set_show_save_as_dialog.set(true)
                >
                    <i class="fa-solid fa-floppy-disk"></i>
                    " Save As"
                </button>
                <button
                    on:click=move |_| leptos::spawn_local(import_project(set_error_message, load_projects))
                >
                    <i class="fa-solid fa-upload"></i>
                    " Import Project"
                </button>
            </div>

            <div class="project-list">
                <div class="project-list-header">
                    <div class="project-list-col-name">"Name"</div>
                    <div class="project-list-col-date">"Last Modified"</div>
                    <div class="project-list-col-actions">"Actions"</div>
                </div>
                {move || {
                    let project_list = projects.get();
                    let current_id = current_project_id_for_rows.clone();
                    let load_action = load_project_for_rows.clone();
                    if project_list.is_empty() {
                        view! {
                            <div class="project-list-empty">
                                "No saved projects."
                            </div>
                        }.into_view()
                    } else {
                        project_list.into_iter().map(|metadata| {
                            let is_active = metadata.id == current_id;
                            let project_id = Rc::new(metadata.id.clone());
                            let project_name = Rc::new(metadata.name.clone());

                            let date_str = crate::time_ext::format_rfc3339_local(&metadata.updated_at);

                            let row_class = if is_active {
                                "project-list-row active"
                            } else {
                                "project-list-row"
                            };

                            let project_id_for_load = Rc::clone(&project_id);
                            let load_action_for_row = load_action.clone();
                            let project_id_for_dup = Rc::clone(&project_id);
                            let project_name_for_dup = Rc::clone(&project_name);
                            let project_id_for_export = Rc::clone(&project_id);
                            let project_name_for_export = Rc::clone(&project_name);
                            let project_id_for_delete = Rc::clone(&project_id);
                            let project_name_for_delete = Rc::clone(&project_name);

                            view! {
                                <div class=row_class>
                                    <div class="project-list-col-name">
                                        <span class="project-name">
                                            {(*project_name).clone()}
                                        </span>
                                    </div>
                                    <div class="project-list-col-date">{date_str}</div>
                                    <div class="project-list-col-actions">
                                        <button
                                            class="action-button"
                                            on:click=move |_| {
                                                load_action_for_row((*project_id_for_load).clone());
                                            }
                                            title="Load project"
                                            prop:disabled=is_active
                                        >
                                            <i class="fa-solid fa-folder-open"></i>
                                        </button>
                                        <button
                                            class="action-button"
                                            on:click=move |_| {
                                                duplicate_project_action(
                                                    (*project_id_for_dup).clone(),
                                                    (*project_name_for_dup).clone(),
                                                );
                                            }
                                            title="Duplicate project"
                                        >
                                            <i class="fa-solid fa-copy"></i>
                                        </button>
                                        <button
                                            class="action-button"
                                            on:click=move |_| {
                                                export_project_action(
                                                    (*project_id_for_export).clone(),
                                                    (*project_name_for_export).clone(),
                                                );
                                            }
                                            title="Export project"
                                        >
                                            <i class="fa-solid fa-download"></i>
                                        </button>
                                        <button
                                            class="action-button danger"
                                            on:click=move |_| {
                                                set_delete_target_id.set(Some((*project_id_for_delete).clone()));
                                                set_delete_target_name.set((*project_name_for_delete).clone());
                                                set_show_delete_confirm.set(true);
                                            }
                                            title={if is_active { "Cannot delete active project" } else { "Delete project" }}
                                            prop:disabled=is_active
                                        >
                                            <i class="fa-solid fa-trash"></i>
                                        </button>
                                    </div>
                                </div>
                            }
                        }).collect::<Vec<_>>().into_view()
                    }
                }}
            </div>

            <TrashList trash=trash.into() on_restore=restore_action />

            {move || storage_quota.get().map(|(used, total)| {
                #[allow(clippy::cast_precision_loss)]
                let usage_percent = (used as f64 / total as f64) * 100.0;
                let used_str = format_bytes(used);
                let total_str = format_bytes(total);

                view! {
                    <div class="storage-meter">
                        <div class="storage-meter-label">
                            <span>"Storage Usage"</span>
                            <span class="storage-meter-stats">{format!("{used_str} / {total_str}")}</span>
                        </div>
                        <div class="storage-meter-bar">
                            <div
                                class="storage-meter-fill"
                                style:width=format!("{usage_percent:.1}%")
                                class:warning={usage_percent > 75.0}
                                class:critical={usage_percent > 90.0}
                            ></div>
                        </div>
                        <div class="storage-meter-percent">{format!("{usage_percent:.0}% used")}</div>
                    </div>
                }
            })}
        </div>

        // New Project Dialog (HTML overlay within child window)
        <TextInputDialog
            is_open=show_new_project_dialog.into()
            title=Signal::derive(|| "New Project".to_string())
            label="Project Name:".to_string()
            value=new_project_name
            set_value=set_new_project_name
            on_confirm=handle_new_project
            on_cancel=cancel_new_project
            confirm_text="Create".to_string()
            cancel_text="Cancel".to_string()
        />

        // Save As Dialog (HTML overlay within child window)
        <TextInputDialog
            is_open=show_save_as_dialog.into()
            title=Signal::derive(|| "Save Project As".to_string())
            label="Project Name:".to_string()
            value=save_as_name
            set_value=set_save_as_name
            on_confirm=handle_save_as
            on_cancel=cancel_save_as
            confirm_text="Save".to_string()
            cancel_text="Cancel".to_string()
        />

        // Delete Confirmation Dialog (HTML overlay within child window)
        <ConfirmationDialog
            is_open=show_delete_confirm.into()
            title=Signal::derive(|| "Delete Project".to_string())
            message=Signal::derive(move || format!("Delete '{}'? It stays in the trash for 30 days, where you can restore it.", delete_target_name.get()))
            on_confirm=confirm_delete
            on_cancel=cancel_delete
            confirm_text="Delete".to_string()
            cancel_text="Cancel".to_string()
        />
    }
}
