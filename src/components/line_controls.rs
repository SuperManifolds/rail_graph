use leptos::{component, view, ReadSignal, IntoView, create_signal, create_memo, create_effect, SignalGet, SignalUpdate, SignalSet, For, Signal, Callback, Callable, SignalWith, SignalGetUntracked, event_target_value};
use crate::models::{Line, LineFolder, TreeItem, build_tree};
use crate::components::line_editor::LineEditor;
use crate::components::confirmation_dialog::ConfirmationDialog;
use crate::components::delete_folder_confirmation::DeleteFolderConfirmation;
use crate::components::edit_folder_dialog::EditFolderDialog;
use crate::components::line_sort_selector::LineSortSelector;
use crate::components::window::Window;
use crate::components::button::Button;
use crate::components::tree_item::{TreeItem, DraggedItem, DropZone};
use std::collections::HashMap;
use std::rc::Rc;
use railgraph_core::ops::{FolderOp, LineOp, ObjectId, Op, Placement, SettingsOp, ViewOp};

/// Send one line op as an undoable step labelled `label`.
pub fn dispatch_line_op(label: &str, op: LineOp) {
    crate::state_sync::dispatch(vec![Op::Line(op)], label);
}

/// Send one folder op as an undoable step labelled `label` (collapse and
/// expand are not undoable).
pub fn dispatch_folder_op(label: &str, op: FolderOp) {
    crate::state_sync::dispatch(vec![Op::Folder(op)], label);
}

fn dragged_id(item: DraggedItem) -> ObjectId {
    match item {
        DraggedItem::Line(id) => ObjectId::Line(id),
        DraggedItem::Folder(id) => ObjectId::Folder(id),
    }
}

/// A drag in the line list starts manual order, even if the drop is
/// cancelled. Not undoable.
pub fn start_manual_sort() {
    let op = Op::Settings(SettingsOp::StartManualSort);
    crate::state_sync::dispatch(vec![op], "Manual line order");
}

/// Move a dragged line or folder into a folder. A folder dropped on itself
/// stays where it is.
pub fn drop_into_folder(dragged: DraggedItem, folder_id: uuid::Uuid) {
    if dragged == DraggedItem::Folder(folder_id) {
        return;
    }
    let op = FolderOp::MoveItem { item: dragged_id(dragged), into: Some(ObjectId::Folder(folder_id)) };
    dispatch_folder_op("Move into folder", op);
}

/// Place a dragged line or folder just before or after `target`.
pub fn drop_beside(dragged: DraggedItem, target: ObjectId, placement: Placement) {
    let op = FolderOp::ReorderItem { item: dragged_id(dragged), target, placement };
    dispatch_folder_op("Reorder lines", op);
}

/// Move a dragged line or folder to the top level of the list.
fn drop_at_root(dragged: DraggedItem) {
    let op = FolderOp::MoveItem { item: dragged_id(dragged), into: None };
    dispatch_folder_op("Move to top level", op);
}

/// Create a folder at the top level.
fn create_folder(name: String, color: String) {
    let op = FolderOp::CreateFolder { name, color, parent: None };
    dispatch_folder_op("Create folder", op);
}

#[component]
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn LineControls(
    lines: ReadSignal<Vec<Line>>,
    folders: ReadSignal<Vec<LineFolder>>,
    on_create_view: Callback<ViewOp>,
    settings: ReadSignal<crate::models::ProjectSettings>,
    on_line_editor_opened: Callback<uuid::Uuid>,
    on_line_editor_closed: Callback<uuid::Uuid>,
    #[prop(default = None)] open_editor_request: Option<ReadSignal<Option<(uuid::Uuid, String)>>>,
) -> impl IntoView {
    // Map from line_id to initial_tab (None = general tab)
    let (open_editors, set_open_editors) = create_signal(HashMap::<uuid::Uuid, Option<String>>::new());
    let (delete_pending, set_delete_pending) = create_signal(None::<uuid::Uuid>);
    let (folder_delete_pending, set_folder_delete_pending) = create_signal(None::<uuid::Uuid>);
    let (folder_edit_pending, set_folder_edit_pending) = create_signal(None::<uuid::Uuid>);

    let editors_list = move || {
        open_editors.get().keys().copied().collect::<Vec<_>>()
    };

    // Watch for external requests to open an editor with a specific tab
    if let Some(request_signal) = open_editor_request {
        create_effect(move |_| {
            if let Some((line_id, tab)) = request_signal.get() {
                set_open_editors.update(|editors| {
                    editors.insert(line_id, Some(tab));
                });
                on_line_editor_opened.call(line_id);
            }
        });
    }

    let (drag_over_id, set_drag_over_id) = create_signal(None::<uuid::Uuid>);
    let (dragged_item, set_dragged_item) = create_signal(None::<DraggedItem>);
    let (drop_zone_hover, set_drop_zone_hover) = create_signal(None::<DropZone>);
    let (show_folder_dialog, set_show_folder_dialog) = create_signal(false);
    let (folder_name, set_folder_name) = create_signal(String::from("New Folder"));
    let (folder_color, set_folder_color) = create_signal(String::from("#808080"));

    let tree = create_memo(move |_| {
        let lines_vec = lines.get();
        let sort_mode = settings.with(|s| s.line_sort_mode);
        folders.with(|folders_vec| build_tree(lines_vec, folders_vec, sort_mode))
    });

    view! {
        <div class="controls">
            <div class="controls-header">
                <LineSortSelector settings=settings />
                <Button
                    class="add-folder-button"
                    on_click=Callback::new(move |_| set_show_folder_dialog.set(true))
                    title="Create new folder"
                >
                    <i class="fa-solid fa-folder-plus"></i>
                </Button>
            </div>
            <div class="line-controls"
                on:dragover=move |ev| {
                    ev.prevent_default();
                    if let Some(dt) = ev.data_transfer() {
                        dt.set_drop_effect("move");
                    }
                }
                on:drop=move |ev| {
                    ev.prevent_default();

                    if let Some(dragged) = dragged_item.get_untracked() {
                        drop_at_root(dragged);
                    }
                    set_dragged_item.set(None);
                    set_drag_over_id.set(None);
                }
            >
                <For
                    each={move || {
                        let items = tree.get();
                        let len = items.len();
                        items.into_iter().enumerate().map(|(idx, item)| (item, idx == len - 1)).collect::<Vec<_>>()
                    }}
                    key={|(item, _)| item.id()}
                    children={move |(tree_item, is_last): (TreeItem, bool)| {
                        view! {
                            <TreeItem
                                tree_item=tree_item
                                is_last=is_last
                                lines=lines
                                folders=folders
                                settings=settings
                                dragged_item=dragged_item
                                set_dragged_item=set_dragged_item
                                drag_over_id=drag_over_id
                                set_drag_over_id=set_drag_over_id
                                drop_zone_hover=drop_zone_hover
                                set_drop_zone_hover=set_drop_zone_hover
                                on_edit=move |id: uuid::Uuid| {
                                    set_open_editors.update(|editors| {
                                        editors.insert(id, None);
                                    });
                                    on_line_editor_opened.call(id);
                                }
                                on_delete=move |id: uuid::Uuid| {
                                    set_delete_pending.set(Some(id));
                                }
                                on_duplicate=move |id: uuid::Uuid| {
                                    dispatch_line_op("Duplicate line", LineOp::DuplicateLine { line: ObjectId::Line(id) });
                                }
                                on_folder_edit=move |id: uuid::Uuid| {
                                    set_folder_edit_pending.set(Some(id));
                                }
                                on_folder_delete=move |id: uuid::Uuid| {
                                    set_folder_delete_pending.set(Some(id));
                                }
                                on_create_view=on_create_view
                                depth=0
                            />
                        }
                    }}
                />
            </div>
        </div>

        <For
            each=editors_list
            key=|line_id| *line_id
            children=move |line_id: uuid::Uuid| {
                let is_open = Signal::derive({
                    move || open_editors.get().contains_key(&line_id)
                });

                // Get the initial tab for this editor (if any)
                // The HashMap stores Option<String>, flatten() turns Option<Option<String>> into Option<String>
                let initial_tab: Option<String> = open_editors.get_untracked().get(&line_id).cloned().flatten();

                view! {
                    <LineEditor
                        line_id=line_id
                        lines=lines
                        is_open=is_open
                        set_is_open={
                            move |open: bool| {
                                if !open {
                                    set_open_editors.update(|editors| {
                                        editors.remove(&line_id);
                                    });
                                    on_line_editor_closed.call(line_id);
                                }
                            }
                        }
                        initial_tab=initial_tab
                    />
                }
            }
        />

        <ConfirmationDialog
            is_open=Signal::derive(move || delete_pending.get().is_some())
            title=Signal::derive(|| "Delete Line".to_string())
            message=Signal::derive(move || {
                delete_pending.get()
                    .and_then(|id| lines.get().into_iter().find(|l| l.id == id))
                    .map(|line| format!("Are you sure you want to delete line \"{}\"?", line.name))
                    .unwrap_or_default()
            })
            on_confirm=Rc::new(move || {
                if let Some(id) = delete_pending.get() {
                    dispatch_line_op("Delete line", LineOp::DeleteLine { line: ObjectId::Line(id) });
                    set_open_editors.update(|editors| {
                        if editors.remove(&id).is_some() {
                            // Editor was open, notify parent
                            on_line_editor_closed.call(id);
                        }
                    });
                    set_delete_pending.set(None);
                }
            })
            on_cancel=Rc::new(move || set_delete_pending.set(None))
            confirm_text="Delete".to_string()
        />

        <Window
            is_open=Signal::derive(move || show_folder_dialog.get())
            title=Signal::derive(|| "Create Folder".to_string())
            on_close=move || set_show_folder_dialog.set(false)
            max_size=(400.0, 300.0)
        >
            <div class="add-station-form">
                <div class="form-field">
                    <label>"Folder Name"</label>
                    <input
                        type="text"
                        placeholder="Enter folder name"
                        value=folder_name
                        on:input=move |ev| set_folder_name.set(event_target_value(&ev))
                        on:keydown=move |ev| {
                            if ev.key() == "Enter" && !folder_name.get().trim().is_empty() {
                                create_folder(folder_name.get(), folder_color.get());
                                set_folder_name.set(String::from("New Folder"));
                                set_folder_color.set(String::from("#808080"));
                                set_show_folder_dialog.set(false);
                            }
                        }
                        prop:autofocus=true
                    />
                </div>

                <div class="form-field">
                    <label>"Color"</label>
                    <input
                        type="color"
                        value=folder_color
                        on:input=move |ev| set_folder_color.set(event_target_value(&ev))
                    />
                </div>

                <div class="form-buttons">
                    <button on:click=move |_| set_show_folder_dialog.set(false)>
                        "Cancel"
                    </button>
                    <button
                        class="primary"
                        on:click=move |_| {
                            if !folder_name.get().trim().is_empty() {
                                create_folder(folder_name.get(), folder_color.get());
                                set_folder_name.set(String::from("New Folder"));
                                set_folder_color.set(String::from("#808080"));
                                set_show_folder_dialog.set(false);
                            }
                        }
                        prop:disabled=move || folder_name.get().trim().is_empty()
                    >
                        "Create"
                    </button>
                </div>
            </div>
        </Window>

        <DeleteFolderConfirmation
            folder_delete_pending=folder_delete_pending
            set_folder_delete_pending=set_folder_delete_pending
            folders=folders
        />

        <EditFolderDialog
            folder_edit_pending=folder_edit_pending
            set_folder_edit_pending=set_folder_edit_pending
            folders=folders
        />
    }
}
