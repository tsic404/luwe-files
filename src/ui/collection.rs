use std::path::PathBuf;
use std::rc::Rc;

use gtk4::accessible::{AccessibleExtManual, Property, State};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    AccessibleRole, Align, Box as GtkBox, Button as GtkButton, DragSource, DropTarget,
    EventControllerKey, GestureClick, Grid, Image, Label, Orientation, PropagationPhase,
    ScrolledWindow,
};

use crate::entry::{format_modified, format_size_optional, Entry, EntryId};
use crate::prefs::ViewMode;
use crate::sort::{SortField, SortOrder};
use crate::ui::render::{defer_dynamic, defer_render};
use crate::ui::{theme, App, SharedApp};

pub fn entry_key(id: &EntryId) -> String {
    match id {
        EntryId::Local { device, inode } => format!("local-{device}-{inode}"),
        EntryId::Network { uri } => format!("net-{}", sanitize(uri)),
        EntryId::Synthetic(name) => format!("syn-{}", sanitize(name)),
    }
}

pub fn item_widget_name(view: ViewMode, id: &EntryId) -> String {
    let key = entry_key(id);
    match view {
        ViewMode::List => format!("row:{key}"),
        ViewMode::Grid => format!("grid-item:{key}"),
    }
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub fn build_collection(shared: &SharedApp, app: &App) -> gtk4::Widget {
    let root = GtkBox::new(Orientation::Vertical, 4);
    root.set_widget_name("collection-view");
    root.set_focusable(true);
    root.set_vexpand(true);
    root.set_hexpand(true);
    root.add_css_class("files-collection");

    let entries = app.state.browse.entries();
    let selection = app.state.browse.selection();
    let focus = selection.focus();
    let selection_len = selection.len();
    let is_local = app.state.browse.location().local_path().is_some();
    let menu_owns_focus = app.state.context_menu.is_some();

    let scroller = ScrolledWindow::new();
    scroller.set_vexpand(true);
    scroller.set_hexpand(true);
    scroller.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Automatic);
    scroller.set_min_content_height(60);

    let content = GtkBox::new(Orientation::Vertical, 2);
    content.set_hexpand(true);
    match app.state.browse.view() {
        ViewMode::List => {
            content.append(&build_list_header(
                app.state.narrow,
                app.state.browse.sort(),
            ));
            for entry in entries {
                let is_selected = selection.contains(&entry.id);
                let is_focused =
                    !menu_owns_focus && focus.is_some_and(|focused| focused == &entry.id);
                content.append(&build_list_row(
                    shared,
                    app,
                    entry,
                    is_selected,
                    is_focused,
                    is_local,
                    selection_len,
                ));
            }
        }
        ViewMode::Grid => {
            let grid = Grid::new();
            grid.set_column_spacing(8);
            grid.set_row_spacing(8);
            grid.set_column_homogeneous(true);
            grid.set_hexpand(true);
            let columns = if app.state.narrow { 2 } else { 4 };
            for (index, entry) in entries.iter().enumerate() {
                let is_selected = selection.contains(&entry.id);
                let is_focused =
                    !menu_owns_focus && focus.is_some_and(|focused| focused == &entry.id);
                let card = build_grid_card(shared, app, entry, is_selected, is_focused, is_local);
                grid.attach(
                    &card,
                    (index % columns) as i32,
                    (index / columns) as i32,
                    1,
                    1,
                );
            }
            content.append(&grid);
        }
    }
    scroller.set_child(Some(&content));
    root.append(&scroller);

    let local_dir = app
        .state
        .browse
        .location()
        .local_path()
        .map(|path| path.to_path_buf());
    attach_blank_interactions(&root, shared, local_dir);
    attach_keyboard(&root, shared);
    root.upcast()
}

fn sort_arrow(sort: SortOrder, field: SortField) -> &'static str {
    if sort.field != field {
        return "";
    }
    match sort.direction {
        crate::sort::SortDirection::Ascending => " ↑",
        crate::sort::SortDirection::Descending => " ↓",
    }
}

fn build_list_header(narrow: bool, sort: SortOrder) -> GtkBox {
    let header = GtkBox::new(Orientation::Horizontal, 6);
    header.add_css_class("files-secondary");
    header.add_css_class("files-list-header");
    header.set_visible(!narrow);
    let marker = Label::new(Some(""));
    marker.set_size_request(20, -1);
    header.append(&marker);
    let icon = Label::new(Some(""));
    icon.set_size_request(22, -1);
    header.append(&icon);
    let name = Label::new(Some(&format!("名称{}", sort_arrow(sort, SortField::Name))));
    name.set_widget_name("list-header-name");
    name.set_hexpand(true);
    name.set_xalign(0.0);
    header.append(&name);
    if !narrow {
        let kind = Label::new(Some("类型"));
        kind.set_size_request(84, -1);
        kind.set_xalign(0.0);
        header.append(&kind);
    }
    let size = Label::new(Some(&format!("大小{}", sort_arrow(sort, SortField::Size))));
    size.set_widget_name("list-header-size");
    size.set_size_request(70, -1);
    size.set_xalign(1.0);
    header.append(&size);
    if !narrow {
        let modified = Label::new(Some(&format!(
            "修改时间{}",
            sort_arrow(sort, SortField::Modified)
        )));
        modified.set_widget_name("list-header-modified");
        modified.set_size_request(92, -1);
        modified.set_xalign(1.0);
        header.append(&modified);
    }
    header
}

fn build_list_row(
    shared: &SharedApp,
    app: &App,
    entry: &Entry,
    is_selected: bool,
    is_focused: bool,
    is_local: bool,
    selection_len: usize,
) -> GtkBox {
    let row = GtkBox::new(
        if app.state.narrow {
            Orientation::Vertical
        } else {
            Orientation::Horizontal
        },
        6,
    );
    row.add_css_class("files-collection-row");
    row.set_widget_name(&format!("row:{}", entry_key(&entry.id)));
    if is_selected {
        row.add_css_class("files-row-selected");
    }
    if is_focused {
        row.add_css_class("files-row-focused");
    }

    if app.state.narrow {
        row.set_hexpand(true);
        let top = GtkBox::new(Orientation::Horizontal, 8);
        top.set_hexpand(true);
        top.set_valign(Align::Center);
        let display_name = if is_selected {
            format!("✓ {}", entry.name)
        } else {
            entry.name.clone()
        };
        let name = Label::new(Some(&display_name));
        name.add_css_class("files-row-name");
        name.set_hexpand(true);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        top.append(&name);
        row.append(&top);
        let mut meta_parts = vec![entry.type_label()];
        if entry.kind == crate::entry::EntryKind::File {
            if entry.size.is_some() {
                meta_parts.push(format_size_optional(entry.size));
            }
            meta_parts.push(format_modified(entry.modified));
        }
        let meta = Label::new(Some(&meta_parts.join(" · ")));
        meta.add_css_class("files-row-meta");
        meta.set_halign(Align::Start);
        meta.set_xalign(0.0);
        meta.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        row.append(&meta);
        let open_with_available = can_offer_open_with(entry, is_local, is_selected, selection_len);
        let mut open_with_button: Option<GtkButton> = None;
        if open_with_available {
            let open_with = GtkButton::new();
            open_with.set_widget_name(&format!("row-open-with:{}", entry_key(&entry.id)));
            open_with.add_css_class("files-visual-button");
            open_with.add_css_class("files-surface-button");
            open_with.add_css_class("files-row-action");
            open_with.set_hexpand(true);
            let visual = GtkBox::new(Orientation::Horizontal, 0);
            visual.add_css_class("files-control-visual");
            visual.set_halign(Align::Fill);
            visual.set_hexpand(true);
            let label = Label::new(Some("打开方式"));
            label.add_css_class("files-control-label");
            label.set_hexpand(true);
            label.set_halign(Align::Center);
            visual.append(&label);
            open_with.set_child(Some(&visual));
            open_with.update_property(&[Property::Label("打开方式")]);
            let target = entry.id.clone();
            let weak = Rc::downgrade(shared);
            open_with.connect_clicked(move |_| {
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                let target = target.clone();
                defer_render(&shared, move |app| app.open_with_apps_for_entry_id(&target));
            });
            row.append(&open_with);
            open_with_button = Some(open_with);
        }
        let selected_text = if is_selected { "已选" } else { "未选" };
        let description = format!(
            "{}，{}，{}，{}",
            entry.type_label(),
            format_size_optional(entry.size),
            format_modified(entry.modified),
            selected_text
        );
        row.set_accessible_role(AccessibleRole::ListItem);
        row.update_property(&[
            Property::Label(&entry.name),
            Property::Description(&description),
        ]);
        row.update_state(&[State::Selected(Some(is_selected))]);
        attach_row_interactions(&row, shared, entry, is_local, open_with_button.as_ref());
        return row;
    }

    let marker = Label::new(Some(if is_selected { "✓" } else { "" }));
    marker.add_css_class("files-selection-mark");
    marker.set_size_request(20, -1);
    row.append(&marker);

    let icon = Image::from_icon_name(theme::icon_name_for(entry.kind, &entry.name));
    icon.set_pixel_size(20);
    icon.set_size_request(22, -1);
    icon.add_css_class("files-entry-icon");
    apply_kind_class(&icon, entry);
    row.append(&icon);

    let name = Label::new(Some(&entry.name));
    name.add_css_class("files-row-name");
    name.set_hexpand(true);
    name.set_xalign(0.0);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    name.set_max_width_chars(32);
    row.append(&name);

    if !app.state.narrow {
        let kind = Label::new(Some(&entry.type_label()));
        kind.add_css_class("files-secondary");
        kind.set_size_request(84, -1);
        kind.set_xalign(0.0);
        kind.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        row.append(&kind);
    }

    let size = Label::new(Some(&format_size_optional(entry.size)));
    size.add_css_class("files-secondary");
    size.set_size_request(70, -1);
    size.set_xalign(1.0);
    row.append(&size);

    if !app.state.narrow {
        let modified = Label::new(Some(&format_modified(entry.modified)));
        modified.add_css_class("files-secondary");
        modified.set_size_request(92, -1);
        modified.set_xalign(1.0);
        row.append(&modified);
    }

    let selected_text = if is_selected { "已选" } else { "未选" };
    let description = format!(
        "{}，{}，{}，{}",
        entry.type_label(),
        format_size_optional(entry.size),
        format_modified(entry.modified),
        selected_text
    );
    row.set_accessible_role(AccessibleRole::ListItem);
    row.update_property(&[
        Property::Label(&entry.name),
        Property::Description(&description),
    ]);
    row.update_state(&[State::Selected(Some(is_selected))]);

    attach_row_interactions(&row, shared, entry, is_local, None);
    row
}

fn can_offer_open_with(
    entry: &Entry,
    is_local: bool,
    is_selected: bool,
    selection_len: usize,
) -> bool {
    is_selected && is_local && selection_len == 1 && entry.kind == crate::entry::EntryKind::File
}

fn build_grid_card(
    shared: &SharedApp,
    app: &App,
    entry: &Entry,
    is_selected: bool,
    is_focused: bool,
    is_local: bool,
) -> GtkBox {
    let card = GtkBox::new(Orientation::Vertical, 4);
    card.add_css_class("files-grid-item");
    card.set_halign(Align::Fill);
    card.set_valign(Align::Fill);
    card.set_hexpand(true);
    card.set_widget_name(&format!("grid-item:{}", entry_key(&entry.id)));
    if is_selected {
        card.add_css_class("files-grid-selected");
    }
    if is_focused {
        card.add_css_class("files-grid-focused");
    }

    let mark_text = if is_selected { "✓" } else { "" };
    let mark = Label::new(Some(mark_text));
    mark.add_css_class("files-selection-mark");
    mark.add_css_class("files-grid-mark");
    mark.set_halign(Align::Start);
    mark.set_valign(Align::Start);
    mark.set_size_request(16, 16);
    card.append(&mark);

    let mut thumbnail: Option<Vec<u8>> = None;
    if is_local && entry.kind == crate::entry::EntryKind::File {
        thumbnail = crate::filesystem::preview::thumbnail_for(&entry.path, &app.state.preview);
    }
    let key = entry_key(&entry.id);
    append_grid_visual(&card, entry, thumbnail, &key);

    let name = Label::new(Some(&entry.name));
    name.add_css_class("files-grid-name");
    name.set_halign(Align::Center);
    name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    name.set_max_width_chars(16);
    card.append(&name);

    let selected_text = if is_selected { "已选" } else { "未选" };
    let description = format!(
        "{}，{}，{}，{}",
        entry.type_label(),
        format_size_optional(entry.size),
        format_modified(entry.modified),
        selected_text
    );
    card.set_accessible_role(AccessibleRole::ListItem);
    card.update_property(&[
        Property::Label(&entry.name),
        Property::Description(&description),
    ]);
    card.update_state(&[State::Selected(Some(is_selected))]);

    attach_row_interactions(&card, shared, entry, is_local, None);
    card
}

fn append_grid_visual(card: &GtkBox, entry: &Entry, thumbnail: Option<Vec<u8>>, key: &str) {
    if let Some(bytes) = thumbnail {
        let glib_bytes = glib::Bytes::from(&bytes[..]);
        if let Ok(texture) = gdk::Texture::from_bytes(&glib_bytes) {
            let image = Image::from_paintable(Some(&texture));
            image.set_pixel_size(96);
            image.set_size_request(152, 96);
            image.set_halign(Align::Center);
            image.add_css_class("files-grid-visual");
            image.set_widget_name(&format!("grid-thumb:{key}"));
            card.append(&image);
            return;
        }
    }
    let icon = Image::from_icon_name(theme::icon_name_for(entry.kind, &entry.name));
    icon.set_pixel_size(84);
    icon.set_size_request(84, 84);
    icon.set_halign(Align::Center);
    icon.add_css_class("files-grid-visual");
    icon.add_css_class("files-entry-icon");
    apply_kind_class(&icon, entry);
    icon.set_widget_name(&format!("grid-icon:{key}"));
    card.append(&icon);
}

fn apply_kind_class(icon: &Image, entry: &Entry) {
    match entry.kind {
        crate::entry::EntryKind::Directory => icon.add_css_class("files-icon-folder"),
        crate::entry::EntryKind::File if crate::entry::is_image_name(&entry.name) => {
            icon.add_css_class("files-icon-image")
        }
        crate::entry::EntryKind::File => icon.add_css_class("files-icon-file"),
        _ => {}
    }
}

fn attach_row_interactions(
    widget: &impl IsA<gtk4::Widget>,
    shared: &SharedApp,
    entry: &Entry,
    is_local: bool,
    action_button: Option<&GtkButton>,
) {
    let click = GestureClick::new();
    click.set_button(1);
    let weak = Rc::downgrade(shared);
    let id = entry.id.clone();
    let widget_root = widget.upcast_ref::<gtk4::Widget>().downgrade();
    let action_bounds = action_button.map(|button| button.upcast_ref::<gtk4::Widget>().downgrade());
    click.connect_pressed(move |gesture, n_press, x, y| {
        if let (Some(root), Some(button)) = (widget_root.upgrade(), action_bounds.as_ref()) {
            if button
                .upgrade()
                .is_some_and(|button| point_in_widget(&root, &button, x, y))
            {
                return;
            }
        }
        let ctrl = gesture
            .current_event_state()
            .contains(gdk::ModifierType::CONTROL_MASK);
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let id = id.clone();
        if n_press >= 2 {
            defer_render(&shared, move |app| {
                app.open_entry_by_id(&id);
            });
        } else if ctrl {
            defer_dynamic(&shared, move |app| {
                app.toggle_select(id.clone());
                app.focus_item(id);
                app.focus_after_render = Some("collection-view".to_string());
            });
        } else {
            defer_dynamic(&shared, move |app| {
                app.select_single(id.clone());
                app.focus_item(id);
                app.focus_after_render = Some("collection-view".to_string());
            });
        }
    });
    widget.add_controller(click);

    let secondary = GestureClick::new();
    secondary.set_button(3);
    let weak = Rc::downgrade(shared);
    let id = entry.id.clone();
    secondary.connect_pressed(move |_, _, _, _| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let id = id.clone();
        let on_selected = {
            let app = shared.borrow();
            app.state.browse.selection().contains(&id)
        };
        defer_render(&shared, move |app| {
            app.open_item_menu(id.clone(), on_selected);
        });
    });
    widget.add_controller(secondary);

    attach_row_drag(widget, shared, entry, is_local);
    if is_local && entry.is_directory() {
        attach_drop_target(widget, shared, entry.path.clone());
    }
}

pub(crate) fn point_in_widget(
    root: &gtk4::Widget,
    target: &impl IsA<gtk4::Widget>,
    x: f64,
    y: f64,
) -> bool {
    let Some(rect) = target.as_ref().compute_bounds(root) else {
        return false;
    };
    let left = rect.x() as f64;
    let top = rect.y() as f64;
    let right = left + rect.width() as f64;
    let bottom = top + rect.height() as f64;
    x >= left && x <= right && y >= top && y <= bottom
}

fn attach_row_drag(
    widget: &impl IsA<gtk4::Widget>,
    shared: &SharedApp,
    entry: &Entry,
    is_local: bool,
) {
    if !is_local || !entry.path.is_absolute() {
        return;
    }
    let source = DragSource::new();
    source.set_actions(gdk::DragAction::COPY | gdk::DragAction::MOVE);
    let weak = Rc::downgrade(shared);
    let entry_id = entry.id.clone();
    let entry_path = entry.path.clone();
    source.connect_prepare(move |_, _, _| {
        let shared = weak.upgrade()?;
        let paths: Vec<PathBuf> = {
            let app = shared.borrow();
            app.state.browse.location().local_path()?;
            let selection = app.state.browse.selection();
            if selection.contains(&entry_id) {
                app.state
                    .browse
                    .entries()
                    .iter()
                    .filter(|candidate| {
                        selection.contains(&candidate.id) && candidate.path.is_absolute()
                    })
                    .map(|candidate| candidate.path.clone())
                    .collect()
            } else if entry_path.is_absolute() {
                vec![entry_path.clone()]
            } else {
                Vec::new()
            }
        };
        if paths.is_empty() {
            return None;
        }
        let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
        let file_list = gdk::FileList::from_array(&files);
        Some(gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    widget.add_controller(source);
}

fn attach_drop_target(widget: &impl IsA<gtk4::Widget>, shared: &SharedApp, target_dir: PathBuf) {
    let target = DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    let weak = Rc::downgrade(shared);
    target.connect_drop(move |_, value, _, _| {
        let paths = paths_from_value(value);
        if paths.is_empty() {
            return false;
        }
        let Some(shared) = weak.upgrade() else {
            return false;
        };
        let target_dir = target_dir.clone();
        defer_render(&shared, move |app| {
            app.begin_drop(paths, target_dir);
        });
        true
    });
    widget.add_controller(target);
}

pub fn attach_drop_target_public(
    widget: &impl IsA<gtk4::Widget>,
    shared: &SharedApp,
    target_dir: PathBuf,
) {
    attach_drop_target(widget, shared, target_dir);
}

fn paths_from_value(value: &glib::Value) -> Vec<PathBuf> {
    value
        .get::<gdk::FileList>()
        .ok()
        .map(|list| {
            list.files()
                .into_iter()
                .filter_map(|file| file.path())
                .collect()
        })
        .unwrap_or_default()
}

fn attach_blank_interactions(
    root: &impl IsA<gtk4::Widget>,
    shared: &SharedApp,
    local_dir: Option<PathBuf>,
) {
    let click = GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(PropagationPhase::Capture);
    let weak = Rc::downgrade(shared);
    let root_widget = root.upcast_ref::<gtk4::Widget>().downgrade();
    click.connect_pressed(move |gesture, _n_press, x, y| {
        let Some(root_widget) = root_widget.upgrade() else {
            return;
        };
        if pointer_inside_item(&root_widget, x, y) {
            return;
        }
        let button = gesture.current_button();
        let Some(shared) = weak.upgrade() else {
            return;
        };
        match button {
            1 => {
                defer_dynamic(&shared, |app| {
                    app.state.browse.selection_mut().clear();
                    app.focus_after_render = Some("collection-view".to_string());
                });
            }
            3 => {
                defer_render(&shared, |app| app.open_blank_menu());
            }
            _ => {}
        }
    });
    root.add_controller(click);
    if let Some(dir) = local_dir {
        attach_drop_target(root, shared, dir);
    }
}

fn pointer_inside_item(root: &gtk4::Widget, x: f64, y: f64) -> bool {
    fn walk(widget: &gtk4::Widget, root: &gtk4::Widget, x: f64, y: f64) -> bool {
        let name = widget.widget_name();
        if name.starts_with("row:")
            || name.starts_with("grid-item:")
            || name.starts_with("trash-row:")
        {
            if let Some(rect) = widget.compute_bounds(root) {
                let rx = rect.x() as f64;
                let ry = rect.y() as f64;
                let rw = rect.width() as f64;
                let rh = rect.height() as f64;
                if x >= rx && x <= rx + rw && y >= ry && y <= ry + rh {
                    return true;
                }
            }
        }
        let mut child = widget.first_child();
        while let Some(candidate) = child {
            if walk(&candidate, root, x, y) {
                return true;
            }
            child = candidate.next_sibling();
        }
        false
    }
    walk(root, root, x, y)
}

fn attach_keyboard(root: &impl IsA<gtk4::Widget>, shared: &SharedApp) {
    let weak = Rc::downgrade(shared);
    let controller = EventControllerKey::new();
    controller.set_propagation_phase(PropagationPhase::Capture);
    controller.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(shared) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if focus_is_row_action(&shared)
            && matches!(key, gdk::Key::space | gdk::Key::Return | gdk::Key::KP_Enter)
        {
            return glib::Propagation::Proceed;
        }
        let (entries, focus) = {
            let app = shared.borrow();
            (
                app.state.browse.entries().to_vec(),
                app.state.browse.selection().focus().cloned(),
            )
        };
        let shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
        if entries.is_empty() {
            return match key {
                gdk::Key::F10 if shift => open_keyboard_menu(&shared, &entries, focus),
                gdk::Key::Menu | gdk::Key::ContextMenu => {
                    open_keyboard_menu(&shared, &entries, focus)
                }
                _ => glib::Propagation::Proceed,
            };
        }
        let current_index = focus
            .as_ref()
            .and_then(|id| entries.iter().position(|entry| &entry.id == id));
        match key {
            gdk::Key::Up | gdk::Key::Down => {
                let index = match (key, current_index) {
                    (gdk::Key::Down, Some(index)) => (index + 1).min(entries.len() - 1),
                    (gdk::Key::Down, None) => 0,
                    (gdk::Key::Up, Some(index)) => index.saturating_sub(1),
                    (gdk::Key::Up, None) => entries.len() - 1,
                    _ => return glib::Propagation::Proceed,
                };
                let id = entries[index].id.clone();
                defer_dynamic(&shared, move |app| {
                    app.focus_item(id);
                    app.focus_after_render = Some("collection-view".to_string());
                });
                glib::Propagation::Stop
            }
            gdk::Key::space => {
                let index = current_index.unwrap_or(0);
                let id = entries[index].id.clone();
                defer_dynamic(&shared, move |app| {
                    app.focus_item(id.clone());
                    app.toggle_select(id);
                    app.focus_after_render = Some("collection-view".to_string());
                });
                glib::Propagation::Stop
            }
            gdk::Key::Return | gdk::Key::KP_Enter => {
                let index = current_index.unwrap_or(0);
                let id = entries[index].id.clone();
                defer_render(&shared, move |app| {
                    app.focus_item(id.clone());
                    app.open_entry_by_id(&id);
                });
                glib::Propagation::Stop
            }
            gdk::Key::F10 if shift => open_keyboard_menu(&shared, &entries, focus),
            gdk::Key::Menu | gdk::Key::ContextMenu => open_keyboard_menu(&shared, &entries, focus),
            _ => glib::Propagation::Proceed,
        }
    });
    root.add_controller(controller);
}

pub(crate) fn focus_is_row_action(shared: &SharedApp) -> bool {
    let app = shared.borrow();
    gtk4::prelude::GtkWindowExt::focus(&app.window)
        .is_some_and(|widget| widget.has_css_class("files-row-action"))
}

fn open_keyboard_menu(
    shared: &SharedApp,
    entries: &[Entry],
    focus: Option<EntryId>,
) -> glib::Propagation {
    let request = {
        let app = shared.borrow();
        keyboard_menu_request(entries, app.state.browse.selection(), focus.as_ref())
    };
    match request {
        KeyboardMenuRequest::Blank => defer_render(shared, |app| app.open_blank_menu()),
        KeyboardMenuRequest::Item { id, on_selected } => {
            defer_render(shared, move |app| {
                app.focus_item(id.clone());
                app.open_item_menu(id, on_selected);
            });
        }
    }
    glib::Propagation::Stop
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyboardMenuRequest {
    Blank,
    Item { id: EntryId, on_selected: bool },
}

fn keyboard_menu_request(
    entries: &[Entry],
    selection: &crate::selection::Selection,
    focus: Option<&EntryId>,
) -> KeyboardMenuRequest {
    if entries.is_empty() {
        return KeyboardMenuRequest::Blank;
    }
    let index = focus
        .and_then(|id| entries.iter().position(|entry| &entry.id == id))
        .unwrap_or(0);
    let id = entries[index].id.clone();
    let on_selected = selection.contains(&id);
    KeyboardMenuRequest::Item { id, on_selected }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::entry::EntryKind;
    use crate::filesystem::preview::{thumbnail_for, PreviewAccess};

    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    struct ToggleAccess {
        readable: AtomicBool,
    }

    impl PreviewAccess for ToggleAccess {
        fn index_ready(&self) -> bool {
            true
        }

        fn can_read(&self, _path: &Path) -> bool {
            self.readable.load(Ordering::SeqCst)
        }

        fn read(&self, _path: &Path) -> Result<Vec<u8>, String> {
            Ok(PNG_1X1.to_vec())
        }
    }

    fn image_entry(path: &Path) -> Entry {
        Entry {
            id: EntryId::Local {
                device: 1,
                inode: 2,
            },
            name: "photo.png".to_string(),
            path: path.to_path_buf(),
            kind: EntryKind::File,
            size: Some(PNG_1X1.len() as u64),
            modified: None,
            hidden: false,
            symlink: false,
        }
    }

    fn directory_entry(path: &Path) -> Entry {
        Entry {
            id: EntryId::Local {
                device: 1,
                inode: 4,
            },
            name: "docs".to_string(),
            path: path.to_path_buf(),
            kind: EntryKind::Directory,
            size: None,
            modified: None,
            hidden: false,
            symlink: false,
        }
    }

    #[test]
    fn open_with_is_available_only_for_a_single_selected_local_file() {
        let file = image_entry(Path::new("/tmp/open-with.txt"));
        let directory = directory_entry(Path::new("/tmp/docs"));
        assert!(can_offer_open_with(&file, true, true, 1));
        assert!(!can_offer_open_with(&file, true, true, 2));
        assert!(!can_offer_open_with(&file, true, false, 1));
        assert!(!can_offer_open_with(&file, false, true, 1));
        assert!(!can_offer_open_with(&directory, true, true, 1));
    }

    #[test]
    fn keyboard_menu_targets_focus_or_blank_without_borrowing_selection() {
        let first = image_entry(Path::new("/tmp/first.png"));
        let mut second = image_entry(Path::new("/tmp/second.png"));
        second.id = EntryId::Local {
            device: 1,
            inode: 3,
        };
        let empty: Vec<Entry> = Vec::new();
        let mut selection = crate::selection::Selection::new();
        assert_eq!(
            keyboard_menu_request(&empty, &selection, None),
            KeyboardMenuRequest::Blank
        );

        selection.select_single(second.id.clone());
        assert_eq!(
            keyboard_menu_request(
                &[first.clone(), second.clone()],
                &selection,
                Some(&first.id)
            ),
            KeyboardMenuRequest::Item {
                id: first.id.clone(),
                on_selected: false,
            }
        );
        assert_eq!(
            keyboard_menu_request(
                &[first.clone(), second.clone()],
                &selection,
                Some(&second.id)
            ),
            KeyboardMenuRequest::Item {
                id: second.id.clone(),
                on_selected: true,
            }
        );
        assert_eq!(
            keyboard_menu_request(&[first.clone(), second.clone()], &selection, None),
            KeyboardMenuRequest::Item {
                id: first.id.clone(),
                on_selected: false,
            }
        );
    }

    #[gtk4::test]
    fn decoded_preview_is_attached_to_the_card_and_revocation_restores_the_icon() {
        let _ = gtk4::init();
        let path = std::env::temp_dir().join(format!(
            "luwe-files-collection-preview-{}.png",
            std::process::id()
        ));
        let entry = image_entry(&path);
        let access = ToggleAccess {
            readable: AtomicBool::new(true),
        };
        let card = GtkBox::new(Orientation::Vertical, 0);
        let bytes = thumbnail_for(&path, &access);
        assert!(bytes.is_some());
        append_grid_visual(&card, &entry, bytes, "k");
        let first = card.first_child().expect("thumbnail should be attached");
        assert_eq!(first.widget_name(), "grid-thumb:k");

        access.readable.store(false, Ordering::SeqCst);
        let card = GtkBox::new(Orientation::Vertical, 0);
        let bytes = thumbnail_for(&path, &access);
        assert!(bytes.is_none());
        append_grid_visual(&card, &entry, bytes, "k");
        let first = card.first_child().expect("icon should be attached");
        assert_eq!(first.widget_name(), "grid-icon:k");
    }
}
