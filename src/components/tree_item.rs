use leptos::{component, view, ReadSignal, WriteSignal, IntoView, create_memo, Signal, SignalGet, SignalGetUntracked, SignalSet, SignalWith, For, store_value, Callback, Callable};
use crate::models::{Line, LineFolder, TreeItem, build_tree, find_folder_children};
use crate::components::dropdown_menu::{DropdownMenu, MenuItem};
use crate::components::line_controls::{dispatch_folder_op, dispatch_line_op, drop_beside, drop_into_folder, start_manual_sort};
use railgraph_core::ops::{FolderOp, LineOp, ObjectId, Placement, ViewOp};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DraggedItem {
    Line(uuid::Uuid),
    Folder(uuid::Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DropZone {
    Before(uuid::Uuid),
    After(uuid::Uuid),
}

#[component]
#[allow(clippy::too_many_lines)]
pub fn LineControl(
    line_id: uuid::Uuid,
    lines: ReadSignal<Vec<Line>>,
    dragged_item: ReadSignal<Option<DraggedItem>>,
    set_dragged_item: WriteSignal<Option<DraggedItem>>,
    set_drag_over_id: WriteSignal<Option<uuid::Uuid>>,
    on_edit: impl Fn(uuid::Uuid) + 'static,
    on_delete: impl Fn(uuid::Uuid) + 'static,
    on_duplicate: impl Fn(uuid::Uuid) + 'static,
    on_create_view: Callback<ViewOp>,
    #[prop(default = 0)]
    depth: usize,
) -> impl IntoView {
    let current_line = Signal::derive(move || {
        lines.get().into_iter().find(|l| l.id == line_id)
    });

    let on_edit = store_value(on_edit);
    let on_delete = store_value(on_delete);
    let on_duplicate = store_value(on_duplicate);

    view! {
        {move || {
            current_line.get().map(|line| {
                let is_dragging = move || dragged_item.get() == Some(DraggedItem::Line(line_id));

                view! {
                    <div
                        class=move || {
                            let mut classes = vec!["line-control"];
                            if is_dragging() { classes.push("dragging"); }
                            classes.join(" ")
                        }
                        style=format!("--line-color: {}; margin-left: {}px", line.color, depth * 16)
                        draggable="true"
                        on:dragstart=move |ev| {
                            if let Some(dt) = ev.data_transfer() {
                                let _ = dt.set_data("text/plain", &format!("line:{line_id}"));
                                dt.set_effect_allowed("move");
                            }
                            set_dragged_item.set(Some(DraggedItem::Line(line_id)));
                            start_manual_sort();
                        }
                        on:dragend=move |_| {
                            set_dragged_item.set(None);
                            set_drag_over_id.set(None);
                        }
                    >
                        <div
                            class="line-header"
                            on:dblclick=move |_| on_edit.with_value(|f| f(line_id))
                        >
                            <div class="drag-handle">
                                <i class="fa-solid fa-grip-vertical"></i>
                            </div>
                            <strong>{line.name.clone()}</strong>
                            <div class="line-header-controls">
                                <button
                                    class="visibility-toggle"
                                    on:click={
                                        let visible = !line.visible;
                                        move |_| {
                                            let label = if visible { "Show line" } else { "Hide line" };
                                            dispatch_line_op(label, LineOp::SetLineVisible { line: ObjectId::Line(line_id), visible });
                                        }
                                    }
                                    title=if line.visible { "Hide line" } else { "Show line" }
                                >
                                    <i class=if line.visible { "fa-solid fa-eye" } else { "fa-solid fa-eye-slash" }></i>
                                </button>
                                <DropdownMenu items={
                                    vec![
                                        MenuItem {
                                            label: "Open in View",
                                            icon: "fa-solid fa-arrow-up-right-from-square",
                                            on_click: Rc::new(move || {
                                                on_create_view.call(ViewOp::OpenLineInView { line: ObjectId::Line(line_id) });
                                            }),
                                        },
                                        MenuItem {
                                            label: "Edit",
                                            icon: "fa-solid fa-pen",
                                            on_click: Rc::new(move || on_edit.with_value(|f| f(line_id))),
                                        },
                                        MenuItem {
                                            label: "Duplicate",
                                            icon: "fa-solid fa-copy",
                                            on_click: Rc::new(move || on_duplicate.with_value(|f| f(line_id))),
                                        },
                                        MenuItem {
                                            label: "Delete",
                                            icon: "fa-solid fa-trash",
                                            on_click: Rc::new(move || on_delete.with_value(|f| f(line_id))),
                                        },
                                    ]
                                } />
                            </div>
                        </div>
                    </div>
                }
            })
        }}
    }
}

#[component]
pub fn TreeItem(
    tree_item: TreeItem,
    is_last: bool,
    lines: ReadSignal<Vec<Line>>,
    folders: ReadSignal<Vec<LineFolder>>,
    settings: ReadSignal<crate::models::ProjectSettings>,
    dragged_item: ReadSignal<Option<DraggedItem>>,
    set_dragged_item: WriteSignal<Option<DraggedItem>>,
    drag_over_id: ReadSignal<Option<uuid::Uuid>>,
    set_drag_over_id: WriteSignal<Option<uuid::Uuid>>,
    drop_zone_hover: ReadSignal<Option<DropZone>>,
    set_drop_zone_hover: WriteSignal<Option<DropZone>>,
    on_edit: impl Fn(uuid::Uuid) + 'static + Clone,
    on_delete: impl Fn(uuid::Uuid) + 'static + Clone,
    on_duplicate: impl Fn(uuid::Uuid) + 'static + Clone,
    on_folder_edit: impl Fn(uuid::Uuid) + 'static + Clone,
    on_folder_delete: impl Fn(uuid::Uuid) + 'static + Clone,
    on_create_view: Callback<ViewOp>,
    depth: usize,
) -> impl IntoView {
    let item_id = tree_item.id();
    let target = match &tree_item {
        TreeItem::Line(line) => ObjectId::Line(line.id),
        TreeItem::Folder { folder, .. } => ObjectId::Folder(folder.id),
    };

    let item_view = match tree_item {
        TreeItem::Line(line) => {
            view! {
                <LineControl
                    line_id=line.id
                    lines=lines
                    dragged_item=dragged_item
                    set_dragged_item=set_dragged_item
                    set_drag_over_id=set_drag_over_id
                    on_edit=on_edit.clone()
                    on_delete=on_delete.clone()
                    on_duplicate=on_duplicate.clone()
                    on_create_view=on_create_view
                    depth=depth
                />
            }.into_view()
        }
        TreeItem::Folder { folder, .. } => {
            view! {
                <FolderControl
                    folder_id=folder.id
                    folders=folders
                    lines=lines
                    settings=settings
                    dragged_item=dragged_item
                    set_dragged_item=set_dragged_item
                    drag_over_id=drag_over_id
                    set_drag_over_id=set_drag_over_id
                    drop_zone_hover=drop_zone_hover
                    set_drop_zone_hover=set_drop_zone_hover
                    on_edit=on_edit
                    on_delete=on_delete
                    on_duplicate=on_duplicate
                    on_folder_edit=on_folder_edit
                    on_folder_delete=on_folder_delete
                    on_create_view=on_create_view
                    depth=depth
                />
            }.into_view()
        }
    };

    view! {
        <div class="tree-item-wrapper">
            <div
                class=move || {
                    let mut classes = vec!["drop-zone", "drop-zone-before"];
                    if drop_zone_hover.get() == Some(DropZone::Before(item_id)) {
                        classes.push("drop-zone-active");
                    }
                    classes.join(" ")
                }
                on:dragover=move |ev| {
                    ev.prevent_default();
                    if let Some(dt) = ev.data_transfer() {
                        dt.set_drop_effect("move");
                    }
                    set_drop_zone_hover.set(Some(DropZone::Before(item_id)));
                }
                on:dragleave=move |_| {
                    set_drop_zone_hover.set(None);
                }
                on:drop=move |ev| {
                    ev.prevent_default();
                    ev.stop_propagation();

                    if let Some(dragged) = dragged_item.get_untracked() {
                        drop_beside(dragged, target, Placement::Before);
                    }
                    set_dragged_item.set(None);
                    set_drag_over_id.set(None);
                    set_drop_zone_hover.set(None);
                }
            />
            {item_view}
            {is_last.then(|| view! {
                <div
                    class=move || {
                        let mut classes = vec!["drop-zone", "drop-zone-after"];
                        if drop_zone_hover.get() == Some(DropZone::After(item_id)) {
                            classes.push("drop-zone-active");
                        }
                        classes.join(" ")
                    }
                    on:dragover=move |ev| {
                        ev.prevent_default();
                        if let Some(dt) = ev.data_transfer() {
                            dt.set_drop_effect("move");
                        }
                        set_drop_zone_hover.set(Some(DropZone::After(item_id)));
                    }
                    on:dragleave=move |_| {
                        set_drop_zone_hover.set(None);
                    }
                    on:drop=move |ev| {
                        ev.prevent_default();
                        ev.stop_propagation();

                        if let Some(dragged) = dragged_item.get_untracked() {
                            drop_beside(dragged, target, Placement::After);
                        }
                        set_dragged_item.set(None);
                        set_drag_over_id.set(None);
                        set_drop_zone_hover.set(None);
                    }
                />
            })}
        </div>
    }
}

#[component]
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
pub fn FolderControl(
    folder_id: uuid::Uuid,
    folders: ReadSignal<Vec<LineFolder>>,
    lines: ReadSignal<Vec<Line>>,
    settings: ReadSignal<crate::models::ProjectSettings>,
    dragged_item: ReadSignal<Option<DraggedItem>>,
    set_dragged_item: WriteSignal<Option<DraggedItem>>,
    drag_over_id: ReadSignal<Option<uuid::Uuid>>,
    set_drag_over_id: WriteSignal<Option<uuid::Uuid>>,
    drop_zone_hover: ReadSignal<Option<DropZone>>,
    set_drop_zone_hover: WriteSignal<Option<DropZone>>,
    on_edit: impl Fn(uuid::Uuid) + 'static + Clone,
    on_delete: impl Fn(uuid::Uuid) + 'static + Clone,
    on_duplicate: impl Fn(uuid::Uuid) + 'static + Clone,
    on_folder_edit: impl Fn(uuid::Uuid) + 'static + Clone,
    on_folder_delete: impl Fn(uuid::Uuid) + 'static + Clone,
    on_create_view: Callback<ViewOp>,
    depth: usize,
) -> impl IntoView {
    let current_folder = Signal::derive(move || {
        folders.get().into_iter().find(|f| f.id == folder_id)
    });

    let tree_signal = create_memo(move |_| {
        let lines_vec = lines.get();
        let sort_mode = settings.with(|s| s.line_sort_mode);
        folders.with(|folders_vec| build_tree(lines_vec, folders_vec, sort_mode))
    });

    let folder_children = create_memo(move |_| {
        find_folder_children(&tree_signal.get(), folder_id).unwrap_or_default()
    });

    view! {
        {move || {
            current_folder.get().map(|folder| {
                let is_collapsed = folder.collapsed;
                let is_drag_over = move || drag_over_id.get() == Some(folder_id);

                view! {
                    <div class="folder-control">
                        <header
                            class=move || {
                                let mut classes = vec!["folder-header"];
                                if is_drag_over() { classes.push("drag-over"); }
                                classes.join(" ")
                            }
                            style=format!("--folder-color: {}; margin-left: {}px", folder.color, depth * 16)
                            draggable="true"
                            on:dragstart=move |ev| {
                                if let Some(dt) = ev.data_transfer() {
                                    let _ = dt.set_data("text/plain", &format!("folder:{folder_id}"));
                                    dt.set_effect_allowed("move");
                                }
                                set_dragged_item.set(Some(DraggedItem::Folder(folder_id)));
                                start_manual_sort();
                            }
                            on:dragover=move |ev| {
                                ev.prevent_default();
                                if let Some(dt) = ev.data_transfer() {
                                    dt.set_drop_effect("move");
                                }
                                set_drag_over_id.set(Some(folder_id));
                            }
                            on:dragleave=move |_| {
                                set_drag_over_id.set(None);
                            }
                            on:drop=move |ev| {
                                ev.prevent_default();
                                ev.stop_propagation();

                                if let Some(dragged) = dragged_item.get_untracked() {
                                    drop_into_folder(dragged, folder_id);
                                }
                                set_dragged_item.set(None);
                                set_drag_over_id.set(None);
                                set_drop_zone_hover.set(None);
                            }
                            on:dragend=move |_| {
                                set_dragged_item.set(None);
                                set_drag_over_id.set(None);
                            }
                        >
                            <button
                                class="folder-toggle"
                                on:click=move |_| {
                                    let op = FolderOp::SetFolderCollapsed { folder: ObjectId::Folder(folder_id), collapsed: !is_collapsed };
                                    dispatch_folder_op(if is_collapsed { "Expand folder" } else { "Collapse folder" }, op);
                                }
                                title=if is_collapsed { "Expand folder" } else { "Collapse folder" }
                            >
                                <i class=if is_collapsed { "fa-solid fa-chevron-right" } else { "fa-solid fa-chevron-down" }></i>
                            </button>
                            <i class="fa-solid fa-folder"></i>
                            <strong>{folder.name.clone()}</strong>
                            <div class="folder-header-controls">
                                <DropdownMenu items={
                                    let on_folder_edit = on_folder_edit.clone();
                                    let on_folder_delete = on_folder_delete.clone();
                                    vec![
                                        MenuItem {
                                            label: "Edit",
                                            icon: "fa-solid fa-pen",
                                            on_click: Rc::new(move || on_folder_edit(folder_id)),
                                        },
                                        MenuItem {
                                            label: "Delete",
                                            icon: "fa-solid fa-trash",
                                            on_click: Rc::new(move || on_folder_delete(folder_id)),
                                        },
                                    ]
                                } />
                            </div>
                        </header>

                        {if is_collapsed {
                            view! {}.into_view()
                        } else {
                            view! {
                                <div class="folder-children">
                                    <For
                                        each={move || {
                                            let children = folder_children.get();
                                            let len = children.len();
                                            children.into_iter().enumerate().map(|(idx, item)| (item, idx == len - 1)).collect::<Vec<_>>()
                                        }}
                                        key={|(item, _)| item.id()}
                                        children={
                                            let on_edit = on_edit.clone();
                                            let on_delete = on_delete.clone();
                                            let on_duplicate = on_duplicate.clone();
                                            let on_folder_edit = on_folder_edit.clone();
                                            let on_folder_delete = on_folder_delete.clone();
                                            move |(child_item, is_last): (TreeItem, bool)| {
                                                view! {
                                                    <TreeItem
                                                        tree_item=child_item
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
                                                        on_edit=on_edit.clone()
                                                        on_delete=on_delete.clone()
                                                        on_duplicate=on_duplicate.clone()
                                                        on_folder_edit=on_folder_edit.clone()
                                                        on_folder_delete=on_folder_delete.clone()
                                                        on_create_view=on_create_view
                                                        depth=depth + 1
                                                    />
                                                }
                                            }
                                        }
                                    />
                                </div>
                            }.into_view()
                        }}
                    </div>
                }
            })
        }}
    }
}
