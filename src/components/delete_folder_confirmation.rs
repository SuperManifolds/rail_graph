use crate::components::confirmation_dialog::ConfirmationDialog;
use crate::components::line_controls::dispatch_folder_op;
use crate::models::LineFolder;
use railgraph_core::ops::{FolderOp, ObjectId};
use leptos::{ReadSignal, Signal, SignalGet, SignalSet, WriteSignal, component, view, IntoView};
use std::rc::Rc;

#[component]
#[must_use]
pub fn DeleteFolderConfirmation(
    folder_delete_pending: ReadSignal<Option<uuid::Uuid>>,
    set_folder_delete_pending: WriteSignal<Option<uuid::Uuid>>,
    folders: ReadSignal<Vec<LineFolder>>,
) -> impl IntoView {
    view! {
        <ConfirmationDialog
            is_open=Signal::derive(move || folder_delete_pending.get().is_some())
            title=Signal::derive(|| "Delete Folder".to_string())
            message=Signal::derive(move || {
                folder_delete_pending.get()
                    .and_then(|id| folders.get().into_iter().find(|f| f.id == id))
                    .map(|folder| format!("Are you sure you want to delete folder \"{}\"? Lines and subfolders will be moved to the parent folder.", folder.name))
                    .unwrap_or_default()
            })
            on_confirm=Rc::new(move || {
                if let Some(id) = folder_delete_pending.get() {
                    dispatch_folder_op("Delete folder", FolderOp::DeleteFolder { folder: ObjectId::Folder(id) });
                    set_folder_delete_pending.set(None);
                }
            })
            on_cancel=Rc::new(move || set_folder_delete_pending.set(None))
            confirm_text="Delete".to_string()
        />
    }
}
