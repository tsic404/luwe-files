use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk4::accessible::{AccessibleExtManual, Property, State};
use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::translate::{IntoGlib, ToGlibPtr};
use gtk4::prelude::*;
use gtk4::{
    Align, Box as GtkBox, Button as GtkButton, Entry as GtkEntry, EventControllerKey, FlowBox,
    GestureClick, Image, Label, Orientation, PolicyType, Popover, ProgressBar, PropagationPhase,
    ScrolledWindow, SelectionMode, Separator, Window,
};
use luwe_sdk_controls as sdk;
use luwe_sdk_controls::MessageSeverity;

use crate::bookmarks::{BookmarkController, FileBookmarkStore};
use crate::browse::{BrowseStatus, UnavailableReason};
use crate::entry::EntryId;
use crate::filesystem::local::{LocalFs, RealVolumeProvider, VolumeInstance, VolumeProvider};
use crate::filesystem::network::{
    MemoryNetworkProvider, NetworkError, NetworkRegistry, RemoteEntry,
};
use crate::handoff::{
    CancelReceipt, DispatchReceipt, FailureReason, HandoffController, HandoffRequest, HandoffStage,
    QueryReceipt, RequestId, ScriptedSession, SessionDispatch,
};
use crate::jobs::fs::RealJobFs;
use crate::jobs::{
    preflight, run_job, CancelToken, ConflictChoice, ItemState, Job, JobKind, JobPhase, JobRequest,
};
use crate::location::{self, LocalLocation, Location, NetworkScheme};
use crate::menu::{DropOption, MenuAction, MenuTrigger};
use crate::prefs::{FilePreferenceStore, Preferences, PreferencesController, ViewMode};
use crate::properties::PropertyRow;
use crate::sort::{SortDirection, SortField, SortOrder};
use crate::trash::TrashService;
use crate::ui::collection;
use crate::ui::{
    accessibility, ActiveJobRun, ActiveJobs, App, Capability, MaterialState, MaterialSurface,
    MenuTarget, PresentationPreferences, PromptState, SharedApp, SurfaceCapabilities,
    ThemePreference, ViewBinding,
};

const DIALOG_WINDOW: &str = "dialog-window";

pub fn entry_key(id: &crate::entry::EntryId) -> String {
    collection::entry_key(id)
}

pub fn defer_render(shared: &SharedApp, action: impl FnOnce(&mut App) + 'static) {
    let weak = Rc::downgrade(shared);
    glib::idle_add_local_once(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        {
            let mut app = shared.borrow_mut();
            action(&mut app);
        }
        render_all(&shared);
    });
}

pub fn defer_dynamic(shared: &SharedApp, action: impl FnOnce(&mut App) + 'static) {
    let weak = Rc::downgrade(shared);
    glib::idle_add_local_once(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        {
            let mut app = shared.borrow_mut();
            action(&mut app);
        }
        render_dynamic(&shared);
    });
}

pub fn focused_widget_name(root: &impl IsA<gtk4::Widget>) -> Option<String> {
    fn walk(widget: &gtk4::Widget) -> Option<String> {
        if widget.has_focus() {
            let name = widget.widget_name().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
        let mut child = widget.first_child();
        while let Some(candidate) = child {
            if let Some(found) = walk(&candidate) {
                return Some(found);
            }
            child = candidate.next_sibling();
        }
        None
    }
    walk(root.upcast_ref())
}

pub fn find_widget_by_name(root: &impl IsA<gtk4::Widget>, name: &str) -> Option<gtk4::Widget> {
    fn walk(widget: &gtk4::Widget, name: &str) -> Option<gtk4::Widget> {
        if widget.widget_name() == name {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(candidate) = child {
            if let Some(found) = walk(&candidate, name) {
                return Some(found);
            }
            child = candidate.next_sibling();
        }
        None
    }
    walk(root.upcast_ref(), name)
}

fn collect_widgets(
    root: &impl IsA<gtk4::Widget>,
    predicate: &impl Fn(&gtk4::Widget) -> bool,
) -> Vec<gtk4::Widget> {
    fn walk(
        widget: &gtk4::Widget,
        predicate: &impl Fn(&gtk4::Widget) -> bool,
        out: &mut Vec<gtk4::Widget>,
    ) {
        if predicate(widget) {
            out.push(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(candidate) = child {
            walk(&candidate, predicate, out);
            child = candidate.next_sibling();
        }
    }
    let mut out = Vec::new();
    walk(root.upcast_ref(), predicate, &mut out);
    out
}

fn window_control_buttons(root: &impl IsA<gtk4::Widget>) -> Vec<gtk4::Widget> {
    let bars = collect_widgets(root, &|widget| widget.css_name() == "windowcontrols");
    let mut buttons = Vec::new();
    for bar in &bars {
        buttons.extend(collect_widgets(bar, &|widget| {
            widget.css_name() == "button"
        }));
    }
    buttons
}

fn find_gesture_click(widget: &gtk4::Widget, button: u32) -> Option<GestureClick> {
    let controllers = widget.observe_controllers();
    (0..controllers.n_items())
        .filter_map(|index| controllers.item(index))
        .filter_map(|item| item.downcast::<GestureClick>().ok())
        .find(|gesture| gesture.button() == button)
}

fn find_key_controller(widget: &gtk4::Widget) -> Option<EventControllerKey> {
    let controllers = widget.observe_controllers();
    (0..controllers.n_items())
        .filter_map(|index| controllers.item(index))
        .find_map(|item| item.downcast::<EventControllerKey>().ok())
}

fn row_marker_text(row: &gtk4::Widget) -> Option<String> {
    collect_widgets(row, &|widget| widget.has_css_class("files-selection-mark"))
        .into_iter()
        .find_map(|widget| widget.downcast::<Label>().ok())
        .map(|label| label.text().to_string())
}

fn row_name_text(row: &gtk4::Widget) -> Option<String> {
    collect_widgets(row, &|widget| widget.has_css_class("files-row-name"))
        .into_iter()
        .find_map(|widget| widget.downcast::<Label>().ok())
        .map(|label| label.text().to_string())
}

fn drain_main_loop(rounds: usize) {
    let context = glib::MainContext::default();
    for _ in 0..rounds {
        let _ = context.iteration(false);
    }
}

fn pump_main_loop_until(shared: &SharedApp, timeout_ms: u64, done: impl Fn(&App) -> bool) -> bool {
    let context = glib::MainContext::default();
    let started = std::time::Instant::now();
    loop {
        let _ = context.iteration(false);
        {
            let app = shared.borrow();
            if done(&app) {
                return true;
            }
        }
        if started.elapsed() >= Duration::from_millis(timeout_ms) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_layout(shared: &SharedApp) {
    let window = shared.borrow().window.clone();
    let widget = window.upcast_ref::<gtk4::Widget>();
    unsafe {
        gtk4::ffi::gtk_test_widget_wait_for_draw(widget.to_glib_none().0);
    }
    drain_main_loop(5);
}

fn accessible_state_matches(
    widget: &gtk4::Widget,
    state: gtk4::ffi::GtkAccessibleState,
    expected: i32,
) -> bool {
    let accessible = widget.upcast_ref::<gtk4::Accessible>();
    let pointer = accessible.to_glib_none().0;
    let message = unsafe { gtk4::ffi::gtk_test_accessible_check_state(pointer, state, expected) };
    message.is_null()
}

fn accessible_property_matches(
    widget: &gtk4::Widget,
    property: gtk4::ffi::GtkAccessibleProperty,
    expected: &str,
) -> bool {
    let accessible = widget.upcast_ref::<gtk4::Accessible>();
    let pointer = accessible.to_glib_none().0;
    let expected_c = std::ffi::CString::new(expected).unwrap();
    let message = unsafe {
        gtk4::ffi::gtk_test_accessible_check_property(pointer, property, expected_c.as_ptr())
    };
    message.is_null()
}

fn header_label(root: &impl IsA<gtk4::Widget>, name: &str) -> Option<String> {
    find_widget_by_name(root, name)
        .and_then(|widget| widget.downcast::<Label>().ok())
        .map(|label| label.text().to_string())
}

fn can_receive_focus(widget: &gtk4::Widget) -> bool {
    widget.is_sensitive() && (widget.is_focusable() || widget.downcast_ref::<GtkEntry>().is_some())
}

fn contains_focus(widget: &gtk4::Widget) -> bool {
    if widget.has_focus() {
        return true;
    }
    let mut child = widget.first_child();
    while let Some(candidate) = child {
        if contains_focus(&candidate) {
            return true;
        }
        child = candidate.next_sibling();
    }
    false
}

fn schedule_focus(weak: &Weak<RefCell<App>>, requested: Option<String>) {
    let weak = weak.clone();
    glib::idle_add_local_once(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let (window, dialog, context_popover, auxiliary_popover, requested) = {
            let app = shared.borrow();
            (
                app.window.clone(),
                app.dialog_window.clone(),
                app.context_popover.clone(),
                app.auxiliary_popover.clone(),
                requested.clone(),
            )
        };
        if let Some(name) = requested.as_deref() {
            if name == "menu-first" {
                if let Some(popover) = context_popover.as_ref() {
                    if let Some(widget) = first_sensitive_menu_button(popover) {
                        widget.grab_focus();
                        return;
                    }
                }
            }
            if let Some(dialog) = dialog.as_ref() {
                if let Some(widget) = find_widget_by_name(dialog, name) {
                    if can_receive_focus(&widget) {
                        widget.grab_focus();
                        return;
                    }
                }
            }
            if let Some(widget) = find_widget_by_name(&window, name) {
                if can_receive_focus(&widget) {
                    widget.grab_focus();
                    return;
                }
            }
        }
        if let Some(dialog) = dialog.as_ref() {
            if let Some(widget) = find_widget_by_name(dialog, "dialog-cancel") {
                if can_receive_focus(&widget) {
                    widget.grab_focus();
                    return;
                }
            }
        }
        if let Some(popover) = context_popover.as_ref() {
            if let Some(widget) = first_sensitive_menu_button(popover) {
                widget.grab_focus();
                return;
            }
        }
        if let Some(popover) = auxiliary_popover.as_ref() {
            if let Some(widget) = first_sensitive_menu_button(popover) {
                widget.grab_focus();
                return;
            }
        }
        for fallback in ["directory-title", "collection-view", "search-entry"] {
            if let Some(widget) = find_widget_by_name(&window, fallback) {
                if can_receive_focus(&widget) {
                    widget.grab_focus();
                    return;
                }
            }
        }
    });
}

fn first_sensitive_menu_button(root: &impl IsA<gtk4::Widget>) -> Option<gtk4::Widget> {
    fn walk(widget: &gtk4::Widget) -> Option<gtk4::Widget> {
        if widget.has_css_class("files-menu-item") && widget.is_sensitive() && widget.is_focusable()
        {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(candidate) = child {
            if let Some(found) = walk(&candidate) {
                return Some(found);
            }
            child = candidate.next_sibling();
        }
        None
    }
    walk(root.upcast_ref())
}

fn clear_box(container: &GtkBox) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

struct DismissedPopovers {
    context: Option<gtk4::Popover>,
    auxiliary: Option<gtk4::Popover>,
}

fn take_popovers(app: &mut App) -> DismissedPopovers {
    app.menu_generation = app.menu_generation.wrapping_add(1);
    DismissedPopovers {
        context: app.context_popover.take(),
        auxiliary: app.auxiliary_popover.take(),
    }
}

// `popdown` emits `closed` synchronously and the popover handlers borrow the
// shared app, so popovers must be dismissed after the render borrow is released.
fn dismiss_popovers(popovers: DismissedPopovers) {
    if let Some(popover) = popovers.context {
        popover.popdown();
        popover.unparent();
    }
    if let Some(popover) = popovers.auxiliary {
        popover.popdown();
        popover.unparent();
    }
}

trait ChildContainer {
    fn append_child(&self, child: &impl IsA<gtk4::Widget>);
}

impl ChildContainer for GtkBox {
    fn append_child(&self, child: &impl IsA<gtk4::Widget>) {
        self.append(child);
    }
}

impl ChildContainer for FlowBox {
    fn append_child(&self, child: &impl IsA<gtk4::Widget>) {
        self.append(child);
    }
}

fn add_view(app: &mut App, container: &impl ChildContainer, model: sdk::ControlModel) {
    let tokens = app.display_tokens();
    match sdk::Control::bind(model, tokens, accessibility(), 0) {
        Ok(view) => {
            container.append_child(view.widget());
            app.bar_views.push(view);
        }
        Err(error) => {
            let label = Label::new(Some(&format!("控件错误：{error}")));
            label.add_css_class("files-error-text");
            container.append_child(&label);
        }
    }
}

struct ButtonState<'a> {
    enabled: bool,
    reason: Option<&'a str>,
}

impl<'a> ButtonState<'a> {
    fn enabled() -> Self {
        Self {
            enabled: true,
            reason: None,
        }
    }

    fn when(enabled: bool, reason: &'a str) -> Self {
        if enabled {
            Self::enabled()
        } else {
            Self {
                enabled: false,
                reason: Some(reason),
            }
        }
    }
}

fn visual_button(
    name: &str,
    accessible_label: &str,
    visual_label: &str,
    icon_name: Option<&str>,
    icon_size: i32,
    classes: &[&str],
) -> GtkButton {
    let button = GtkButton::new();
    button.set_widget_name(name);
    button.add_css_class("files-visual-button");
    for class in classes {
        button.add_css_class(class);
    }
    let visual = GtkBox::new(Orientation::Horizontal, 6);
    visual.add_css_class("files-control-visual");
    visual.set_halign(Align::Center);
    visual.set_valign(Align::Center);
    if let Some(icon_name) = icon_name {
        let icon = Image::from_icon_name(icon_name);
        icon.set_pixel_size(icon_size);
        icon.add_css_class("files-control-icon");
        visual.append(&icon);
    }
    if !visual_label.is_empty() {
        let label = Label::new(Some(visual_label));
        label.add_css_class("files-control-label");
        label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        visual.append(&label);
    }
    button.set_child(Some(&visual));
    button.update_property(&[Property::Label(accessible_label)]);
    if visual_label.is_empty() {
        button.set_tooltip_text(Some(accessible_label));
    }
    button
}

fn fill_visual(button: &GtkButton) {
    let Some(visual) = button.child().and_downcast::<GtkBox>() else {
        return;
    };
    visual.set_halign(Align::Fill);
    visual.set_hexpand(true);
    let mut child = visual.first_child();
    while let Some(widget) = child {
        if let Some(label) = widget.downcast_ref::<Label>() {
            label.set_hexpand(true);
            label.set_xalign(0.0);
        }
        child = widget.next_sibling();
    }
}

fn connect_visual_click(
    shared: &SharedApp,
    button: &GtkButton,
    action: impl Fn(&mut App) + 'static,
) {
    let weak = Rc::downgrade(shared);
    let action = Rc::new(action);
    button.connect_clicked(move |_| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let action = Rc::clone(&action);
        defer_render(&shared, move |app| action(app));
    });
}

#[allow(clippy::too_many_arguments)]
fn add_visual_button(
    shared: &SharedApp,
    container: &impl ChildContainer,
    name: &str,
    accessible_label: &str,
    visual_label: &str,
    icon_name: Option<&str>,
    icon_size: i32,
    state: ButtonState<'_>,
    classes: &[&str],
    on_activate: impl Fn(&mut App) + 'static,
) -> GtkButton {
    let button = visual_button(
        name,
        accessible_label,
        visual_label,
        icon_name,
        icon_size,
        classes,
    );
    if !state.enabled {
        button.set_sensitive(false);
        let reason = state.reason.unwrap_or("不可用");
        button.set_tooltip_text(Some(reason));
        button.update_property(&[Property::Description(reason)]);
    }
    connect_visual_click(shared, &button, on_activate);
    container.append_child(&button);
    if !state.enabled {
        let reason = state.reason.unwrap_or("不可用");
        add_button_reason(container, name, reason);
    }
    button
}

fn add_button_reason(container: &impl ChildContainer, name: &str, reason: &str) {
    let label = Label::new(Some(reason));
    label.set_widget_name(&format!("reason:{name}"));
    label.add_css_class("files-secondary");
    label.add_css_class("files-button-reason");
    label.set_focusable(false);
    label.set_valign(Align::Center);
    label.set_xalign(0.0);
    label.set_wrap(false);
    label.set_max_width_chars(24);
    container.append_child(&label);
}

fn configure_command_reasons(content: &GtkBox, narrow: bool) {
    let mut child = content.first_child();
    while let Some(widget) = child {
        if let Some(label) = widget.downcast_ref::<Label>() {
            if label.widget_name().starts_with("reason:focus:action:") {
                if narrow {
                    label.set_wrap(false);
                    label.set_size_request(-1, -1);
                    label.set_max_width_chars(24);
                } else {
                    label.set_wrap(true);
                    label.set_size_request(40, -1);
                    label.set_max_width_chars(5);
                }
            }
        }
        child = widget.next_sibling();
    }
}

fn add_nav_action(
    shared: &SharedApp,
    container: &impl ChildContainer,
    name: &str,
    label: &str,
    icon_name: &str,
    state: ButtonState<'_>,
    on_activate: impl Fn(&mut App) + 'static,
) {
    let button = visual_button(name, label, "", Some(icon_name), 18, &[]);
    if !state.enabled {
        button.set_sensitive(false);
        let reason = state.reason.unwrap_or("不可用");
        button.set_tooltip_text(Some(reason));
        button.update_property(&[Property::Description(reason)]);
    }
    connect_visual_click(shared, &button, on_activate);
    container.append_child(&button);
}

fn add_plain_button(
    shared: &SharedApp,
    container: &impl ChildContainer,
    label: &str,
    name: &str,
    action: impl Fn(&mut App) + 'static,
) -> GtkButton {
    add_visual_button(
        shared,
        container,
        name,
        label,
        label,
        None,
        0,
        ButtonState::enabled(),
        &["files-surface-button"],
        action,
    )
}

fn add_switch_control(
    app: &mut App,
    container: &impl ChildContainer,
    accessible_label: &str,
    checked: bool,
    on_switch: impl Fn(&mut App, bool) + 'static,
) {
    let action_id = "action.hidden";
    app.bindings.insert(
        action_id.to_string(),
        ViewBinding::Switch(Rc::new(on_switch)),
    );
    let model = sdk::Switch {
        control_id: sdk::ControlId::new("hidden-files"),
        action_id: sdk::ActionId::new(action_id),
        label: accessible_label.to_string(),
        checked,
        availability: sdk::Availability::Enabled,
        status: sdk::BusinessStatus::Idle,
        helper_text: None,
        direction: sdk::Direction::Ltr,
    };
    let tokens = app.display_tokens();
    match sdk::Control::bind_switch(
        model,
        tokens,
        accessibility(),
        0,
        crate::locale::switch_state_labels(),
    ) {
        Ok(view) => {
            view.widget().set_size_request(176, -1);
            container.append_child(view.widget());
            app.bar_views.push(view);
        }
        Err(error) => {
            let label = Label::new(Some(&format!("控件错误：{error}")));
            label.add_css_class("files-error-text");
            container.append_child(&label);
        }
    }
}

fn focusable_heading(text: &str, name: &str, css: &str) -> GtkBox {
    let heading = GtkBox::new(Orientation::Horizontal, 0);
    heading.set_focusable(true);
    heading.set_widget_name(name);
    heading.add_css_class("files-focus-ring");
    heading.set_accessible_role(gtk4::AccessibleRole::Heading);
    let label = Label::new(Some(text));
    label.add_css_class(css);
    label.set_widget_name(&format!("{name}-text"));
    label.set_xalign(0.0);
    heading.append(&label);
    heading.update_property(&[Property::Label(text)]);
    heading
}

pub fn render_all(shared: &SharedApp) {
    let window = shared.borrow().window.clone();
    let popovers = {
        let mut app = shared.borrow_mut();
        if app.focus_after_render.is_none() {
            app.focus_after_render = focused_widget_name(&window);
        }
        take_popovers(&mut app)
    };
    dismiss_popovers(popovers);
    let mut app = shared.borrow_mut();
    for container in [
        &app.ui.title,
        &app.ui.path_bar,
        &app.ui.search_bar,
        &app.ui.command_bar,
        &app.ui.sidebar,
        &app.ui.center,
        &app.ui.properties,
        &app.ui.feedback,
        &app.ui.handoff_bar,
        &app.ui.status_bar,
    ] {
        clear_box(container);
    }
    app.bar_views.clear();
    app.body_views.clear();
    app.dialog_views.clear();
    app.bindings.clear();
    build_title(shared, &mut app);
    layout_nav_row(&mut app);
    build_path_bar(shared, &mut app);
    build_search_bar(shared, &mut app);
    build_command_bar(shared, &mut app);
    build_body(shared, &mut app);
    build_feedback(shared, &mut app);
    build_handoff_bar(shared, &mut app);
    build_status_bar(shared, &mut app);
    build_popovers(shared, &mut app);
    build_dialog(shared, &mut app);
    sync_search_bar(&app);
    app.apply_presentation_classes();
    let focus = app.focus_after_render.take();
    let weak = Rc::downgrade(shared);
    drop(app);
    schedule_focus(&weak, focus);
}

pub fn render_dynamic(shared: &SharedApp) {
    let window = shared.borrow().window.clone();
    let popovers = {
        let mut app = shared.borrow_mut();
        if app.focus_after_render.is_none() {
            app.focus_after_render = focused_widget_name(&window);
        }
        take_popovers(&mut app)
    };
    dismiss_popovers(popovers);
    let mut app = shared.borrow_mut();
    for container in [
        &app.ui.command_bar,
        &app.ui.sidebar,
        &app.ui.center,
        &app.ui.properties,
        &app.ui.feedback,
        &app.ui.handoff_bar,
        &app.ui.status_bar,
    ] {
        clear_box(container);
    }
    app.bar_views.clear();
    app.body_views.clear();
    app.bindings.clear();
    layout_nav_row(&mut app);
    build_command_bar(shared, &mut app);
    build_body(shared, &mut app);
    build_feedback(shared, &mut app);
    build_handoff_bar(shared, &mut app);
    build_status_bar(shared, &mut app);
    build_popovers(shared, &mut app);
    build_dialog(shared, &mut app);
    sync_search_bar(&app);
    app.apply_presentation_classes();
    let focus = app.focus_after_render.take();
    let weak = Rc::downgrade(shared);
    drop(app);
    schedule_focus(&weak, focus);
}

fn build_title(shared: &SharedApp, app: &mut App) {
    let window_title = app.window_title();
    app.window.set_title(Some(&window_title));
    if app.state.narrow {
        app.ui.titlebar_title.set_text("文件");
        app.ui.titlebar_heading.set_widget_name("titlebar-title");
        app.ui
            .titlebar_heading
            .update_property(&[Property::Label("文件")]);
    } else {
        app.ui.titlebar_title.set_text(&window_title);
        app.ui.titlebar_heading.set_widget_name("directory-title");
        app.ui
            .titlebar_heading
            .update_property(&[Property::Label(&window_title)]);
    }
    let bar = app.ui.title.clone();
    bar.set_visible(app.state.narrow);
    if !app.state.narrow {
        return;
    }
    let row = GtkBox::new(Orientation::Horizontal, 8);
    row.add_css_class("files-header-row");
    row.set_hexpand(true);
    let sidebar_toggle = add_visual_button(
        shared,
        &row,
        "toggle-sidebar",
        "位置",
        "位置",
        Some("go-previous-symbolic"),
        18,
        ButtonState::enabled(),
        &[],
        |app| app.toggle_sidebar(),
    );
    sidebar_toggle.add_css_class("files-header-link");
    let spacer = GtkBox::new(Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    row.append(&spacer);
    let properties_toggle = add_visual_button(
        shared,
        &row,
        "toggle-properties",
        "属性",
        "属性",
        Some("document-properties-symbolic"),
        18,
        ButtonState::enabled(),
        &[],
        |app| app.toggle_properties(),
    );
    properties_toggle.add_css_class("files-header-action");
    bar.append(&row);
    let page_title = if app.state.mode == crate::ui::Mode::Trash {
        "回收站".to_string()
    } else if app.state.network_panel.is_some() {
        "网络位置".to_string()
    } else {
        app.state
            .browse
            .location()
            .display_name(Some(&app.state.home))
    };
    let heading = focusable_heading(&page_title, "directory-title", "files-page-title");
    bar.append(&heading);
}

fn layout_nav_row(app: &mut App) {
    app.ui
        .nav_row
        .set_visible(!(app.state.narrow && app.state.network_panel.is_some()));
    app.ui.nav_row.set_orientation(if app.state.narrow {
        Orientation::Vertical
    } else {
        Orientation::Horizontal
    });
    app.ui
        .nav_row
        .set_spacing(if app.state.narrow { 4 } else { 8 });
    app.ui.path_bar.set_hexpand(true);
    app.ui.path_bar.set_valign(Align::Center);
    app.ui.search_bar.set_valign(Align::Center);
    app.ui.search_bar.set_hexpand(app.state.narrow);
    app.ui
        .search_bar
        .set_size_request(if app.state.narrow { -1 } else { 300 }, -1);
}

fn build_path_bar(shared: &SharedApp, app: &mut App) {
    let bar = app.ui.path_bar.clone();
    bar.set_orientation(if app.state.editing_address.is_some() || app.state.narrow {
        Orientation::Vertical
    } else {
        Orientation::Horizontal
    });
    bar.set_hexpand(true);
    if let Some(edit) = app.state.editing_address.clone() {
        let row = GtkBox::new(Orientation::Horizontal, 6);
        let entry = GtkEntry::new();
        entry.set_widget_name("address-entry");
        entry.set_text(&edit.text);
        entry.set_hexpand(true);
        entry.update_property(&[Property::Label("目录地址")]);
        let entry_for_submit = entry.clone();
        let weak = Rc::downgrade(shared);
        let entry_for_enter = entry.clone();
        entry.connect_activate(move |_| {
            let text = entry_for_enter.text().to_string();
            let Some(shared) = weak.upgrade() else {
                return;
            };
            defer_render(&shared, move |app| app.submit_address(text.clone()));
        });
        row.append(&entry);
        let submit = visual_button(
            "address-submit",
            "提交",
            "提交",
            None,
            0,
            &["files-surface-button"],
        );
        let weak = Rc::downgrade(shared);
        submit.connect_clicked(move |_| {
            let text = entry_for_submit.text().to_string();
            let Some(shared) = weak.upgrade() else {
                return;
            };
            defer_render(&shared, move |app| app.submit_address(text.clone()));
        });
        row.append(&submit);
        add_plain_button(shared, &row, "取消", "address-cancel", |app| {
            app.cancel_edit_address();
        });
        bar.append(&row);
        if let Some(error) = &edit.error {
            let label = Label::new(Some(error));
            label.set_widget_name("address-error");
            label.add_css_class("files-error-text");
            label.set_xalign(0.0);
            bar.append(&label);
        }
        return;
    }

    if app.state.mode == crate::ui::Mode::Trash {
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.set_hexpand(true);
        let icon = Image::from_icon_name("user-trash-symbolic");
        icon.set_pixel_size(20);
        icon.add_css_class("files-entry-icon");
        row.append(&icon);
        let label = Label::new(Some("回收站"));
        label.add_css_class("files-pane-title");
        label.set_xalign(0.0);
        row.append(&label);
        let spacer = GtkBox::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        row.append(&spacer);
        add_plain_button(shared, &row, "返回本地位置", "trash-back", |app| {
            app.navigate_home();
        });
        bar.append(&row);
        return;
    }
    if app.state.network_panel.is_some() {
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.set_hexpand(true);
        let icon = Image::from_icon_name("network-workgroup-symbolic");
        icon.set_pixel_size(20);
        icon.add_css_class("files-entry-icon");
        row.append(&icon);
        let label = Label::new(Some("网络位置"));
        label.add_css_class("files-pane-title");
        label.set_xalign(0.0);
        row.append(&label);
        let spacer = GtkBox::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        row.append(&spacer);
        add_plain_button(
            shared,
            &row,
            "返回本地位置",
            "network-panel-back",
            |app| {
                app.navigate_home();
            },
        );
        bar.append(&row);
        return;
    }

    let location = app.state.browse.location().clone();
    let crumbs = location::breadcrumbs(&location, Some(&app.state.home));
    let max_visible = if app.state.narrow { 1 } else { 3 };
    let (overflow, visible) = location::collapse_breadcrumbs(&crumbs, max_visible);
    let field = GtkBox::new(Orientation::Horizontal, 2);
    field.add_css_class("files-path-field");
    field.set_hexpand(true);
    field.set_valign(Align::Center);
    let folder_icon = Image::from_icon_name("folder-symbolic");
    folder_icon.set_pixel_size(20);
    folder_icon.add_css_class("files-entry-icon");
    folder_icon.add_css_class("files-icon-folder");
    field.append(&folder_icon);
    if !overflow.is_empty() {
        let more = crumb_button(shared, "更多路径", "more-paths", |app| {
            app.state.more_paths_open = true;
            app.state.context_menu = None;
            app.state.sort_popover_open = false;
            app.focus_after_render = Some("more-paths-first".to_string());
        });
        more.add_css_class("files-crumb-ancestor");
        field.append(&more);
        field.append(&path_separator());
    }
    for (index, crumb) in visible.iter().enumerate() {
        let target = crumb.location.clone();
        let button = crumb_button(
            shared,
            &crumb.label,
            &format!("crumb-{index}"),
            move |app| {
                app.navigate(target.clone(), true);
            },
        );
        if index + 1 == visible.len() {
            button.add_css_class("files-crumb-current");
        } else {
            button.add_css_class("files-crumb-ancestor");
        }
        field.append(&button);
        if index + 1 < visible.len() {
            field.append(&path_separator());
        }
    }

    let nav_actions = GtkBox::new(Orientation::Horizontal, 2);
    nav_actions.set_valign(Align::Center);
    append_path_nav_buttons(shared, &nav_actions, app, &location);
    let edit = visual_button(
        "edit-address",
        "编辑地址",
        if app.state.narrow {
            "地址"
        } else {
            "编辑地址"
        },
        None,
        0,
        &["files-surface-button"],
    );
    connect_visual_click(shared, &edit, |app| app.start_edit_address());
    let read_only = read_only_badge(&location);
    if app.state.narrow {
        bar.append(&field);
        let row = GtkBox::new(Orientation::Horizontal, 2);
        row.set_valign(Align::Center);
        row.append(&nav_actions);
        row.append(&edit);
        if let Some(badge) = &read_only {
            row.append(badge);
        }
        bar.append(&row);
    } else {
        bar.append(&nav_actions);
        bar.append(&field);
        if let Some(badge) = &read_only {
            bar.append(badge);
        }
        bar.append(&edit);
    }
}

fn read_only_badge(location: &Location) -> Option<Label> {
    if !matches!(location, Location::Network(_)) {
        return None;
    }
    let badge = Label::new(Some("只读浏览"));
    badge.set_widget_name("read-only-badge");
    badge.add_css_class("files-badge");
    Some(badge)
}

fn path_separator() -> Label {
    let sep = Label::new(Some("›"));
    sep.add_css_class("files-path-sep");
    sep.set_xalign(0.0);
    sep
}

fn crumb_button(
    shared: &SharedApp,
    label: &str,
    name: &str,
    on_click: impl Fn(&mut App) + 'static,
) -> GtkButton {
    let button = GtkButton::new();
    button.set_widget_name(name);
    button.add_css_class("files-crumb");
    button.add_css_class("files-visual-button");
    let visual = GtkBox::new(Orientation::Horizontal, 0);
    visual.add_css_class("files-control-visual");
    visual.set_halign(Align::Center);
    visual.set_valign(Align::Center);
    let text = Label::new(Some(label));
    text.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
    text.set_max_width_chars(18);
    visual.append(&text);
    button.set_child(Some(&visual));
    button.set_tooltip_text(Some(label));
    button.update_property(&[Property::Label(label)]);
    connect_visual_click(shared, &button, on_click);
    button
}

fn append_path_nav_buttons(
    shared: &SharedApp,
    container: &impl ChildContainer,
    app: &mut App,
    location: &Location,
) {
    add_nav_action(
        shared,
        container,
        "action.back",
        "返回",
        "go-previous-symbolic",
        ButtonState::when(app.state.browse.can_go_back(), "没有可返回的历史"),
        |app| app.back(),
    );
    add_nav_action(
        shared,
        container,
        "action.forward",
        "前进",
        "go-next-symbolic",
        ButtonState::when(app.state.browse.can_go_forward(), "没有可前进的历史"),
        |app| app.forward(),
    );
    add_nav_action(
        shared,
        container,
        "action.refresh",
        "刷新",
        "view-refresh-symbolic",
        ButtonState::enabled(),
        |app| app.refresh(),
    );
    if let Some(parent) = location::parent_location(location) {
        add_nav_action(
            shared,
            container,
            "parent-dir",
            "上一级",
            "go-up-symbolic",
            ButtonState::enabled(),
            move |app| app.navigate(parent.clone(), true),
        );
    }
}

fn build_search_bar(shared: &SharedApp, app: &mut App) {
    let bar = app.ui.search_bar.clone();
    if app.state.mode == crate::ui::Mode::Trash {
        let hint = Label::new(Some("回收站中不提供名称搜索"));
        hint.add_css_class("files-secondary");
        hint.set_widget_name("search-unavailable");
        bar.append(&hint);
        return;
    }
    if app.state.network_panel.is_some() {
        let hint = Label::new(Some("先访问网络位置，再在当前目录按名称前缀搜索"));
        hint.add_css_class("files-secondary");
        hint.set_widget_name("search-unavailable");
        bar.append(&hint);
        return;
    }
    let field = GtkBox::new(Orientation::Horizontal, 6);
    field.add_css_class("files-search-field");
    field.set_hexpand(true);
    field.set_valign(Align::Center);
    let icon = Image::from_icon_name("edit-find-symbolic");
    icon.set_pixel_size(16);
    icon.add_css_class("files-search-icon");
    field.append(&icon);
    let entry = GtkEntry::new();
    entry.set_widget_name("search-entry");
    entry.set_placeholder_text(Some("按名称前缀搜索"));
    entry.set_text(app.state.browse.query());
    entry.set_hexpand(true);
    entry.update_property(&[Property::Label("按名称前缀搜索")]);
    let has_query = !app.state.browse.query().is_empty();
    let clear = visual_button(
        "search-clear",
        "清除查询",
        "",
        Some("edit-clear-symbolic"),
        16,
        &[],
    );
    clear.set_visible(has_query);
    let entry_weak = Rc::downgrade(shared);
    let clear_sync = clear.clone();
    entry.connect_changed(move |entry| {
        let text = entry.text().to_string();
        clear_sync.set_visible(!text.is_empty());
        let Some(shared) = entry_weak.upgrade() else {
            return;
        };
        defer_dynamic(&shared, move |app| {
            if app.state.browse.query() != text {
                app.set_query(text.clone());
            }
        });
    });
    field.append(&entry);
    bar.append(&field);
    connect_visual_click(shared, &clear, |app| app.clear_query());
    bar.append(&clear);
}

fn sync_search_bar(app: &App) {
    if app.state.mode != crate::ui::Mode::Browse || app.state.network_panel.is_some() {
        return;
    }
    if let Some(entry) = find_widget_by_name(&app.window, "search-entry") {
        if let Some(text) = entry.downcast_ref::<GtkEntry>() {
            let query = app.state.browse.query();
            if text.text() != query {
                text.set_text(query);
            }
        }
    }
    if let Some(clear) = find_widget_by_name(&app.window, "search-clear") {
        clear.set_visible(!app.state.browse.query().is_empty());
    }
}

#[allow(clippy::too_many_arguments)]
fn add_command_button(
    shared: &SharedApp,
    container: &impl ChildContainer,
    action_id: &str,
    accessible_label: &str,
    visual_label: &str,
    icon_name: &str,
    state: ButtonState<'_>,
    active: bool,
    on_activate: impl Fn(&mut App) + 'static,
) -> GtkButton {
    let button = add_visual_button(
        shared,
        container,
        &format!("focus:action:{action_id}"),
        accessible_label,
        visual_label,
        Some(icon_name),
        18,
        state,
        &["files-command-button"],
        on_activate,
    );
    if let Some(visual) = button.child().and_downcast::<GtkBox>() {
        visual.set_spacing(4);
        let mut child = visual.first_child();
        while let Some(widget) = child {
            if let Some(label) = widget.downcast_ref::<Label>() {
                label.set_ellipsize(gtk4::pango::EllipsizeMode::None);
            }
            child = widget.next_sibling();
        }
    }
    if active {
        button.add_css_class("files-view-active");
    }
    button
}

fn sort_button_label(sort: SortOrder, narrow: bool) -> String {
    if narrow {
        return "排序".to_string();
    }
    let field = match sort.field {
        SortField::Name => "名称",
        SortField::Size => "大小",
        SortField::Modified => "修改时间",
    };
    let arrow = match sort.direction {
        SortDirection::Ascending => "↑",
        SortDirection::Descending => "↓",
    };
    format!("排序 · {field} {arrow}")
}

fn build_command_bar(shared: &SharedApp, app: &mut App) {
    let bar = app.ui.command_bar.clone();
    let narrow = app.state.narrow;
    let content = GtkBox::new(Orientation::Horizontal, 0);
    content.set_hexpand(false);
    content.set_valign(Align::Center);

    if app.state.mode == crate::ui::Mode::Trash {
        add_command_button(
            shared,
            &content,
            "action.refresh",
            "刷新",
            "刷新",
            "view-refresh-symbolic",
            ButtonState::enabled(),
            false,
            |app| app.refresh(),
        );
        let jobs_label = if app.state.jobs.is_empty() {
            "作业".to_string()
        } else {
            format!("作业 ({})", app.state.jobs.len())
        };
        add_command_button(
            shared,
            &content,
            "action.jobs",
            &jobs_label,
            &jobs_label,
            "document-open-recent-symbolic",
            ButtonState::enabled(),
            false,
            |app| app.toggle_jobs(),
        );
        add_command_button(
            shared,
            &content,
            "action.network",
            "网络位置",
            if narrow { "网络" } else { "网络位置" },
            "network-workgroup-symbolic",
            ButtonState::enabled(),
            false,
            |app| app.open_network_panel(),
        );
    } else {
        let browse = app.state.browse.clone();
        let location = app.state.browse.location().clone();
        let single_selected = app.selected_single_entry().is_some();
        let context = app.context_for();
        let remote_context =
            matches!(location, Location::Network(_)) || app.state.network_panel.is_some();
        if !remote_context {
            add_command_button(
                shared,
                &content,
                "action.new_folder",
                "新建文件夹",
                if narrow { "新建" } else { "新建文件夹" },
                "folder-new-symbolic",
                ButtonState::when(
                    context.actions.new_folder.enabled,
                    context
                        .actions
                        .new_folder
                        .reason
                        .as_deref()
                        .unwrap_or("不可写"),
                ),
                false,
                |app| {
                    if let Some(dir) = app.current_local_dir() {
                        app.request_new_folder_in(dir);
                    }
                },
            );
        }
        add_command_button(
            shared,
            &content,
            "action.copy",
            "复制",
            "复制",
            "edit-copy-symbolic",
            ButtonState::when(
                context.actions.copy.enabled,
                context.actions.copy.reason.as_deref().unwrap_or("不可用"),
            ),
            false,
            |app| app.run_menu_action(MenuAction::Copy),
        );
        if !remote_context {
            add_command_button(
                shared,
                &content,
                "action.cut",
                "剪切",
                "剪切",
                "edit-cut-symbolic",
                ButtonState::when(
                    context.actions.cut.enabled,
                    context.actions.cut.reason.as_deref().unwrap_or("不可用"),
                ),
                false,
                |app| app.run_menu_action(MenuAction::Cut),
            );
            add_command_button(
                shared,
                &content,
                "action.paste",
                "粘贴",
                "粘贴",
                "edit-paste-symbolic",
                ButtonState::when(
                    context.actions.paste.enabled,
                    context
                        .actions
                        .paste
                        .reason
                        .as_deref()
                        .unwrap_or("剪贴板为空"),
                ),
                false,
                |app| app.run_menu_action(MenuAction::Paste),
            );
            add_command_button(
                shared,
                &content,
                "action.trash",
                "移入回收站",
                if narrow {
                    "回收站"
                } else {
                    "移入回收站"
                },
                "user-trash-symbolic",
                ButtonState::when(
                    context.actions.move_to_trash.enabled,
                    context
                        .actions
                        .move_to_trash
                        .reason
                        .as_deref()
                        .unwrap_or("无回收站"),
                ),
                false,
                |app| app.run_menu_action(MenuAction::MoveToTrash),
            );
        }
        add_command_button(
            shared,
            &content,
            "action.view.list",
            "列表",
            "列表",
            "view-list-symbolic",
            ButtonState::enabled(),
            matches!(browse.view(), ViewMode::List),
            |app| app.set_view_mode(ViewMode::List),
        );
        add_command_button(
            shared,
            &content,
            "action.view.grid",
            "网格",
            "网格",
            "view-grid-symbolic",
            ButtonState::enabled(),
            matches!(browse.view(), ViewMode::Grid),
            |app| app.set_view_mode(ViewMode::Grid),
        );
        let sort_full = sort_button_label(browse.sort(), false);
        let sort_short = sort_button_label(browse.sort(), true);
        let sort_visual = if narrow { &sort_short } else { &sort_full };
        add_command_button(
            shared,
            &content,
            "action.sort",
            &sort_full,
            sort_visual,
            "view-sort-ascending-symbolic",
            ButtonState::enabled(),
            false,
            |app| {
                app.state.sort_popover_open = true;
                app.state.more_paths_open = false;
                app.state.context_menu = None;
                app.focus_after_render = Some(format!(
                    "focus:option:{}",
                    sort_key(app.state.browse.sort())
                ));
            },
        );
        add_command_button(
            shared,
            &content,
            "action.properties",
            "属性",
            "属性",
            "document-properties-symbolic",
            ButtonState::when(single_selected, "请选一项"),
            false,
            |app| app.run_menu_action(MenuAction::Properties),
        );
        let jobs_label = if app.state.jobs.is_empty() {
            "作业".to_string()
        } else {
            format!("作业 ({})", app.state.jobs.len())
        };
        add_command_button(
            shared,
            &content,
            "action.jobs",
            &jobs_label,
            &jobs_label,
            "document-open-recent-symbolic",
            ButtonState::enabled(),
            false,
            |app| app.toggle_jobs(),
        );
        if narrow {
            add_command_button(
                shared,
                &content,
                "action.network",
                "网络位置",
                "网络",
                "network-workgroup-symbolic",
                ButtonState::enabled(),
                false,
                |app| app.open_network_panel(),
            );
        }
        if matches!(location, Location::Network(_)) || app.state.network_panel.is_some() {
            add_command_button(
                shared,
                &content,
                "action.local",
                "返回本地位置",
                if narrow {
                    "本地"
                } else {
                    "返回本地位置"
                },
                "go-home-symbolic",
                ButtonState::enabled(),
                false,
                |app| app.navigate_home(),
            );
        }
        let spacer = GtkBox::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        spacer.set_size_request(8, -1);
        content.append(&spacer);
        add_switch_control(
            app,
            &content,
            "显示隐藏文件",
            browse.show_hidden(),
            |app, desired| app.set_hidden(desired),
        );
    }

    configure_command_reasons(&content, narrow);

    let scroller = ScrolledWindow::new();
    scroller.add_css_class("files-command-scroller");
    scroller.set_policy(PolicyType::Automatic, PolicyType::Never);
    scroller.set_propagate_natural_height(true);
    scroller.set_min_content_height(48);
    scroller.set_vexpand(false);
    scroller.set_hexpand(true);
    scroller.set_child(Some(&content));
    bar.append(&scroller);
}

fn build_body(shared: &SharedApp, app: &mut App) {
    let body = app.ui.body.clone();
    clear_box(&body);
    let sidebar = app.ui.sidebar.clone();
    let center = app.ui.center.clone();
    let properties = app.ui.properties.clone();
    body.set_orientation(if app.state.narrow {
        Orientation::Vertical
    } else {
        Orientation::Horizontal
    });
    build_sidebar(shared, app);
    build_center(shared, app);
    build_properties(shared, app);
    if app.state.narrow {
        let scroller = ScrolledWindow::new();
        scroller.set_policy(PolicyType::Never, PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.set_hexpand(true);
        scroller.set_child(Some(if app.state.show_properties {
            &properties
        } else if app.state.show_sidebar {
            &sidebar
        } else {
            &center
        }));
        body.append(&scroller);
        return;
    }
    sidebar.set_hexpand(false);
    sidebar.set_size_request(204, -1);
    let scroller = ScrolledWindow::new();
    scroller.set_policy(PolicyType::Never, PolicyType::Automatic);
    scroller.set_propagate_natural_width(true);
    scroller.set_hexpand(false);
    scroller.set_min_content_height(60);
    scroller.set_child(Some(&sidebar));
    body.append(&scroller);
    body.append(&center);
    if app.state.show_properties || app.state.properties.is_some() {
        let scroller = ScrolledWindow::new();
        scroller.set_policy(PolicyType::Never, PolicyType::Automatic);
        scroller.set_propagate_natural_width(true);
        scroller.set_hexpand(false);
        scroller.set_min_content_height(60);
        scroller.set_child(Some(&properties));
        body.append(&scroller);
    }
}

#[allow(clippy::too_many_arguments)]
fn add_nav_item(
    shared: &SharedApp,
    container: &GtkBox,
    action_id: &str,
    label: &str,
    icon_name: &str,
    state: ButtonState<'_>,
    current: bool,
    on_activate: impl Fn(&mut App) + 'static,
) {
    let enabled = state.enabled;
    let button = add_visual_button(
        shared,
        container,
        &format!("focus:action:{action_id}"),
        label,
        label,
        Some(icon_name),
        18,
        state,
        &["files-nav-item"],
        on_activate,
    );
    if current {
        button.add_css_class("files-nav-current");
        attach_current_pill(&button);
    }
    button.update_state(&[State::Selected(Some(current))]);
    if enabled {
        button.update_property(&[Property::Description(if current {
            "当前位置"
        } else {
            "位置"
        })]);
    }
}

fn attach_current_pill(button: &GtkButton) {
    let Some(visual) = button.child().and_downcast::<GtkBox>() else {
        return;
    };
    let pill = GtkBox::new(Orientation::Vertical, 0);
    pill.add_css_class("files-current-pill");
    pill.set_valign(Align::Center);
    pill.set_size_request(3, 20);
    visual.prepend(&pill);
    visual.set_spacing(6);
}

fn build_sidebar(shared: &SharedApp, app: &mut App) {
    let sidebar = app.ui.sidebar.clone();
    sidebar.update_property(&[Property::Label("位置")]);
    let volume_ready = app.state.volume.is_some() || app.state.home.exists();
    let target = app.nav_target();
    add_nav_item(
        shared,
        &sidebar,
        "nav.home",
        "主目录",
        "user-home-symbolic",
        ButtonState::enabled(),
        target == crate::ui::NavTarget::Home,
        |app| app.navigate_home(),
    );
    add_nav_item(
        shared,
        &sidebar,
        "nav.volume",
        "工作卷",
        "drive-harddisk-symbolic",
        ButtonState::when(volume_ready, "未检测到工作卷"),
        target == crate::ui::NavTarget::Volume,
        |app| app.navigate_volume(),
    );
    add_nav_item(
        shared,
        &sidebar,
        "nav.network",
        "网络位置",
        "network-workgroup-symbolic",
        ButtonState::enabled(),
        target == crate::ui::NavTarget::Network,
        |app| app.open_network_panel(),
    );
    add_nav_item(
        shared,
        &sidebar,
        "nav.trash",
        "回收站",
        "user-trash-symbolic",
        ButtonState::enabled(),
        target == crate::ui::NavTarget::Trash,
        |app| app.enter_trash(),
    );

    let bookmarks_title = Label::new(Some("书签"));
    bookmarks_title.add_css_class("files-sidebar-title");
    bookmarks_title.set_xalign(0.0);
    sidebar.append(&bookmarks_title);
    let bookmarks: Vec<_> = app.state.bookmarks.bookmarks().to_vec();
    let current_location = app.state.browse.location().clone();
    if bookmarks.is_empty() {
        let empty = Label::new(Some("从目录菜单固定常用位置"));
        empty.add_css_class("files-secondary");
        empty.set_widget_name("bookmarks-empty");
        empty.set_xalign(0.0);
        empty.set_wrap(true);
        sidebar.append(&empty);
        return;
    }
    for (index, bookmark) in bookmarks.iter().enumerate() {
        let button = visual_button(
            &format!("bookmark-{index}"),
            &bookmark.label,
            &bookmark.label,
            Some("view-pin-symbolic"),
            18,
            &["files-bookmark-row"],
        );
        if bookmark.location == current_location {
            button.add_css_class("files-bookmark-current");
            attach_current_pill(&button);
        }
        let is_current = bookmark.location == current_location;
        button.update_state(&[State::Selected(Some(is_current))]);
        button.update_property(&[Property::Description(if is_current {
            "当前书签"
        } else {
            "书签位置"
        })]);
        connect_visual_click(shared, &button, move |app| app.open_bookmark(index));
        let right = GestureClick::new();
        right.set_button(3);
        let weak = Rc::downgrade(shared);
        right.connect_pressed(move |_, _, _, _| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            defer_render(&shared, move |app| app.open_bookmark_menu(index));
        });
        button.add_controller(right);
        let keys = EventControllerKey::new();
        keys.set_propagation_phase(PropagationPhase::Capture);
        let weak = Rc::downgrade(shared);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            let menu_key = (key == gdk::Key::F10 && shift)
                || key == gdk::Key::Menu
                || key == gdk::Key::ContextMenu;
            if menu_key {
                if let Some(shared) = weak.upgrade() {
                    defer_render(&shared, move |app| app.open_bookmark_menu(index));
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        button.add_controller(keys);
        sidebar.append(&button);
    }
}

fn build_center(shared: &SharedApp, app: &mut App) {
    let center = app.ui.center.clone();
    center.set_orientation(Orientation::Vertical);
    center.set_spacing(4);
    center.set_hexpand(true);
    center.set_vexpand(true);

    if app.state.mode == crate::ui::Mode::Trash {
        let title_row = GtkBox::new(Orientation::Horizontal, 8);
        let heading = focusable_heading("回收站", "trash-heading", "files-pane-title");
        title_row.append(&heading);
        let subtitle = Label::new(Some("已删除项目可恢复"));
        subtitle.add_css_class("files-secondary");
        subtitle.set_hexpand(true);
        subtitle.set_xalign(0.0);
        title_row.append(&subtitle);
        center.append(&title_row);
    }

    if app.state.mode == crate::ui::Mode::Trash {
        build_trash_content(shared, app, &center);
    } else if app.state.network_panel.is_some() {
        build_network_panel(shared, app, &center);
    } else {
        match app.state.browse.status().clone() {
            BrowseStatus::Loading => {
                let (card, _) =
                    state_card("loading-state", "正在读取工作卷", "等待当前目录", "", None);
                center.append(&card);
            }
            BrowseStatus::Unavailable { reason } => {
                build_unavailable(shared, app, &center, &reason);
            }
            BrowseStatus::Empty => {
                build_empty(shared, app, &center);
            }
            BrowseStatus::NoMatch { query } => {
                build_no_match(shared, app, &center, &query);
            }
            BrowseStatus::Ready => {
                let collection = collection::build_collection(shared, app);
                collection.set_vexpand(true);
                center.append(&collection);
            }
        }
    }

    if app.state.show_jobs {
        build_jobs_panel(shared, app, &center);
    }
}

fn attach_blank_to(
    shared: &SharedApp,
    container: &impl IsA<gtk4::Widget>,
    local_dir: Option<PathBuf>,
) {
    container.set_focusable(true);
    if let Some(dir) = local_dir {
        collection::attach_drop_target_public(container, shared, dir);
    }
    let click = GestureClick::new();
    click.set_button(3);
    click.set_propagation_phase(PropagationPhase::Capture);
    let weak = Rc::downgrade(shared);
    click.connect_pressed(move |_, _, _, _| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        defer_render(&shared, |app| app.open_blank_menu());
    });
    container.add_controller(click);
}

fn state_card(
    name: &str,
    title_text: &str,
    detail_text: &str,
    tone_class: &str,
    icon_name: Option<&str>,
) -> (GtkBox, GtkBox) {
    let card = GtkBox::new(Orientation::Horizontal, 12);
    card.set_widget_name(name);
    card.add_css_class("files-state-card");
    if !tone_class.is_empty() {
        card.add_css_class(tone_class);
    }
    card.set_halign(Align::Fill);
    card.set_hexpand(true);
    card.set_margin_top(6);
    card.set_margin_bottom(6);
    card.set_margin_start(12);
    card.set_margin_end(12);
    if let Some(icon_name) = icon_name {
        let icon = Image::from_icon_name(icon_name);
        icon.set_pixel_size(20);
        icon.set_valign(Align::Start);
        icon.set_halign(Align::Start);
        icon.add_css_class("files-state-icon");
        card.append(&icon);
    }
    let text = GtkBox::new(Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(Align::Center);
    let title = Label::new(Some(title_text));
    title.add_css_class("files-state-title");
    title.set_xalign(0.0);
    title.set_halign(Align::Start);
    text.append(&title);
    if !detail_text.is_empty() {
        let detail = Label::new(Some(detail_text));
        detail.add_css_class("files-state-detail");
        detail.set_xalign(0.0);
        detail.set_halign(Align::Start);
        detail.set_wrap(true);
        text.append(&detail);
    }
    card.append(&text);
    let actions = GtkBox::new(Orientation::Horizontal, 6);
    actions.set_valign(Align::Center);
    actions.set_halign(Align::End);
    card.append(&actions);
    (card, actions)
}

fn build_empty(shared: &SharedApp, app: &mut App, center: &GtkBox) {
    let local = app.state.browse.location().local_path().is_some();
    let hidden_count = app.state.browse.all_entries().len();
    let detail_text = if hidden_count > 0 && local {
        format!("当前没有选中项目；{hidden_count} 个隐藏项目")
    } else if local {
        "当前没有选中项目".to_string()
    } else {
        "只读浏览".to_string()
    };
    let (state, actions) = state_card("empty-state", "此目录为空", &detail_text, "", None);
    let local_dir = app
        .state
        .browse
        .location()
        .local_path()
        .map(|path| path.to_path_buf());
    if let Some(dir) = &local_dir {
        add_plain_button(shared, &actions, "新建文件夹", "empty-new-folder", {
            let dir = dir.clone();
            move |app| app.request_new_folder_in(dir.clone())
        });
    }
    attach_blank_to(shared, &state, local_dir);
    state.update_property(&[
        Property::Label("此目录为空"),
        Property::Description(&detail_text),
    ]);
    center.append(&state);
}

fn build_no_match(shared: &SharedApp, app: &mut App, center: &GtkBox, query: &str) {
    let detail_text = format!("查询 {query}");
    let (state, actions) = state_card("nomatch-state", "没有匹配的名称", &detail_text, "", None);
    add_plain_button(shared, &actions, "清除查询", "nomatch-clear", |app| {
        app.clear_query();
    });
    let local_dir = app
        .state
        .browse
        .location()
        .local_path()
        .map(|path| path.to_path_buf());
    attach_blank_to(shared, &state, local_dir);
    state.update_property(&[
        Property::Label("没有匹配的名称"),
        Property::Description(&detail_text),
    ]);
    center.append(&state);
}

fn build_unavailable(
    shared: &SharedApp,
    app: &mut App,
    center: &GtkBox,
    reason: &crate::browse::UnavailableReason,
) {
    let (title_text, detail_text, tone, icon, retry, home) = match reason {
        UnavailableReason::VolumeRemoved(_) => (
            "工作卷已卸载",
            "当前位置不可用",
            "files-state-card-warning",
            Some("dialog-warning-symbolic"),
            false,
            true,
        ),
        UnavailableReason::PermissionDenied(_) => (
            "无法读取目录",
            "没有访问权限",
            "files-state-card-error",
            Some("dialog-error-symbolic"),
            false,
            true,
        ),
        UnavailableReason::NetworkUnavailable(_) => (
            "连接中断",
            "旧选区已撤下",
            "files-state-card-warning",
            Some("dialog-warning-symbolic"),
            true,
            true,
        ),
        UnavailableReason::InvalidAddress(_) => (
            "地址无效",
            "请输入 smb:// 或 sftp:// 地址",
            "files-state-card-error",
            Some("dialog-error-symbolic"),
            false,
            true,
        ),
        UnavailableReason::NotADirectory(_) => (
            "地址无效",
            "该地址不是目录",
            "files-state-card-error",
            Some("dialog-error-symbolic"),
            false,
            true,
        ),
        UnavailableReason::ReadFailed(_) => (
            "无法读取目录",
            "请检查访问权限后重试",
            "files-state-card-error",
            Some("dialog-error-symbolic"),
            true,
            true,
        ),
    };
    let (state, actions) = state_card("unavailable-state", title_text, detail_text, tone, icon);
    if app.state.narrow {
        state.set_orientation(Orientation::Vertical);
        actions.set_halign(Align::End);
    }
    if let Some(title) = collect_widgets(&state, &|child| child.css_name() == "files-state-title")
        .into_iter()
        .next()
    {
        title.set_widget_name("unavailable-title");
    }
    if retry {
        add_plain_button(shared, &actions, "重试", "unavailable-retry", |app| {
            app.retry_current();
        });
    }
    if home {
        add_plain_button(
            shared,
            &actions,
            "返回本地位置",
            "unavailable-home",
            |app| {
                app.navigate_home();
            },
        );
    }
    let accessible_detail = reason.detail().to_string();
    state.update_property(&[
        Property::Label(title_text),
        Property::Description(&accessible_detail),
    ]);
    center.append(&state);
    let _ = app;
}

fn build_network_panel(shared: &SharedApp, app: &mut App, center: &GtkBox) {
    let Some(panel) = app.state.network_panel.clone() else {
        return;
    };
    let wrap = GtkBox::new(Orientation::Vertical, 8);
    wrap.set_widget_name("network-panel");
    wrap.set_hexpand(true);
    wrap.set_margin_start(12);
    wrap.set_margin_end(12);
    wrap.set_margin_top(8);
    let card = GtkBox::new(Orientation::Vertical, 6);
    card.add_css_class("files-network-card");
    let title = Label::new(Some("网络地址"));
    title.add_css_class("files-state-title");
    title.set_xalign(0.0);
    card.append(&title);
    let scope = Label::new(Some("只读浏览 · 仅访问已授权目录"));
    scope.add_css_class("files-secondary");
    scope.set_xalign(0.0);
    scope.set_wrap(true);
    card.append(&scope);
    let entry = GtkEntry::new();
    entry.set_widget_name("network-entry");
    entry.set_placeholder_text(Some("smb://nas/share 或 sftp://host/path"));
    entry.set_text(&panel.address);
    entry.set_hexpand(true);
    entry.update_property(&[Property::Label("网络地址")]);
    let entry_for_submit = entry.clone();
    let weak = Rc::downgrade(shared);
    let entry_for_enter = entry.clone();
    entry.connect_activate(move |_| {
        let text = entry_for_enter.text().to_string();
        let Some(shared) = weak.upgrade() else {
            return;
        };
        defer_render(&shared, move |app| app.visit_network_address(&text));
    });
    card.append(&entry);
    let submit = visual_button(
        "network-submit",
        "访问",
        "访问",
        None,
        0,
        &["files-surface-button"],
    );
    submit.set_hexpand(true);
    fill_visual(&submit);
    let weak = Rc::downgrade(shared);
    submit.connect_clicked(move |_| {
        let text = entry_for_submit.text().to_string();
        let Some(shared) = weak.upgrade() else {
            return;
        };
        defer_render(&shared, move |app| app.visit_network_address(&text));
    });
    card.append(&submit);
    wrap.append(&card);
    if let Some(error) = &panel.error {
        let (title, detail) = error
            .split_once('：')
            .map(|(title, detail)| (title.to_string(), detail.to_string()))
            .unwrap_or_else(|| ("地址无效".to_string(), error.clone()));
        let retry = !title.contains("地址无效") && !title.contains("本地路径请从地址栏打开");
        let (error_card, actions) = state_card(
            "network-error",
            &title,
            &detail,
            "files-state-card-error",
            Some("dialog-error-symbolic"),
        );
        if app.state.narrow {
            error_card.set_orientation(Orientation::Vertical);
            actions.set_halign(Align::End);
        }
        if retry {
            let address = panel.address.clone();
            add_plain_button(shared, &actions, "重试", "network-retry", move |app| {
                app.visit_network_address(&address);
            });
        }
        add_plain_button(
            shared,
            &actions,
            "返回本地位置",
            "network-panel-home",
            |app| {
                app.navigate_home();
            },
        );
        if let Some(detail_label) = collect_widgets(&error_card, &|child| {
            child.css_name() == "files-state-detail"
        })
        .into_iter()
        .next()
        {
            detail_label.set_widget_name("network-error");
        }
        wrap.append(&error_card);
    }
    center.append(&wrap);
    let _ = app;
}

fn build_trash_content(shared: &SharedApp, app: &mut App, center: &GtkBox) {
    let actions = FlowBox::new();
    actions.set_selection_mode(SelectionMode::None);
    actions.set_max_children_per_line(if app.state.narrow { 2 } else { 6 });
    actions.set_hexpand(true);
    add_visual_button(
        shared,
        &actions,
        "focus:action:trash.restore",
        "恢复选中项",
        "恢复选中项",
        Some("edit-undo-symbolic"),
        18,
        ButtonState::when(!app.state.trash_selected.is_empty(), "未选择回收站项目"),
        &["files-surface-button"],
        |app| app.restore_selected_trash(),
    );
    add_visual_button(
        shared,
        &actions,
        "focus:action:trash.empty",
        "清空回收站",
        "清空回收站",
        Some("user-trash-symbolic"),
        18,
        ButtonState::when(!app.state.trash_entries.is_empty(), "回收站为空"),
        &["files-surface-button"],
        |app| {
            if !app.state.trash_entries.is_empty() {
                if let Some(scope) = app.state.trash_scope.clone() {
                    app.state.prompt = Some(PromptState::EmptyTrash {
                        scope_dir: scope.trash_dir,
                        entries: app.state.trash_entries.clone(),
                    });
                    app.focus_after_render = Some("dialog-cancel".to_string());
                }
            }
        },
    );
    center.append(&actions);

    let entries = app.state.trash_entries.clone();
    if entries.is_empty() {
        let (state, _) = state_card(
            "trash-empty-state",
            "回收站为空",
            "删除到回收站的项目会出现在这里；空白处右键可打开回收站菜单",
            "",
            None,
        );
        attach_blank_to(shared, &state, None);
        center.append(&state);
        return;
    }

    let scroller = ScrolledWindow::new();
    scroller.set_vexpand(true);
    scroller.set_hexpand(true);
    scroller.set_policy(PolicyType::Automatic, PolicyType::Automatic);
    scroller.set_min_content_height(60);
    let list = GtkBox::new(Orientation::Vertical, 4);
    list.set_hexpand(true);
    list.set_vexpand(true);
    for (index, entry) in entries.iter().enumerate() {
        let row = GtkBox::new(Orientation::Horizontal, 8);
        row.set_widget_name(&format!("trash-row:{index}"));
        row.add_css_class("files-collection-row");
        if app.state.trash_selected.contains(&entry.name) {
            row.add_css_class("files-row-selected");
        }
        let check = gtk4::CheckButton::new();
        let text = format!(
            "{} — 原位置 {}（{}）",
            entry.name,
            entry.original_path.display(),
            entry.deletion_date
        );
        let label = Label::new(Some(&text));
        label.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        label.set_max_width_chars(52);
        label.set_tooltip_text(Some(&text));
        check.set_child(Some(&label));
        check.set_widget_name(&format!("trash-row-{index}"));
        check.set_active(app.state.trash_selected.contains(&entry.name));
        let name = entry.name.clone();
        let weak = Rc::downgrade(shared);
        check.connect_toggled(move |check| {
            let active = check.is_active();
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let name = name.clone();
            defer_dynamic(&shared, move |app| {
                if active {
                    app.state.trash_selected.insert(name.clone());
                } else {
                    app.state.trash_selected.remove(&name);
                }
                app.focus_after_render = Some("trash-view".to_string());
            });
        });
        row.append(&check);
        let right = GestureClick::new();
        right.set_button(3);
        let name = entry.name.clone();
        let weak = Rc::downgrade(shared);
        right.connect_pressed(move |_, _, _, _| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let name = name.clone();
            defer_render(&shared, move |app| {
                app.state.trash_selected.clear();
                app.state.trash_selected.insert(name.clone());
                app.open_blank_menu();
            });
        });
        row.add_controller(right);
        list.append(&row);
    }
    let spacer = GtkBox::new(Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    spacer.set_size_request(-1, 120);
    attach_blank_to(shared, &spacer, None);
    list.append(&spacer);
    scroller.set_child(Some(&list));
    scroller.set_widget_name("trash-view");
    center.append(&scroller);
}

fn job_fraction(job: &Job) -> f64 {
    if job.items.is_empty() {
        return 0.0;
    }
    let total: f64 = job
        .items
        .iter()
        .map(|item| match &item.state {
            ItemState::Committed { .. } => 1.0,
            ItemState::InProgress {
                done,
                total: Some(total),
            } if *total > 0 => (*done as f64 / *total as f64).clamp(0.0, 1.0),
            _ => 0.0,
        })
        .sum();
    total / job.items.len() as f64
}

fn job_phase_label(job: &Job) -> String {
    match job.phase {
        JobPhase::Rejected => match &job.error {
            Some(error) => format!("未开始：{error}"),
            None => "未开始".to_string(),
        },
        JobPhase::AwaitingConflict => "等待冲突决定".to_string(),
        JobPhase::Running => "进行中".to_string(),
        JobPhase::Finished => "已完成".to_string(),
        JobPhase::Cancelled => "已停止".to_string(),
    }
}

fn job_item_state_label(state: &ItemState) -> String {
    match state {
        ItemState::Committed { .. } => "已提交".to_string(),
        ItemState::Cancelled => "未提交 · 已取消".to_string(),
        ItemState::Failed { reason } => format!("失败 · {reason}"),
        ItemState::Skipped { reason } => format!("已跳过 · {reason}"),
        other => other.label(),
    }
}

fn short_path_label(app: &App, path: &std::path::Path) -> String {
    if let Ok(relative) = path.strip_prefix(&app.state.home) {
        let parts: Vec<String> = relative
            .components()
            .filter_map(|component| component.as_os_str().to_str().map(str::to_string))
            .collect();
        if parts.is_empty() {
            return "主目录".to_string();
        }
        return format!("~/{}", parts.join(" › "));
    }
    let parts: Vec<String> = path
        .components()
        .filter_map(|component| component.as_os_str().to_str().map(str::to_string))
        .collect();
    let start = parts.len().saturating_sub(3);
    parts[start..].join(" › ")
}

fn build_jobs_panel(shared: &SharedApp, app: &mut App, center: &GtkBox) {
    let jobs = app.state.jobs.clone();
    let scroller = ScrolledWindow::new();
    scroller.set_policy(PolicyType::Never, PolicyType::Automatic);
    scroller.set_propagate_natural_height(true);
    scroller.set_min_content_height(80);
    scroller.set_max_content_height(220);
    scroller.set_vexpand(false);
    let panel = GtkBox::new(Orientation::Vertical, 8);
    panel.set_widget_name("jobs-panel");
    panel.add_css_class("files-jobs-panel");

    if jobs.is_empty() {
        let header = GtkBox::new(Orientation::Horizontal, 6);
        let title = Label::new(Some("文件作业"));
        title.add_css_class("files-job-title");
        title.set_hexpand(true);
        title.set_xalign(0.0);
        header.append(&title);
        add_plain_button(shared, &header, "关闭", "jobs-close", |app| {
            app.toggle_jobs();
        });
        panel.append(&header);
        let empty = Label::new(Some("暂无作业"));
        empty.add_css_class("files-secondary");
        empty.set_xalign(0.0);
        panel.append(&empty);
    }

    for (index, job) in jobs.iter().enumerate() {
        let card = GtkBox::new(Orientation::Vertical, 6);
        card.set_widget_name(&format!("job-{index}"));
        card.add_css_class("files-job-card");
        let head = GtkBox::new(Orientation::Horizontal, 6);
        let title = Label::new(Some(&format!("文件作业  /  {}", job_phase_label(job))));
        title.set_widget_name(&format!("job-title-{index}"));
        title.add_css_class("files-job-title");
        title.set_hexpand(true);
        title.set_xalign(0.0);
        title.set_wrap(true);
        head.append(&title);
        if index == 0 {
            add_plain_button(shared, &head, "关闭", "jobs-close", |app| {
                app.toggle_jobs();
            });
        }
        card.append(&head);

        let summary = Label::new(Some(&format!(
            "{}到{}  ·  {} 项中 {} 项已提交",
            job.kind.label(),
            short_path_label(app, &job.target_dir),
            job.items.len(),
            job.committed_count()
        )));
        summary.set_widget_name(&format!("job-summary-{index}"));
        summary.add_css_class("files-job-summary");
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        card.append(&summary);

        let progress = ProgressBar::new();
        progress.set_fraction(job_fraction(job));
        progress.set_show_text(false);
        progress.set_valign(Align::Center);
        progress.add_css_class("files-job-progress");
        card.append(&progress);

        for item in &job.items {
            let item_row = GtkBox::new(Orientation::Horizontal, 6);
            let source_name = item
                .source
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.to_string())
                .unwrap_or_else(|| item.source.display().to_string());
            let name = Label::new(Some(&source_name));
            name.add_css_class("files-job-item-name");
            name.set_hexpand(true);
            name.set_xalign(0.0);
            name.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
            item_row.append(&name);
            let state_label = Label::new(Some(&job_item_state_label(&item.state)));
            state_label.add_css_class("files-job-item-state");
            match &item.state {
                ItemState::Committed { .. } => state_label.add_css_class("files-success-text"),
                ItemState::Failed { .. } => state_label.add_css_class("files-error-text"),
                _ => {}
            }
            state_label.set_wrap(true);
            state_label.set_max_width_chars(32);
            state_label.set_xalign(1.0);
            item_row.append(&state_label);
            card.append(&item_row);
        }

        let controls = GtkBox::new(Orientation::Horizontal, 6);
        let conflicts = job.conflicts();
        if !conflicts.is_empty() {
            let conflict_label = Label::new(Some(&format!("待处理冲突 {} 项", conflicts.len())));
            conflict_label.add_css_class("files-warning-text");
            controls.append(&conflict_label);
            let index_for_button = index;
            add_plain_button(
                shared,
                &controls,
                "处理冲突",
                &format!("job-resolve-{index}"),
                move |app| {
                    app.state.prompt = Some(PromptState::Conflict {
                        job_index: index_for_button,
                    });
                    app.focus_after_render = Some("conflict-cancel".to_string());
                },
            );
        }
        let is_active = app.state.active_jobs.contains_job(index);
        let cancel = visual_button(
            &format!("job-cancel-{index}"),
            "取消作业",
            "取消",
            None,
            18,
            &["files-surface-button"],
        );
        if !is_active {
            cancel.set_sensitive(false);
            cancel.set_tooltip_text(Some("作业未在进行"));
            cancel.update_property(&[Property::Description("作业未在进行")]);
        }
        let weak = Rc::downgrade(shared);
        cancel.connect_clicked(move |_| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            defer_dynamic(&shared, move |app| app.cancel_job(index));
        });
        controls.append(&cancel);
        if !is_active {
            let reason = Label::new(Some("作业未在进行"));
            reason.set_widget_name(&format!("reason:job-cancel-{index}"));
            reason.add_css_class("files-secondary");
            reason.set_focusable(false);
            controls.append(&reason);
        }
        let undo = visual_button(
            &format!("job-undo-{index}"),
            "撤销",
            "撤销",
            None,
            18,
            &["files-surface-button"],
        );
        let undo_reason = if is_active {
            Some("作业进行中，完成后可撤销")
        } else if job.committed_count() == 0 {
            Some("没有可撤销的已提交项目")
        } else {
            None
        };
        if let Some(reason) = undo_reason {
            undo.set_sensitive(false);
            undo.set_tooltip_text(Some(reason));
            undo.update_property(&[Property::Description(reason)]);
        }
        let weak = Rc::downgrade(shared);
        undo.connect_clicked(move |_| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            defer_render(&shared, move |app| app.undo_job(index));
        });
        controls.append(&undo);
        if let Some(reason) = undo_reason {
            let label = Label::new(Some(reason));
            label.set_widget_name(&format!("reason:job-undo-{index}"));
            label.add_css_class("files-secondary");
            label.set_focusable(false);
            controls.append(&label);
        }
        card.append(&controls);
        panel.append(&card);
    }
    scroller.set_child(Some(&panel));
    center.append(&scroller);
}

fn build_properties(shared: &SharedApp, app: &mut App) {
    let panel = app.ui.properties.clone();
    panel.set_widget_name("properties-panel");
    panel.set_orientation(Orientation::Vertical);
    panel.set_spacing(10);
    panel.set_size_request(if app.state.narrow { -1 } else { 280 }, -1);
    panel.set_hexpand(false);
    let header = GtkBox::new(Orientation::Horizontal, 6);
    let title = Label::new(Some("属性"));
    title.add_css_class("files-properties-title");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    header.append(&title);
    add_plain_button(shared, &header, "关闭", "close-properties", |app| {
        app.close_properties();
    });
    panel.append(&header);
    match &app.state.properties {
        Some(Ok(snapshot)) => {
            if let Some(target) = app.state.property_target.clone() {
                append_properties_preview(&panel, app, &target);
            }
            let rows: Vec<PropertyRow> = snapshot.rows.clone();
            for (index, row) in rows.iter().enumerate() {
                append_property_row(&panel, index, row);
            }
        }
        Some(Err(reason)) => {
            let heading = Label::new(Some("无法读取属性"));
            heading.add_css_class("files-error-text");
            heading.set_xalign(0.0);
            panel.append(&heading);
            let detail = Label::new(Some(reason));
            detail.set_widget_name("property-error");
            detail.add_css_class("files-error-text");
            detail.set_wrap(true);
            detail.set_xalign(0.0);
            panel.append(&detail);
        }
        None => {
            let empty = Label::new(Some("未选择项目"));
            empty.add_css_class("files-secondary");
            empty.set_xalign(0.0);
            panel.append(&empty);
        }
    }
}

fn append_property_row(panel: &GtkBox, index: usize, row: &PropertyRow) {
    let row_box = GtkBox::new(Orientation::Horizontal, 8);
    row_box.set_widget_name(&format!("property-row-{index}"));
    if row.label == "名称" {
        let value = Label::new(Some(&row.value.text()));
        value.add_css_class("files-properties-name");
        value.set_wrap(true);
        value.set_hexpand(true);
        value.set_xalign(0.0);
        if !row.value.is_available() {
            value.add_css_class("files-warning-text");
        }
        row_box.append(&value);
    } else if row.label == "所在位置" || row.label == "类型" {
        let value = Label::new(Some(&row.value.text()));
        value.add_css_class("files-properties-sub");
        value.set_wrap(true);
        value.set_hexpand(true);
        value.set_xalign(0.0);
        if !row.value.is_available() {
            value.add_css_class("files-warning-text");
        }
        row_box.append(&value);
    } else {
        let label = Label::new(Some(row.label));
        label.add_css_class("files-property-label");
        label.set_xalign(0.0);
        row_box.append(&label);
        let value = Label::new(Some(&row.value.text()));
        value.add_css_class("files-property-value");
        value.set_wrap(true);
        value.set_max_width_chars(14);
        value.set_hexpand(true);
        value.set_xalign(0.0);
        if !row.value.is_available() {
            value.add_css_class("files-warning-text");
        }
        row_box.append(&value);
    }
    row_box.update_property(&[Property::Label(&format!(
        "{}：{}",
        row.label,
        row.value.text()
    ))]);
    panel.append(&row_box);
}

fn append_properties_preview(panel: &GtkBox, app: &App, target: &std::path::Path) {
    let preview = GtkBox::new(Orientation::Vertical, 0);
    preview.add_css_class("files-properties-preview");
    preview.set_halign(Align::Center);
    preview.set_valign(Align::Center);
    let mut shown = false;
    if target.is_absolute() {
        if let Some(bytes) = crate::filesystem::preview::thumbnail_for(target, &app.state.preview) {
            let glib_bytes = glib::Bytes::from(&bytes[..]);
            if let Ok(texture) = gdk::Texture::from_bytes(&glib_bytes) {
                let image = Image::from_paintable(Some(&texture));
                image.set_pixel_size(140);
                image.set_widget_name("properties-preview");
                preview.append(&image);
                shown = true;
            }
        }
    }
    if !shown {
        let kind = fs::symlink_metadata(target)
            .ok()
            .map(|meta| {
                if meta.is_dir() {
                    crate::entry::EntryKind::Directory
                } else if meta.file_type().is_symlink() {
                    crate::entry::EntryKind::Symlink
                } else if meta.is_file() {
                    crate::entry::EntryKind::File
                } else {
                    crate::entry::EntryKind::Other
                }
            })
            .unwrap_or(crate::entry::EntryKind::Other);
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let icon = Image::from_icon_name(crate::ui::theme::icon_name_for(kind, name));
        icon.set_pixel_size(64);
        icon.add_css_class("files-entry-icon");
        preview.append(&icon);
    }
    panel.append(&preview);
}

fn build_feedback(shared: &SharedApp, app: &mut App) {
    let bar = app.ui.feedback.clone();
    let Some(message) = app.state.message.clone() else {
        return;
    };
    let card = GtkBox::new(Orientation::Horizontal, 8);
    card.set_widget_name("feedback-bar");
    card.add_css_class(match message.severity {
        MessageSeverity::Info => "files-banner-info",
        MessageSeverity::Success => "files-banner-success",
        MessageSeverity::Warning => "files-banner-warning",
        MessageSeverity::Error => "files-banner-error",
    });
    let icon = Image::from_icon_name(severity_icon(message.severity));
    icon.set_pixel_size(20);
    icon.set_valign(Align::Start);
    icon.add_css_class("files-feedback-icon");
    card.append(&icon);
    let text = GtkBox::new(Orientation::Vertical, 2);
    text.set_hexpand(true);
    let title = Label::new(Some(&message.title));
    title.set_widget_name("feedback-title");
    title.add_css_class("files-pane-title");
    title.set_xalign(0.0);
    text.append(&title);
    let body = Label::new(Some(&message.body));
    body.set_widget_name("feedback-body");
    body.add_css_class("files-secondary");
    body.set_wrap(true);
    body.set_xalign(0.0);
    text.append(&body);
    card.append(&text);
    add_visual_button(
        shared,
        &card,
        "feedback-dismiss",
        "关闭",
        "关闭",
        Some("window-close-symbolic"),
        18,
        ButtonState::enabled(),
        &["files-surface-button"],
        |app| app.dismiss_message(),
    );
    bar.append(&card);
    let _ = app;
}

fn severity_icon(severity: MessageSeverity) -> &'static str {
    match severity {
        MessageSeverity::Info => "dialog-information-symbolic",
        MessageSeverity::Success => "object-select-symbolic",
        MessageSeverity::Warning => "dialog-warning-symbolic",
        MessageSeverity::Error => "dialog-error-symbolic",
    }
}

fn handoff_location_label(app: &App, operation: &crate::handoff::HandoffOperation) -> String {
    let path = &operation.request.binding.path;
    let name = operation
        .request
        .display_value
        .clone()
        .unwrap_or_else(|| path.display().to_string());
    if let Some(volume) = &app.state.volume {
        if path == &volume.mount_point {
            return "工作卷".to_string();
        }
        if path.starts_with(&volume.mount_point) {
            return format!("工作卷　›　{name}");
        }
    }
    if path.starts_with(&app.state.home) && name != "主目录" {
        return format!("主目录　›　{name}");
    }
    name
}

fn handoff_detail(app: &App, operation: &crate::handoff::HandoffOperation) -> String {
    let display = handoff_location_label(app, operation);
    match &operation.stage {
        HandoffStage::Pending { .. } => display,
        HandoffStage::Dispatched { .. } => "关闭提示不会关闭终端".to_string(),
        HandoffStage::Entered { display_path } => format!(
            "终端已确认进入目录：{}",
            display_path.as_deref().unwrap_or(&display)
        ),
        HandoffStage::Cancelled => "派发前已取消".to_string(),
        HandoffStage::Unknown => "正在核对本次打开操作".to_string(),
        HandoffStage::Failed(reason) => match reason {
            FailureReason::DirectoryChanged => "请刷新后重新选择目录。".to_string(),
            FailureReason::VolumeUnmounted => "请恢复卷并重新打开".to_string(),
            FailureReason::PermissionDenied => "无法访问该目录".to_string(),
            FailureReason::LocationTypeUnsupported => "仅有临时文档访问权".to_string(),
            FailureReason::CannotOpenInSession => "请检查当前会话".to_string(),
            FailureReason::TerminalLaunchFailed => "请重新选择目录".to_string(),
        },
    }
}

fn handoff_banner_class(stage: &HandoffStage) -> &'static str {
    match stage {
        HandoffStage::Entered { .. } => "files-banner-success",
        HandoffStage::Unknown => "files-banner-warning",
        HandoffStage::Failed(FailureReason::DirectoryChanged) => "files-banner-neutral",
        HandoffStage::Failed(FailureReason::LocationTypeUnsupported) => "files-banner-warning",
        HandoffStage::Failed(_) => "files-banner-error",
        _ => "files-banner-neutral",
    }
}

fn handoff_icon(stage: &HandoffStage) -> Option<&'static str> {
    match stage {
        HandoffStage::Pending { .. } | HandoffStage::Dispatched { .. } => {
            Some("utilities-terminal-symbolic")
        }
        HandoffStage::Entered { .. } => Some("object-select-symbolic"),
        HandoffStage::Unknown | HandoffStage::Failed(_) => Some("dialog-warning-symbolic"),
        HandoffStage::Cancelled => None,
    }
}

fn build_handoff_bar(shared: &SharedApp, app: &mut App) {
    let bar = app.ui.handoff_bar.clone();
    if !app.state.handoff_visible {
        return;
    }
    let Some(operation) = app.state.handoff.active().cloned() else {
        return;
    };
    let card = GtkBox::new(Orientation::Vertical, 4);
    card.set_widget_name("handoff-bar");
    card.add_css_class(handoff_banner_class(&operation.stage));
    card.add_css_class("files-handoff-card");
    let top = GtkBox::new(Orientation::Horizontal, 8);
    let icon_size = if matches!(operation.stage, HandoffStage::Pending { .. }) {
        32
    } else {
        20
    };
    if let Some(icon_name) = handoff_icon(&operation.stage) {
        let icon = Image::from_icon_name(icon_name);
        icon.set_pixel_size(icon_size);
        icon.set_valign(Align::Center);
        icon.add_css_class("files-feedback-icon");
        top.append(&icon);
    }
    let title = Label::new(Some(&operation.stage.title()));
    title.set_widget_name("handoff-title");
    title.add_css_class("files-handoff-title");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    top.append(&title);
    let actions = FlowBox::new();
    actions.set_selection_mode(SelectionMode::None);
    actions.set_homogeneous(false);
    actions.set_max_children_per_line(3);
    actions.set_valign(Align::Center);
    actions.set_halign(Align::End);
    match &operation.stage {
        HandoffStage::Pending { .. } => {
            add_visual_button(
                shared,
                &actions,
                "focus:action:handoff.cancel",
                "取消",
                "取消",
                None,
                0,
                ButtonState::enabled(),
                &["files-surface-button"],
                |app| app.handoff_cancel(),
            );
        }
        HandoffStage::Unknown => {
            add_visual_button(
                shared,
                &actions,
                "focus:action:handoff.refresh",
                "查看结果",
                "查看结果",
                None,
                0,
                ButtonState::enabled(),
                &["files-surface-button"],
                |app| app.handoff_refresh(),
            );
        }
        HandoffStage::Failed(FailureReason::DirectoryChanged | FailureReason::VolumeUnmounted) => {
            add_visual_button(
                shared,
                &actions,
                "handoff-refresh-list",
                "刷新当前列表",
                "刷新当前列表",
                None,
                0,
                ButtonState::enabled(),
                &["files-surface-button"],
                |app| app.handoff_refresh_list(),
            );
        }
        HandoffStage::Failed(FailureReason::LocationTypeUnsupported) => {
            add_visual_button(
                shared,
                &actions,
                "focus:action:handoff.home",
                "返回本地位置",
                "返回本地位置",
                None,
                0,
                ButtonState::enabled(),
                &["files-surface-button"],
                |app| app.navigate_home(),
            );
        }
        _ => {
            add_visual_button(
                shared,
                &actions,
                "focus:action:handoff.dismiss",
                "关闭",
                "关闭",
                None,
                0,
                ButtonState::enabled(),
                &["files-surface-button"],
                |app| app.handoff_dismiss(),
            );
        }
    }
    top.append(&actions);
    card.append(&top);

    if matches!(
        operation.stage,
        HandoffStage::Failed(FailureReason::LocationTypeUnsupported)
    ) {
        let target = Label::new(Some(&format!(
            "{} · 网络位置 · 只读浏览",
            handoff_location_label(app, &operation)
        )));
        target.add_css_class("files-handoff-target");
        target.set_wrap(true);
        target.set_xalign(0.0);
        card.append(&target);
    }
    let detail = Label::new(Some(&handoff_detail(app, &operation)));
    detail.set_widget_name("handoff-detail");
    detail.add_css_class("files-handoff-detail");
    detail.set_wrap(true);
    detail.set_xalign(0.0);
    card.append(&detail);
    bar.append(&card);
}

fn build_status_bar(_shared: &SharedApp, app: &mut App) {
    let bar = app.ui.status_bar.clone();
    let browse = &app.state.browse;
    let narrow = app.state.narrow;
    bar.set_visible(!narrow);
    let status_text = if app.state.mode == crate::ui::Mode::Trash {
        format!("回收站 · {} 项", app.state.trash_entries.len())
    } else {
        match browse.status() {
            BrowseStatus::Unavailable { reason } => reason.title().to_string(),
            BrowseStatus::Empty => "此目录为空".to_string(),
            BrowseStatus::NoMatch { query } => format!("无匹配：{query}"),
            BrowseStatus::Loading => "正在读取目录…".to_string(),
            BrowseStatus::Ready => {
                let location = browse.location();
                let count = browse.entries().len();
                match location {
                    Location::Network(network) => {
                        format!("只读浏览 · {} · 共 {} 项", network.uri.raw, count)
                    }
                    _ => format!("{count} 个项目"),
                }
            }
        }
    };
    let left = GtkBox::new(Orientation::Horizontal, 6);
    left.set_hexpand(true);
    left.set_valign(Align::Center);
    let status = Label::new(Some(&status_text));
    status.set_widget_name("status-text");
    status.set_xalign(0.0);
    status.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    left.append(&status);
    let selection = if app.state.mode == crate::ui::Mode::Trash {
        app.state.trash_selected.len()
    } else {
        app.state.browse.selection().len()
    };
    let separator = Label::new(Some("/"));
    separator.add_css_class("files-secondary");
    left.append(&separator);
    let selected = Label::new(Some(&format!("已选中 {selection} 项")));
    selected.set_widget_name("selection-status");
    selected.add_css_class("files-selected-count");
    selected.update_property(&[Property::Label(&format!("已选中 {selection} 项"))]);
    left.append(&selected);
    bar.append(&left);
    if !narrow
        && app.state.mode != crate::ui::Mode::Trash
        && app.state.network_panel.is_none()
        && matches!(browse.location(), Location::Local(_))
    {
        let text = app
            .state
            .volume_usage
            .as_ref()
            .map(|usage| usage.status_text())
            .unwrap_or_else(|| "空间读数不可用".to_string());
        let volume = Label::new(Some(&text));
        volume.set_widget_name("volume-usage");
        volume.add_css_class("files-secondary");
        bar.append(&volume);
    }
}

pub(crate) fn sort_key(sort: SortOrder) -> String {
    let field = match sort.field {
        SortField::Name => "name",
        SortField::Size => "size",
        SortField::Modified => "modified",
    };
    let direction = match sort.direction {
        SortDirection::Ascending => "asc",
        SortDirection::Descending => "desc",
    };
    format!("{field}-{direction}")
}

fn sort_from_key(key: &str) -> Option<SortOrder> {
    let (field, direction) = key.split_once('-')?;
    let field = match field {
        "name" => SortField::Name,
        "size" => SortField::Size,
        "modified" => SortField::Modified,
        _ => return None,
    };
    let direction = match direction {
        "asc" => SortDirection::Ascending,
        "desc" => SortDirection::Descending,
        _ => return None,
    };
    Some(SortOrder { field, direction })
}

fn build_popovers(shared: &SharedApp, app: &mut App) {
    if app.state.context_menu.is_some() {
        build_context_menu(shared, app);
    }
    if app.state.sort_popover_open {
        build_sort_popover(shared, app);
    }
    if app.state.more_paths_open {
        build_more_paths_popover(shared, app);
    }
}

fn attach_popover_escape(shared: &SharedApp, content: &impl IsA<gtk4::Widget>) {
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    let weak = Rc::downgrade(shared);
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(shared) = weak.upgrade() {
                defer_render(&shared, |app| app.close_menu());
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    content.add_controller(keys);
}

fn attach_popover_keys(
    shared: &SharedApp,
    content: &impl IsA<gtk4::Widget>,
    buttons: Vec<GtkButton>,
) {
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    let weak = Rc::downgrade(shared);
    keys.connect_key_pressed(move |_, key, _, _| match key {
        gdk::Key::Escape => {
            if let Some(shared) = weak.upgrade() {
                defer_render(&shared, |app| app.close_menu());
            }
            glib::Propagation::Stop
        }
        gdk::Key::Up | gdk::Key::Down | gdk::Key::Home | gdk::Key::End => {
            let enabled: Vec<&GtkButton> = buttons
                .iter()
                .filter(|button| button.is_sensitive())
                .collect();
            if enabled.is_empty() {
                return glib::Propagation::Proceed;
            }
            let current = enabled.iter().position(|button| button.has_focus());
            let index = match (key, current) {
                (gdk::Key::Up, Some(index)) => index.saturating_sub(1),
                (gdk::Key::Up, None) => enabled.len() - 1,
                (gdk::Key::Down, Some(index)) => (index + 1).min(enabled.len() - 1),
                (gdk::Key::Down, None) => 0,
                (gdk::Key::Home, _) => 0,
                (gdk::Key::End, _) => enabled.len() - 1,
                _ => 0,
            };
            enabled[index].grab_focus();
            glib::Propagation::Stop
        }
        _ => glib::Propagation::Proceed,
    });
    content.add_controller(keys);
}

fn build_context_menu(shared: &SharedApp, app: &mut App) {
    let Some(menu) = app.state.context_menu.clone() else {
        return;
    };
    let popover = Popover::new();
    popover.add_css_class("files-popover");
    popover.set_has_arrow(true);
    let content = GtkBox::new(Orientation::Vertical, 2);
    content.set_widget_name("context-menu");
    let title = Label::new(Some(&menu.model.title));
    title.add_css_class("files-menu-title");
    title.set_xalign(0.0);
    title.update_property(&[Property::Label(&menu.model.title)]);
    content.append(&title);
    let mut buttons = Vec::new();
    for (group_index, group) in menu.model.groups.iter().enumerate() {
        if group_index > 0 {
            let separator = Separator::new(Orientation::Horizontal);
            separator.add_css_class("files-menu-separator");
            content.append(&separator);
        }
        for item in group {
            let disabled_reason = if item.enabled {
                None
            } else {
                item.reason.as_deref()
            };
            let visual_label = match disabled_reason {
                Some(reason) => format!("{}（{}）", item.label, reason),
                None => item.label.clone(),
            };
            let button = visual_button(
                &format!(
                    "menu-item-{}",
                    match item.action {
                        MenuAction::Open => "open",
                        MenuAction::OpenWith => "open-with",
                        MenuAction::Paste => "paste",
                        MenuAction::PinBookmark => "pin-bookmark",
                        MenuAction::OpenTerminal => "open-terminal",
                        MenuAction::Cut => "cut",
                        MenuAction::Copy => "copy",
                        MenuAction::Rename => "rename",
                        MenuAction::MoveToTrash => "move-to-trash",
                        MenuAction::Properties => "properties",
                        MenuAction::NewFolder => "new-folder",
                        MenuAction::Sort => "sort",
                        MenuAction::ToggleHidden => "toggle-hidden",
                        MenuAction::RemoveBookmark => "remove-bookmark",
                        MenuAction::RestoreSelected => "restore-selected",
                        MenuAction::EmptyTrash => "empty-trash",
                    }
                ),
                &item.label,
                &visual_label,
                Some(menu_action_icon(item.action)),
                18,
                &["files-menu-item"],
            );
            fill_visual(&button);
            if !item.enabled {
                button.set_sensitive(false);
                if let Some(reason) = &item.reason {
                    button.set_tooltip_text(Some(reason));
                    button.update_property(&[Property::Description(reason)]);
                }
            }
            let action = item.action;
            let weak = Rc::downgrade(shared);
            button.connect_clicked(move |_| {
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                defer_render(&shared, move |app| app.run_menu_action(action));
            });
            content.append(&button);
            buttons.push(button);
        }
    }
    attach_popover_keys(shared, &content, buttons);
    popover.set_child(Some(&content));
    popover.set_parent(&app.ui.center);
    app.menu_generation = app.menu_generation.wrapping_add(1);
    let generation = app.menu_generation;
    let trigger_focus = menu.trigger_focus.clone();
    let weak = Rc::downgrade(shared);
    popover.connect_closed(move |_| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let trigger_focus = trigger_focus.clone();
        let closed = {
            let mut app = shared.borrow_mut();
            if app.menu_generation == generation && app.state.context_menu.is_some() {
                app.menu_generation = app.menu_generation.wrapping_add(1);
                app.state.context_menu = None;
                app.context_popover = None;
                app.focus_after_render =
                    Some(trigger_focus.unwrap_or_else(|| "directory-title".to_string()));
                true
            } else {
                false
            }
        };
        if closed {
            defer_render(&shared, |_| {});
        }
    });
    popover.popup();
    let popover_for_position = popover.clone();
    let parent_for_position = app.ui.center.clone();
    let anchor = menu
        .trigger_focus
        .as_deref()
        .and_then(|name| find_widget_by_name(&app.window, name));
    glib::idle_add_local_once(move || {
        let rect = anchor
            .as_ref()
            .and_then(|widget| widget.compute_bounds(&parent_for_position))
            .map(|bounds| {
                gdk::Rectangle::new(
                    bounds.x().round() as i32,
                    bounds.y().round() as i32,
                    bounds.width().max(1.0).round() as i32,
                    bounds.height().max(1.0).round() as i32,
                )
            })
            .unwrap_or_else(|| gdk::Rectangle::new(24, 24, 1, 1));
        popover_for_position.set_pointing_to(Some(&rect));
    });
    let popover_for_focus = popover.clone();
    glib::idle_add_local_once(move || {
        if let Some(widget) = first_sensitive_menu_button(&popover_for_focus) {
            widget.grab_focus();
        }
    });
    app.context_popover = Some(popover);
}

fn menu_action_icon(action: MenuAction) -> &'static str {
    match action {
        MenuAction::Open | MenuAction::OpenWith => "document-open-symbolic",
        MenuAction::Paste => "edit-paste-symbolic",
        MenuAction::PinBookmark => "view-pin-symbolic",
        MenuAction::OpenTerminal => "utilities-terminal-symbolic",
        MenuAction::Cut => "edit-cut-symbolic",
        MenuAction::Copy => "edit-copy-symbolic",
        MenuAction::Rename => "document-edit-symbolic",
        MenuAction::MoveToTrash | MenuAction::EmptyTrash => "user-trash-symbolic",
        MenuAction::Properties => "document-properties-symbolic",
        MenuAction::NewFolder => "folder-new-symbolic",
        MenuAction::Sort => "view-sort-ascending-symbolic",
        MenuAction::ToggleHidden => "view-conceal-symbolic",
        MenuAction::RemoveBookmark => "view-pin-symbolic",
        MenuAction::RestoreSelected => "edit-undo-symbolic",
    }
}

fn build_sort_popover(shared: &SharedApp, app: &mut App) {
    let current = sort_key(app.state.browse.sort());
    let entries = [
        ("name-asc", "名称 · 升序"),
        ("name-desc", "名称 · 降序"),
        ("size-asc", "大小 · 升序"),
        ("size-desc", "大小 · 降序"),
        ("modified-asc", "修改时间 · 升序"),
        ("modified-desc", "修改时间 · 降序"),
    ];
    let options = entries
        .iter()
        .map(|(value, label)| sdk::SelectionOption {
            value: (*value).to_string(),
            label: (*label).to_string(),
            disabled_reason: None,
        })
        .collect();
    app.bindings.insert(
        "sort.select".to_string(),
        ViewBinding::Selection(Rc::new(|app, value| {
            apply_sort_choice(app, &value);
        })),
    );
    let model = sdk::ControlModel::SelectionList(sdk::SelectionList {
        control_id: sdk::ControlId::new("sort-list"),
        name: "排序方式".to_string(),
        action_id: sdk::ActionId::new("sort.select"),
        options,
        selected: Some(current.clone()),
        availability: sdk::Availability::Enabled,
        helper_text: Some("等值按名称升序，未知值置后".to_string()),
        direction: sdk::Direction::Ltr,
    });
    let popover = Popover::new();
    popover.add_css_class("files-popover");
    let content = GtkBox::new(Orientation::Vertical, 4);
    popover.set_child(Some(&content));
    add_view(app, &content, model);
    let focus_name = format!("focus:option:{current}");
    let option_rows: Vec<gtk4::ListBoxRow> = collect_widgets(&popover, &|widget| {
        widget.downcast_ref::<gtk4::ListBoxRow>().is_some()
    })
    .into_iter()
    .filter_map(|widget| widget.downcast::<gtk4::ListBoxRow>().ok())
    .collect();
    // Hold rows out of the popover's initial focus chain so the idle below can
    // place focus on the current sort instead of the first option.
    for row in &option_rows {
        row.set_focusable(false);
        let Some(value) = sort_option_value(row) else {
            continue;
        };
        let click = GestureClick::new();
        click.set_button(1);
        click.set_propagation_phase(PropagationPhase::Capture);
        let weak = Rc::downgrade(shared);
        click.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
        });
        let weak = weak.clone();
        click.connect_released(move |_, _, _, _| {
            if let Some(shared) = weak.upgrade() {
                let value = value.clone();
                defer_render(&shared, move |app| apply_sort_choice(app, &value));
            }
        });
        row.add_controller(click);
    }
    add_plain_button(shared, &content, "关闭", "sort-close", |app| {
        app.state.sort_popover_open = false;
        app.focus_after_render = Some("focus:action:action.sort".to_string());
    });
    attach_popover_escape(shared, &content);
    attach_sort_keys(shared, &content, option_rows.clone());
    popover.set_parent(&app.ui.command_bar);
    app.menu_generation = app.menu_generation.wrapping_add(1);
    let generation = app.menu_generation;
    let weak = Rc::downgrade(shared);
    popover.connect_closed(move |_| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let closed = {
            let mut app = shared.borrow_mut();
            if app.menu_generation == generation && app.state.sort_popover_open {
                app.menu_generation = app.menu_generation.wrapping_add(1);
                app.state.sort_popover_open = false;
                app.auxiliary_popover = None;
                app.focus_after_render = Some("focus:action:action.sort".to_string());
                true
            } else {
                false
            }
        };
        if closed {
            defer_render(&shared, |_| {});
        }
    });
    popover.popup();
    let popover_for_focus = popover.clone();
    glib::idle_add_local_once(move || {
        for row in &option_rows {
            row.set_focusable(true);
        }
        if let Some(widget) = find_widget_by_name(&popover_for_focus, &focus_name) {
            widget.grab_focus();
        }
    });
    app.auxiliary_popover = Some(popover);
}

fn sort_option_value(row: &gtk4::ListBoxRow) -> Option<String> {
    row.widget_name()
        .strip_prefix("focus:option:")
        .map(str::to_string)
}

fn apply_sort_choice(app: &mut App, value: &str) {
    if let Some(sort) = sort_from_key(value) {
        app.set_sort(sort);
    }
    app.state.sort_popover_open = false;
    app.focus_after_render = Some("focus:action:action.sort".to_string());
}

fn attach_sort_keys(
    shared: &SharedApp,
    content: &impl IsA<gtk4::Widget>,
    rows: Vec<gtk4::ListBoxRow>,
) {
    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    let weak = Rc::downgrade(shared);
    keys.connect_key_pressed(move |_, key, _, _| {
        let enabled: Vec<&gtk4::ListBoxRow> =
            rows.iter().filter(|row| row.is_sensitive()).collect();
        let focused = enabled.iter().position(|row| row.has_focus());
        match key {
            gdk::Key::Up | gdk::Key::Down | gdk::Key::Home | gdk::Key::End => {
                let Some(current) = focused else {
                    return glib::Propagation::Proceed;
                };
                let index = match (key, current) {
                    (gdk::Key::Up, index) => index.saturating_sub(1),
                    (gdk::Key::Down, index) => (index + 1).min(enabled.len() - 1),
                    (gdk::Key::Home, _) => 0,
                    (gdk::Key::End, _) => enabled.len() - 1,
                    _ => current,
                };
                enabled[index].grab_focus();
                glib::Propagation::Stop
            }
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space => {
                let Some(index) = focused else {
                    return glib::Propagation::Proceed;
                };
                let Some(value) = sort_option_value(enabled[index]) else {
                    return glib::Propagation::Proceed;
                };
                if let Some(shared) = weak.upgrade() {
                    defer_render(&shared, move |app| apply_sort_choice(app, &value));
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    content.add_controller(keys);
}

fn build_more_paths_popover(shared: &SharedApp, app: &mut App) {
    let location = app.state.browse.location().clone();
    let crumbs = location::breadcrumbs(&location, Some(&app.state.home));
    let max_visible = if app.state.narrow { 2 } else { 5 };
    let (overflow, _) = location::collapse_breadcrumbs(&crumbs, max_visible);
    if overflow.is_empty() {
        app.state.more_paths_open = false;
        return;
    }
    let popover = Popover::new();
    popover.add_css_class("files-popover");
    let content = GtkBox::new(Orientation::Vertical, 2);
    content.set_widget_name("more-paths-menu");
    let title = Label::new(Some("更多路径"));
    title.add_css_class("files-menu-title");
    title.set_xalign(0.0);
    content.append(&title);
    let mut buttons = Vec::new();
    for (index, crumb) in overflow.iter().enumerate() {
        let button = visual_button(
            if index == 0 {
                "more-paths-first"
            } else {
                "more-paths-item"
            },
            &crumb.label,
            &crumb.label,
            Some("folder-symbolic"),
            18,
            &["files-menu-item"],
        );
        fill_visual(&button);
        let target = crumb.location.clone();
        connect_visual_click(shared, &button, move |app| {
            app.state.more_paths_open = false;
            app.navigate(target.clone(), true);
        });
        content.append(&button);
        buttons.push(button);
    }
    attach_popover_keys(shared, &content, buttons);
    popover.set_child(Some(&content));
    popover.set_parent(&app.ui.path_bar);
    app.menu_generation = app.menu_generation.wrapping_add(1);
    let generation = app.menu_generation;
    let weak = Rc::downgrade(shared);
    popover.connect_closed(move |_| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let closed = {
            let mut app = shared.borrow_mut();
            if app.menu_generation == generation && app.state.more_paths_open {
                app.menu_generation = app.menu_generation.wrapping_add(1);
                app.state.more_paths_open = false;
                app.auxiliary_popover = None;
                app.focus_after_render = Some("more-paths".to_string());
                true
            } else {
                false
            }
        };
        if closed {
            defer_render(&shared, |_| {});
        }
    });
    popover.popup();
    let popover_for_focus = popover.clone();
    glib::idle_add_local_once(move || {
        if let Some(widget) = find_widget_by_name(&popover_for_focus, "more-paths-first") {
            if widget.is_sensitive() {
                widget.grab_focus();
            }
        }
    });
    app.auxiliary_popover = Some(popover);
}

fn dialog_spec(app: &App) -> Option<(String, String)> {
    match &app.state.prompt {
        Some(PromptState::Conflict { .. }) => {
            Some(("conflict".to_string(), "复制时遇到同名文件".to_string()))
        }
        Some(PromptState::EmptyTrash { entries, .. }) => Some((
            "empty-trash".to_string(),
            format!("清空这 {} 项？", entries.len()),
        )),
        Some(PromptState::NewFolder { .. }) => {
            Some(("new-folder".to_string(), "新建文件夹".to_string()))
        }
        Some(PromptState::Rename { .. }) => Some(("rename".to_string(), "重命名".to_string())),
        Some(PromptState::OpenWith { path }) => {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            Some(("open-with".to_string(), format!("打开方式 · {name}")))
        }
        None => app.state.drop_menu.as_ref().map(|drop| {
            let target = drop
                .target_dir
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "目标位置".to_string());
            ("drop".to_string(), format!("拖放 · 目标为{target}"))
        }),
    }
}

fn build_dialog(shared: &SharedApp, app: &mut App) {
    let Some((kind, title)) = dialog_spec(app) else {
        if let Some(window) = app.dialog_window.take() {
            window.destroy();
        }
        app.dialog_kind = None;
        return;
    };
    let window = match (&app.dialog_window, &app.dialog_kind) {
        (Some(window), Some(existing)) if existing == &kind => window.clone(),
        _ => {
            if let Some(old) = app.dialog_window.take() {
                old.destroy();
            }
            let window = Window::new();
            window.set_title(Some(&title));
            window.set_modal(true);
            window.set_transient_for(Some(&app.window));
            window.set_destroy_with_parent(true);
            window.set_decorated(false);
            window.set_resizable(false);
            window.set_default_width(if app.state.narrow { 336 } else { 480 });
            window.set_widget_name(DIALOG_WINDOW);
            window.add_css_class("files-dialog-window");
            let keys = EventControllerKey::new();
            keys.set_propagation_phase(PropagationPhase::Capture);
            let weak = Rc::downgrade(shared);
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    if let Some(shared) = weak.upgrade() {
                        defer_render(&shared, |app| {
                            app.cancel_prompt_or_drop();
                        });
                    }
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            window.add_controller(keys);
            app.dialog_window = Some(window.clone());
            app.dialog_kind = Some(kind.clone());
            window
        }
    };
    let content = GtkBox::new(Orientation::Vertical, 10);
    content.add_css_class("files-dialog-body");
    content.set_accessible_role(gtk4::AccessibleRole::Dialog);
    content.update_property(&[Property::Modal(true)]);
    let heading = focusable_heading(&title, "dialog-title", "files-dialog-title");
    content.append(&heading);
    let focus_name = match kind.as_str() {
        "conflict" => build_conflict_dialog(shared, app, &content),
        "empty-trash" => build_empty_trash_dialog(shared, app, &content),
        "new-folder" => build_name_dialog(shared, app, &content, true),
        "rename" => build_name_dialog(shared, app, &content, false),
        "open-with" => build_open_with_dialog(shared, app, &content),
        "drop" => build_drop_dialog(shared, app, &content),
        _ => "dialog-cancel".to_string(),
    };
    window.set_child(Some(&content));
    let weak = Rc::downgrade(shared);
    let weak_win = glib::WeakRef::new();
    weak_win.set(Some(&window));
    glib::idle_add_local_once(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let Some(win) = weak_win.upgrade() else {
            return;
        };
        let current = {
            let app = shared.borrow();
            app.dialog_window
                .as_ref()
                .is_some_and(|current| current == &win)
        };
        if !current {
            return;
        }
        win.present();
        if let Some(widget) = find_widget_by_name(&win, &focus_name) {
            if widget.is_sensitive() {
                widget.grab_focus();
            }
        } else if let Some(widget) = find_widget_by_name(&win, "dialog-cancel") {
            if widget.is_sensitive() {
                widget.grab_focus();
            }
        }
    });
}

fn build_conflict_dialog(shared: &SharedApp, app: &mut App, content: &GtkBox) -> String {
    let Some(PromptState::Conflict { job_index }) = app.state.prompt.clone() else {
        return "dialog-cancel".to_string();
    };
    let job = app.state.jobs.get(job_index).cloned();
    if let Some(job) = &job {
        let list = GtkBox::new(Orientation::Vertical, 8);
        for index in job.conflicts() {
            let Some(item) = job.items.get(index) else {
                continue;
            };
            let pair = GtkBox::new(Orientation::Vertical, 2);
            let source = Label::new(Some(&format!(
                "来源　{}",
                short_path_label(app, &item.source)
            )));
            source.add_css_class("files-conflict-path");
            source.set_wrap(true);
            source.set_xalign(0.0);
            let target = Label::new(Some(&format!(
                "目标　{}",
                short_path_label(app, &item.target)
            )));
            target.add_css_class("files-conflict-path");
            target.set_wrap(true);
            target.set_xalign(0.0);
            pair.append(&source);
            pair.append(&target);
            list.append(&pair);
        }
        content.append(&list);
    }
    let warning = Label::new(Some("选择覆盖会替换已有文件，原内容无法撤销。"));
    warning.add_css_class("files-secondary");
    warning.set_wrap(true);
    warning.set_xalign(0.0);
    content.append(&warning);
    let actions = GtkBox::new(Orientation::Horizontal, 6);
    actions.add_css_class("files-dialog-actions");
    actions.set_halign(Align::End);
    add_plain_button(shared, &actions, "取消", "conflict-cancel", |app| {
        app.resolve_conflict(ConflictChoice::Cancel);
    });
    add_plain_button(shared, &actions, "跳过", "conflict-skip", |app| {
        app.resolve_conflict(ConflictChoice::Skip);
    });
    add_plain_button(
        shared,
        &actions,
        "保留两份",
        "conflict-keep-both",
        |app| {
            app.resolve_conflict(ConflictChoice::KeepBoth);
        },
    );
    add_plain_button(shared, &actions, "覆盖", "conflict-replace", |app| {
        app.resolve_conflict(ConflictChoice::Replace);
    });
    content.append(&actions);
    "conflict-cancel".to_string()
}

fn build_empty_trash_dialog(shared: &SharedApp, _app: &mut App, content: &GtkBox) -> String {
    let body = Label::new(Some("永久删除后无法恢复"));
    body.add_css_class("files-secondary");
    body.set_wrap(true);
    body.set_xalign(0.0);
    content.append(&body);
    let actions = GtkBox::new(Orientation::Horizontal, 6);
    actions.add_css_class("files-dialog-actions");
    actions.set_halign(Align::End);
    add_plain_button(shared, &actions, "取消", "dialog-cancel", |app| {
        app.cancel_prompt_or_drop();
    });
    add_plain_button(
        shared,
        &actions,
        "清空回收站",
        "dialog-confirm",
        |app| {
            app.confirm_empty_trash();
        },
    );
    content.append(&actions);
    "dialog-cancel".to_string()
}

fn build_name_dialog(
    shared: &SharedApp,
    app: &mut App,
    content: &GtkBox,
    creating: bool,
) -> String {
    let (existing, error) = if creating {
        match &app.state.prompt {
            Some(PromptState::NewFolder { name, error, .. }) => (name.clone(), error.clone()),
            _ => (String::new(), None),
        }
    } else {
        match &app.state.prompt {
            Some(PromptState::Rename { name, error, .. }) => (name.clone(), error.clone()),
            _ => (String::new(), None),
        }
    };
    let entry = GtkEntry::new();
    entry.set_widget_name("dialog-entry");
    entry.set_text(&existing);
    entry.set_hexpand(true);
    entry.update_property(&[Property::Label(if creating {
        "文件夹名称"
    } else {
        "新名称"
    })]);
    content.append(&entry);
    if let Some(error) = &error {
        let (error_title, error_detail) = name_error_copy(error);
        let card = GtkBox::new(Orientation::Horizontal, 10);
        card.add_css_class("files-dialog-error");
        let icon = Image::from_icon_name("dialog-error-symbolic");
        icon.set_pixel_size(20);
        icon.set_valign(Align::Start);
        icon.add_css_class("files-state-icon");
        card.append(&icon);
        let text = GtkBox::new(Orientation::Vertical, 2);
        text.set_hexpand(true);
        let title = Label::new(Some(&error_title));
        title.set_widget_name("dialog-error");
        title.add_css_class("files-error-title");
        title.set_xalign(0.0);
        text.append(&title);
        let detail = Label::new(Some(&error_detail));
        detail.set_wrap(true);
        detail.set_xalign(0.0);
        text.append(&detail);
        card.append(&text);
        content.append(&card);
    }
    let actions = GtkBox::new(Orientation::Horizontal, 6);
    actions.add_css_class("files-dialog-actions");
    actions.set_halign(Align::End);
    add_plain_button(shared, &actions, "取消", "dialog-cancel", |app| {
        app.cancel_prompt_or_drop();
    });
    let confirm_label = if creating { "创建" } else { "确认" };
    let confirm_classes: &[&str] = if creating {
        &["files-primary-button"]
    } else {
        &["files-surface-button"]
    };
    let confirm = visual_button(
        "dialog-confirm",
        confirm_label,
        confirm_label,
        None,
        0,
        confirm_classes,
    );
    let entry_for_confirm = entry.clone();
    let weak = Rc::downgrade(shared);
    confirm.connect_clicked(move |_| {
        let text = entry_for_confirm.text().to_string();
        let Some(shared) = weak.upgrade() else {
            return;
        };
        if creating {
            defer_render(&shared, move |app| app.confirm_new_folder(text.clone()));
        } else {
            defer_render(&shared, move |app| app.confirm_rename(text.clone()));
        }
    });
    actions.append(&confirm);
    content.append(&actions);
    let entry_for_enter = entry.clone();
    let weak = Rc::downgrade(shared);
    entry.connect_activate(move |_| {
        let text = entry_for_enter.text().to_string();
        let Some(shared) = weak.upgrade() else {
            return;
        };
        if creating {
            defer_render(&shared, move |app| app.confirm_new_folder(text.clone()));
        } else {
            defer_render(&shared, move |app| app.confirm_rename(text.clone()));
        }
    });
    "dialog-entry".to_string()
}

fn name_error_copy(error: &str) -> (String, String) {
    if error.starts_with("同名项已存在") {
        return ("该名称已存在".to_string(), "请输入其他名称".to_string());
    }
    if error == "请输入有效的文件夹名称" || error == "请输入有效的名称" {
        return ("名称无效".to_string(), "名称不能为空或包含 /".to_string());
    }
    if let Some(detail) = error.strip_prefix("无法新建文件夹：") {
        return ("无法新建文件夹".to_string(), detail.to_string());
    }
    if let Some(detail) = error.strip_prefix("无法重命名：") {
        return ("无法重命名".to_string(), detail.to_string());
    }
    match error {
        "目标目录已失效或不可写" => (
            "无法创建文件夹".to_string(),
            "目标目录已失效或不可写".to_string(),
        ),
        "对象已变化，未重命名" => (
            "对象已变化".to_string(),
            "请确认项目仍然存在后重试".to_string(),
        ),
        "没有修改所在目录的权限" => (
            "无法修改名称".to_string(),
            "没有修改所在目录的权限".to_string(),
        ),
        other => ("无法保存名称".to_string(), other.to_string()),
    }
}

fn build_open_with_dialog(shared: &SharedApp, app: &mut App, content: &GtkBox) -> String {
    let apps: Vec<gtk4::gio::AppInfo> = app.state.open_with_apps.clone();
    if apps.is_empty() {
        let empty = Label::new(Some("此文件类型没有已安装的桌面应用"));
        empty.add_css_class("files-secondary");
        empty.set_wrap(true);
        empty.set_xalign(0.0);
        content.append(&empty);
    }
    let list = GtkBox::new(Orientation::Vertical, 6);
    list.set_hexpand(true);
    let mut first_name = None;
    for (index, app_info) in apps.iter().enumerate() {
        let name = app_info.name().to_string();
        let button = add_plain_button(
            shared,
            &list,
            &name,
            &format!("open-with-{index}"),
            move |app| app.launch_open_with_app(index),
        );
        fill_visual(&button);
        if first_name.is_none() {
            first_name = Some(button.widget_name().to_string());
        }
    }
    if !apps.is_empty() {
        content.append(&list);
    }
    let actions = GtkBox::new(Orientation::Horizontal, 6);
    actions.add_css_class("files-dialog-actions");
    actions.set_halign(Align::End);
    add_plain_button(shared, &actions, "取消", "dialog-cancel", |app| {
        app.cancel_prompt_or_drop();
    });
    content.append(&actions);
    first_name.unwrap_or_else(|| "dialog-cancel".to_string())
}

fn build_drop_dialog(shared: &SharedApp, app: &mut App, content: &GtkBox) -> String {
    let Some(drop) = app.state.drop_menu.clone() else {
        return "dialog-cancel".to_string();
    };
    let target_name = drop
        .target_dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| drop.model.target_display.clone());
    let summary = GtkBox::new(
        if app.state.narrow {
            Orientation::Vertical
        } else {
            Orientation::Horizontal
        },
        12,
    );
    summary.add_css_class("files-drop-summary");
    let text = GtkBox::new(Orientation::Vertical, 2);
    text.set_hexpand(true);
    let title = Label::new(Some(&format!("选中 {} 项", drop.sources.len())));
    title.add_css_class("files-drop-title");
    title.set_xalign(0.0);
    text.append(&title);
    let detail = Label::new(Some(&format!("目标：{target_name}")));
    detail.add_css_class("files-secondary");
    detail.set_xalign(0.0);
    text.append(&detail);
    summary.append(&text);
    let actions = GtkBox::new(Orientation::Horizontal, 6);
    if app.state.narrow {
        actions.set_halign(Align::End);
    }
    actions.set_valign(Align::Center);
    let cancel = visual_button(
        "drop-cancel",
        "取消",
        "取消",
        None,
        0,
        &["files-surface-button"],
    );
    let weak = Rc::downgrade(shared);
    cancel.connect_clicked(move |_| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        defer_render(&shared, move |app| {
            app.choose_drop_option(DropOption::Cancel)
        });
    });
    actions.append(&cancel);
    let mut disabled = Vec::new();
    for option in [DropOption::CopyHere, DropOption::MoveHere] {
        let name = match option {
            DropOption::MoveHere => "drop-move",
            DropOption::CopyHere => "drop-copy",
            DropOption::Cancel => "drop-cancel",
        };
        let Some(state) = drop
            .model
            .options
            .iter()
            .find(|state| state.option == option)
        else {
            continue;
        };
        let button = visual_button(
            name,
            option.label(),
            option.label(),
            None,
            0,
            &["files-surface-button"],
        );
        button.set_sensitive(state.enabled);
        if let Some(reason) = &state.reason {
            button.set_tooltip_text(Some(reason));
            button.update_property(&[Property::Description(reason)]);
            if !state.enabled {
                disabled.push((option, reason.clone()));
            }
        }
        let option = state.option;
        let weak = Rc::downgrade(shared);
        button.connect_clicked(move |_| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            defer_render(&shared, move |app| app.choose_drop_option(option));
        });
        actions.append(&button);
    }
    summary.append(&actions);
    content.append(&summary);
    for (option, reason) in disabled {
        let card = GtkBox::new(Orientation::Horizontal, 10);
        card.add_css_class("files-state-card");
        card.add_css_class("files-state-card-warning");
        let icon = Image::from_icon_name("dialog-warning-symbolic");
        icon.set_pixel_size(20);
        icon.set_valign(Align::Start);
        icon.add_css_class("files-state-icon");
        card.append(&icon);
        let text = GtkBox::new(Orientation::Vertical, 2);
        text.set_hexpand(true);
        let title = Label::new(Some(match option {
            DropOption::MoveHere => "无法移动",
            DropOption::CopyHere => "无法复制",
            DropOption::Cancel => "无法取消",
        }));
        title.add_css_class("files-state-title");
        title.set_xalign(0.0);
        text.append(&title);
        let detail = Label::new(Some(&reason));
        detail.add_css_class("files-state-detail");
        detail.set_wrap(true);
        detail.set_xalign(0.0);
        text.append(&detail);
        card.append(&text);
        content.append(&card);
    }
    "drop-cancel".to_string()
}

const DEMO_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x40, 0x08, 0x02, 0x00, 0x00, 0x00, 0x25, 0x0b, 0xe6,
    0x89, 0x00, 0x00, 0x00, 0x53, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0xed, 0xcf, 0x41, 0x0d, 0x00,
    0x20, 0x10, 0xc0, 0xb0, 0x11, 0xce, 0xbf, 0x1a, 0x04, 0xa2, 0x82, 0x07, 0x49, 0x97, 0x19, 0xe8,
    0xaa, 0xb3, 0xeb, 0xdf, 0xa7, 0xe9, 0xeb, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0xde, 0x77, 0x01, 0x26, 0xea, 0x03, 0x6b, 0xe2, 0x9e, 0xfc, 0xda,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

struct DemoFixture {
    root: PathBuf,
    home: PathBuf,
    workspace: PathBuf,
    empty: PathBuf,
    job_src: PathBuf,
    job_dst: PathBuf,
    partial_src: PathBuf,
    partial_dst: PathBuf,
    cancel_src: PathBuf,
    cancel_dst: PathBuf,
    config: PathBuf,
    blocked_config: PathBuf,
}

fn sanitize_demo_name(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn make_demo_fixture(name: &str) -> DemoFixture {
    let root = std::env::temp_dir().join(format!(
        "luwe-files-demo-{}-{}",
        sanitize_demo_name(name),
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let home = root.join("home");
    let workspace = home
        .join("项目资料")
        .join("2026")
        .join("季度")
        .join("工作区");
    let empty = home.join("空目录");
    let job_src = root.join("job-src");
    let job_dst = root.join("job-dst");
    let partial_src = root.join("partial-src");
    let partial_dst = root.join("partial-dst");
    let cancel_src = root.join("cancel-src");
    let cancel_dst = root.join("cancel-dst");
    let config = root.join("config");
    let blocked_config = root.join("blocked-config");
    for dir in [
        &home,
        &workspace,
        &empty,
        &job_src,
        &job_dst,
        &partial_src,
        &partial_dst,
        &cancel_src,
        &cancel_dst,
        &config,
        &workspace.join("项目资料").join("子目录"),
        &workspace.join("归档"),
        &job_src.join("folder"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    let mut report = b"%PDF-1.7\n".to_vec();
    report.extend_from_slice(&[b'P'; 4096]);
    fs::write(workspace.join("月报.pdf"), report).unwrap();
    fs::write(
        workspace.join("月报摘要.txt"),
        "本月摘要：交付计划与风险复盘。\n".repeat(4),
    )
    .unwrap();
    fs::write(workspace.join("月计划.txt"), "计划：整理归档并复核余量。\n").unwrap();
    fs::write(workspace.join("周报初稿.txt"), "周报初稿").unwrap();
    fs::write(workspace.join("周报终稿.txt"), "周报终稿").unwrap();
    fs::write(workspace.join("项目周报.txt"), "项目周报").unwrap();
    fs::write(workspace.join("数据.bin"), vec![0x5a; 3072]).unwrap();
    fs::write(workspace.join("设计稿.png"), DEMO_PNG).unwrap();
    fs::write(workspace.join(".隐藏配置"), "hidden").unwrap();
    fs::write(
        workspace.join("项目资料").join("子目录").join("深层.txt"),
        "嵌套内容",
    )
    .unwrap();
    fs::write(
        workspace.join("项目资料").join("周报深层.txt"),
        "下级目录中的周报",
    )
    .unwrap();
    fs::write(job_src.join("report.txt"), "新版本内容").unwrap();
    fs::write(job_src.join("notes.txt"), "备注").unwrap();
    fs::write(job_src.join("folder").join("nested.txt"), "nested").unwrap();
    fs::write(job_dst.join("report.txt"), "旧目标内容").unwrap();
    fs::write(partial_src.join("first.txt"), "first").unwrap();
    fs::write(partial_src.join("third.txt"), "third").unwrap();
    fs::write(cancel_src.join("one.txt"), "one").unwrap();
    fs::write(cancel_src.join("two.txt"), "two").unwrap();
    DemoFixture {
        root,
        home,
        workspace,
        empty,
        job_src,
        job_dst,
        partial_src,
        partial_dst,
        cancel_src,
        cancel_dst,
        config,
        blocked_config,
    }
}

fn configure_fixture_app(app: &mut App, fixture: &DemoFixture, user: &str) {
    app.state.home = fixture.home.clone();
    app.state.user_id = user.to_string();
    app.state.mode = crate::ui::Mode::Browse;
    app.state.prefs =
        PreferencesController::load(FilePreferenceStore::new(fixture.config.clone()), user);
    app.state.bookmarks =
        BookmarkController::load(FileBookmarkStore::new(fixture.config.clone()), user);
    app.state.trash = TrashService::for_home(&fixture.home);
    app.state.trash_scope = None;
    app.state.volume_provider = Box::new(RealVolumeProvider);
    app.state.network = NetworkRegistry::new();
    app.state.preview.index_ready = true;
    app.state.jobs.clear();
    app.state.next_job_id = 1;
    app.state.active_jobs = crate::ui::ActiveJobs::default();
    app.state.closing = false;
    app.state.clipboard = None;
    app.state.editing_address = None;
    app.state.context_menu = None;
    app.state.prompt = None;
    app.state.open_with_apps.clear();
    app.state.drop_menu = None;
    app.state.properties = None;
    app.state.property_target = None;
    app.state.handoff = HandoffController::new();
    app.state.handoff_session = Box::new(ScriptedSession::new());
    app.state.handoff_context = crate::handoff::HandoffContext::verified(
        crate::handoff::LoginContext {
            login_id: format!("login-{user}"),
            user_id: user.to_string(),
            session_id: format!("session-{user}"),
        },
        format!("files-window-{user}"),
    )
    .ok();
    app.state.handoff_visible = false;
    app.state.request_counter = 0;
    app.state.message = None;
    app.state.show_sidebar = false;
    app.state.show_properties = false;
    app.state.show_jobs = false;
    app.state.sort_popover_open = false;
    app.state.more_paths_open = false;
    app.state.trash_entries.clear();
    app.state.trash_selected.clear();
    app.focus_after_render = None;
}

fn entry_id_by_name(app: &App, name: &str) -> Option<EntryId> {
    app.state
        .browse
        .entries()
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| entry.id.clone())
}

fn select_fixture_entries(app: &mut App, names: &[&str]) {
    app.state.browse.selection_mut().clear();
    let ids: Vec<EntryId> = names
        .iter()
        .filter_map(|name| entry_id_by_name(app, name))
        .collect();
    if let Some(first) = ids.first() {
        app.select_single(first.clone());
        for id in ids.iter().skip(1) {
            app.toggle_select(id.clone());
        }
        if let Some(last) = ids.last() {
            app.focus_item(last.clone());
        }
    }
}

fn network_provider() -> MemoryNetworkProvider {
    MemoryNetworkProvider::new("demo", vec![NetworkScheme::Smb, NetworkScheme::Sftp])
        .with_directory(
            "smb://nas/share",
            vec![
                RemoteEntry {
                    name: "docs".to_string(),
                    kind: crate::entry::EntryKind::Directory,
                    size: None,
                },
                RemoteEntry {
                    name: "readme.txt".to_string(),
                    kind: crate::entry::EntryKind::File,
                    size: Some(12),
                },
                RemoteEntry {
                    name: "季度汇总.pdf".to_string(),
                    kind: crate::entry::EntryKind::File,
                    size: Some(4096),
                },
            ],
        )
        .with_directory("sftp://nas/data", Vec::new())
}

struct FixedVolumeProvider {
    volume: Option<VolumeInstance>,
}

impl VolumeProvider for FixedVolumeProvider {
    fn volume_instance(&self, _path: &std::path::Path) -> Option<VolumeInstance> {
        self.volume.clone()
    }
}

struct SharedSession(Arc<ScriptedSession>);

impl SessionDispatch for SharedSession {
    fn dispatch(&self, request: &HandoffRequest) -> DispatchReceipt {
        self.0.dispatch(request)
    }

    fn cancel(&self, request_id: &RequestId) -> CancelReceipt {
        self.0.cancel(request_id)
    }

    fn query(&self, request_id: &RequestId) -> QueryReceipt {
        self.0.query(request_id)
    }
}

fn demo_conflict_job(app: &mut App, fixture: &DemoFixture) {
    app.navigate(
        Location::Local(LocalLocation::new(fixture.job_dst.clone())),
        true,
    );
    app.state.show_jobs = true;
    app.submit_job(
        JobKind::Copy,
        vec![fixture.job_src.join("report.txt")],
        fixture.job_dst.clone(),
    );
}

const PRIMARY_BUTTON_FIXTURE_LABEL: &str = "应用测试值";
const PRIMARY_BUTTON_FIXTURE_ICON: &str = "object-select-symbolic";
const PRIMARY_BUTTON_FIXTURE_REASON: &str = "测试夹具已锁定";

struct PrimaryButtonFixture {
    window: Window,
    actions: GtkBox,
    button: GtkButton,
    activations: Rc<std::cell::Cell<u32>>,
    count_label: Label,
    locked: std::cell::Cell<bool>,
}

impl PrimaryButtonFixture {
    fn new(disabled: bool) -> Self {
        let window = Window::new();
        window.set_title(Some("禁用主要按钮夹具"));
        window.set_decorated(false);
        window.set_resizable(false);
        window.set_default_width(360);
        window.set_default_height(320);
        window.add_css_class("files-dialog-window");
        let body = GtkBox::new(Orientation::Vertical, 10);
        body.add_css_class("files-dialog-body");
        body.set_accessible_role(gtk4::AccessibleRole::Dialog);
        let heading = Label::new(Some("禁用主要按钮夹具"));
        heading.add_css_class("files-dialog-title");
        heading.set_xalign(0.0);
        body.append(&heading);
        let detail = Label::new(Some("隔离测试宿主 · 不访问文件系统"));
        detail.add_css_class("files-secondary");
        detail.set_xalign(0.0);
        body.append(&detail);
        let count_label = Label::new(Some("激活次数：0"));
        count_label.set_widget_name("fixture-activation-count");
        count_label.add_css_class("files-secondary");
        count_label.set_xalign(0.0);
        body.append(&count_label);
        let actions = GtkBox::new(Orientation::Horizontal, 8);
        actions.add_css_class("files-dialog-actions");
        actions.set_halign(Align::End);
        let button = visual_button(
            "fixture-apply",
            PRIMARY_BUTTON_FIXTURE_LABEL,
            PRIMARY_BUTTON_FIXTURE_LABEL,
            Some(PRIMARY_BUTTON_FIXTURE_ICON),
            18,
            &["files-primary-button"],
        );
        let activations = Rc::new(std::cell::Cell::new(0));
        let counter = Rc::clone(&activations);
        let label_for_count = count_label.clone();
        button.connect_clicked(move |button| {
            if !button.is_sensitive() {
                return;
            }
            let next = counter.get() + 1;
            counter.set(next);
            label_for_count.set_text(&format!("激活次数：{next}"));
        });
        actions.append(&button);
        body.append(&actions);
        window.set_child(Some(&body));
        let fixture = Self {
            window,
            actions,
            button,
            activations,
            count_label,
            locked: std::cell::Cell::new(false),
        };
        if disabled {
            fixture.lock();
        }
        fixture
    }

    fn lock(&self) {
        if self.locked.replace(true) {
            return;
        }
        self.button.set_sensitive(false);
        self.button
            .set_tooltip_text(Some(PRIMARY_BUTTON_FIXTURE_REASON));
        self.button
            .update_property(&[Property::Description(PRIMARY_BUTTON_FIXTURE_REASON)]);
        add_button_reason(
            &self.actions,
            "fixture-apply",
            PRIMARY_BUTTON_FIXTURE_REASON,
        );
    }
}

pub fn apply_demo(app: &mut App, name: &str) {
    let fixture = make_demo_fixture(name);
    configure_fixture_app(app, &fixture, "demo");
    match name {
        "list-properties" | "narrow" | "narrow-sidebar" | "narrow-properties" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.set_view_mode(ViewMode::List);
            app.set_sort(SortOrder::default());
            app.set_hidden(false);
            select_fixture_entries(app, &["周报初稿.txt"]);
            app.pin_current_location();
            match name {
                "list-properties" | "narrow-properties" => app.open_properties(),
                "narrow-sidebar" => app.state.show_sidebar = true,
                _ => {}
            }
        }
        "grid" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.set_view_mode(ViewMode::Grid);
            app.set_sort(SortOrder::default());
            app.set_hidden(true);
            app.state.preview.index_ready = true;
            select_fixture_entries(app, &["月报.pdf", "月报摘要.txt"]);
        }
        "search-prefix" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.set_query("周报".to_string());
            select_fixture_entries(app, &["周报初稿.txt"]);
            app.focus_after_render = Some("search-entry".to_string());
        }
        "search-no-match" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            select_fixture_entries(app, &["月报.pdf"]);
            app.set_query("报告".to_string());
            app.focus_after_render = Some("search-entry".to_string());
        }
        "empty" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.empty.clone())),
                true,
            );
        }
        "conflict" => {
            demo_conflict_job(app, &fixture);
        }
        "jobs-partial" => {
            let sources = vec![
                fixture.partial_src.join("first.txt"),
                fixture.root.join("已拔出的卷").join("缺失.txt"),
                fixture.partial_src.join("third.txt"),
            ];
            let mut job = preflight(
                1,
                JobRequest {
                    kind: JobKind::Copy,
                    sources,
                    target_dir: fixture.partial_dst.clone(),
                },
                &RealJobFs,
            );
            // Keep the job in flight so a presentation change cannot quietly
            // replace a running snapshot with a finished one.
            job.phase = JobPhase::Running;
            for item in &mut job.items {
                item.state = ItemState::InProgress {
                    done: 1,
                    total: Some(3),
                };
            }
            app.state.jobs.push(job);
            app.state.next_job_id = 2;
            app.state.show_jobs = true;
            app.navigate(
                Location::Local(LocalLocation::new(fixture.partial_dst.clone())),
                true,
            );
            app.set_message(
                "作业部分完成",
                "已提交 2 项，失败 1 项；失败项保留在源目录",
                MessageSeverity::Warning,
            );
        }
        "jobs-cancelled" => {
            let cancel = CancelToken::new();
            let cancel_progress = cancel.clone();
            let mut requested = false;
            let mut job = preflight(
                1,
                JobRequest {
                    kind: JobKind::Copy,
                    sources: vec![
                        fixture.cancel_src.join("one.txt"),
                        fixture.cancel_src.join("two.txt"),
                    ],
                    target_dir: fixture.cancel_dst.clone(),
                },
                &RealJobFs,
            );
            run_job(&mut job, &RealJobFs, &cancel, &mut |snapshot| {
                if !requested
                    && snapshot
                        .items
                        .first()
                        .is_some_and(|item| matches!(item.state, ItemState::Committed { .. }))
                {
                    requested = true;
                    cancel_progress.cancel();
                }
            });
            app.state.jobs.push(job);
            app.state.next_job_id = 2;
            app.state.show_jobs = true;
            app.navigate(
                Location::Local(LocalLocation::new(fixture.cancel_src.clone())),
                true,
            );
            app.set_message(
                "作业已取消",
                "已提交 1 项，已取消 1 项；未完成目标已清理",
                MessageSeverity::Warning,
            );
        }
        "trash" => {
            let volume = LocalFs::volume_instance(&fixture.workspace).unwrap();
            for name in ["旧草稿.txt", "待整理资料.txt"] {
                let path = fixture.workspace.join(name);
                fs::write(&path, name).unwrap();
                app.state.trash.move_to_trash(&path, &volume).unwrap();
            }
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.enter_trash();
            if let Some(first) = app.state.trash_entries.first() {
                let name = first.name.clone();
                app.state.trash_selected.insert(name);
            }
        }
        "network" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.state.network.register(Box::new(network_provider()));
            app.visit_network_address("smb://nas/share");
            select_fixture_entries(app, &["readme.txt"]);
        }
        "network-panel" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.state.network.register(Box::new(network_provider()));
            app.open_network_panel();
        }
        "network-error" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.state.network.register(Box::new(network_provider()));
            app.open_network_panel();
            app.visit_network_address("smb://nas/private");
        }
        "network-no-provider" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.open_network_panel();
            app.visit_network_address("sftp://nas/data");
        }
        "handoff-pending" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            let session = ScriptedSession::new();
            session.push_dispatch(DispatchReceipt::Queued {
                operation_id: "op-files-1".to_string(),
            });
            app.state.handoff_session = Box::new(session);
            let location = Location::Local(LocalLocation::new(fixture.workspace.clone()));
            app.request_open_terminal(&location);
        }
        "handoff-cancelled" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            let session = ScriptedSession::new();
            session.push_dispatch(DispatchReceipt::Queued {
                operation_id: "op-files-1".to_string(),
            });
            session.push_cancel(CancelReceipt::CancelledBeforeDispatch);
            app.state.handoff_session = Box::new(session);
            let location = Location::Local(LocalLocation::new(fixture.workspace.clone()));
            app.request_open_terminal(&location);
            app.handoff_cancel();
        }
        "handoff-unknown" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            let session = ScriptedSession::new();
            session.push_dispatch(DispatchReceipt::Dispatched {
                operation_id: "op-files-1".to_string(),
            });
            session.push_query(QueryReceipt::NoReceipt);
            app.state.handoff_session = Box::new(session);
            let location = Location::Local(LocalLocation::new(fixture.workspace.clone()));
            app.request_open_terminal(&location);
            app.handoff_refresh();
        }
        "handoff-directory-changed" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            let session = ScriptedSession::new();
            session.push_dispatch(DispatchReceipt::Failed(FailureReason::DirectoryChanged));
            app.state.handoff_session = Box::new(session);
            let location = Location::Local(LocalLocation::new(fixture.workspace.clone()));
            app.request_open_terminal(&location);
        }
        "handoff-volume-unmounted" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            let session = ScriptedSession::new();
            session.push_dispatch(DispatchReceipt::Failed(FailureReason::VolumeUnmounted));
            app.state.handoff_session = Box::new(session);
            let location = Location::Local(LocalLocation::new(fixture.workspace.clone()));
            app.request_open_terminal(&location);
        }
        "context-menu" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.set_view_mode(ViewMode::List);
            select_fixture_entries(app, &["周报初稿.txt"]);
            if let Some(id) = entry_id_by_name(app, "周报初稿.txt") {
                app.open_item_menu(id, true);
            }
        }
        "drop" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            select_fixture_entries(app, &["周报初稿.txt", "周报终稿.txt"]);
            app.begin_drop(
                vec![
                    fixture.workspace.join("周报初稿.txt"),
                    fixture.workspace.join("周报终稿.txt"),
                ],
                fixture.workspace.join("归档"),
            );
        }
        "address-edit" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.start_edit_address();
        }
        "new-folder-error" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.request_new_folder_in(fixture.workspace.clone());
            if let Some(PromptState::NewFolder { name, error, .. }) = &mut app.state.prompt {
                *name = "周报初稿.txt".to_string();
                *error = Some("同名项已存在，未覆盖".to_string());
            }
            app.focus_after_render = Some("dialog-entry".to_string());
        }
        "empty-trash" => {
            let volume = LocalFs::volume_instance(&fixture.workspace).unwrap();
            for name in ["旧草稿.txt", "待整理资料.txt"] {
                let path = fixture.workspace.join(name);
                fs::write(&path, name).unwrap();
                app.state.trash.move_to_trash(&path, &volume).unwrap();
            }
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.enter_trash();
            if let Some(scope) = app.state.trash_scope.clone() {
                app.state.prompt = Some(PromptState::EmptyTrash {
                    scope_dir: scope.trash_dir,
                    entries: app.state.trash_entries.clone(),
                });
                app.focus_after_render = Some("dialog-cancel".to_string());
            }
        }
        "bookmark-save-fail" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            fs::write(&fixture.blocked_config, b"not a directory").unwrap();
            app.state.bookmarks = BookmarkController::load(
                FileBookmarkStore::new(fixture.blocked_config.clone()),
                "demo",
            );
            app.pin_current_location();
        }
        "pref-save-fail" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            fs::write(&fixture.blocked_config, b"not a directory").unwrap();
            app.state.prefs = PreferencesController::load(
                FilePreferenceStore::new(fixture.blocked_config.clone()),
                "demo",
            );
            app.apply_preferences(Preferences::default().with_view(ViewMode::Grid));
        }
        "presentation-fixture" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.set_view_mode(ViewMode::List);
            select_fixture_entries(app, &["周报初稿.txt"]);
            if let Some(id) = entry_id_by_name(app, "周报初稿.txt") {
                app.open_item_menu(id, false);
            }
            let mut job = preflight(
                1,
                JobRequest {
                    kind: JobKind::Copy,
                    sources: vec![fixture.job_src.join("report.txt")],
                    target_dir: fixture.job_dst.clone(),
                },
                &RealJobFs,
            );
            job.phase = JobPhase::Running;
            for item in &mut job.items {
                item.state = ItemState::InProgress {
                    done: 1,
                    total: Some(3),
                };
            }
            app.state.jobs.push(job);
            app.state.next_job_id = 2;
            app.state.show_jobs = true;
        }
        "primary-button-enabled" | "primary-button-disabled" => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            let fixture = PrimaryButtonFixture::new(name == "primary-button-disabled");
            app.fixture_window = Some(fixture.window);
        }
        _ => {
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.set_message(
                "未知演示场景",
                format!("没有名为 {name} 的演示场景"),
                MessageSeverity::Warning,
            );
        }
    }
}

fn wait_for_active_job(app: &mut App) -> bool {
    let started = Instant::now();
    loop {
        let _ = app.poll_active_jobs();
        if app.state.active_jobs.is_empty() {
            return true;
        }
        if started.elapsed() > Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn property_value(app: &App, label: &str) -> Option<String> {
    match app.state.properties.as_ref()? {
        Ok(snapshot) => snapshot
            .rows
            .iter()
            .find(|row| row.label == label)
            .map(|row| row.value.text()),
        Err(_) => None,
    }
}

/// State that a live presentation change must preserve in place. Comparing
/// the full selection, menu model, job snapshots and focused widget catches
/// changes that only keep a count or focus id intact.
#[derive(PartialEq, Eq)]
struct ActiveJobSnapshot {
    job_index: usize,
    cancelled: bool,
    cancel_identity: usize,
}

#[derive(PartialEq, Eq)]
struct PresentationSnapshot {
    selection: crate::selection::Selection,
    focused_widget: Option<String>,
    menu: Option<crate::ui::ContextMenuState>,
    jobs: Vec<Job>,
    active_jobs: Vec<ActiveJobSnapshot>,
    show_jobs: bool,
    next_job_id: u64,
    location: Location,
}

impl PresentationSnapshot {
    fn capture(shared: &SharedApp) -> Self {
        let app = shared.borrow();
        Self {
            selection: app.state.browse.selection().clone(),
            focused_widget: focused_widget_name(&app.window),
            menu: app.state.context_menu.clone(),
            jobs: app.state.jobs.clone(),
            active_jobs: app
                .state
                .active_jobs
                .runs()
                .iter()
                .map(|run| ActiveJobSnapshot {
                    job_index: run.job_index,
                    cancelled: run.cancel.is_cancelled(),
                    cancel_identity: run.cancel.identity(),
                })
                .collect(),
            show_jobs: app.state.show_jobs,
            next_job_id: app.state.next_job_id,
            location: app.state.browse.location().clone(),
        }
    }
}

pub fn self_check(app: &mut App) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    macro_rules! check {
        ($condition:expr, $($message:tt)*) => {
            if !($condition) {
                errors.push(format!($($message)*));
            }
        };
    }

    let fixture = make_demo_fixture("self-check");
    configure_fixture_app(app, &fixture, "self-check");
    app.navigate(
        Location::Local(LocalLocation::new(fixture.workspace.clone())),
        true,
    );
    check!(
        matches!(app.state.browse.status(), BrowseStatus::Ready),
        "initial directory listing should be ready"
    );
    check!(
        !app.state.browse.entries().is_empty(),
        "initial directory listing should contain fixture entries"
    );
    check!(
        app.state.volume_usage.is_some(),
        "local volume usage should be available in directory status"
    );

    app.set_query("周报".to_string());
    let matched_names: Vec<&str> = app
        .state
        .browse
        .entries()
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    check!(
        matched_names == vec!["周报初稿.txt", "周报终稿.txt"],
        "prefix search should return only names beginning with the query in the current directory"
    );
    app.set_query("不会匹配".to_string());
    check!(
        matches!(app.state.browse.status(), BrowseStatus::NoMatch { .. }),
        "search without matches should show the no-match state"
    );
    check!(
        app.state.browse.selection().is_empty(),
        "entering a no-match search should clear the old selection"
    );
    app.clear_query();
    check!(
        app.state.browse.selection().is_empty(),
        "clearing the query should not restore the old selection"
    );

    if let Some(report) = entry_id_by_name(app, "月报.pdf") {
        app.select_single(report);
        if let Some(summary) = entry_id_by_name(app, "月报摘要.txt") {
            app.toggle_select(summary);
        }
        app.set_view_mode(ViewMode::Grid);
        check!(
            app.state.browse.selection().len() == 2,
            "switching to grid should keep still-visible selection"
        );
        app.set_sort(SortOrder {
            field: SortField::Size,
            direction: SortDirection::Descending,
        });
        check!(
            app.state.browse.selection().len() == 2,
            "changing sort should keep still-visible selection"
        );
        app.set_view_mode(ViewMode::List);
        app.set_sort(SortOrder::default());
        app.set_hidden(true);
        if let Some(hidden) = entry_id_by_name(app, ".隐藏配置") {
            app.select_single(hidden.clone());
            app.set_hidden(false);
            check!(
                !app.state.browse.selection().contains(&hidden),
                "hiding a selected hidden item should drop its selection"
            );
        } else {
            check!(
                false,
                "hidden fixture entry should exist when hidden files are visible"
            );
        }
    } else {
        check!(false, "monthly report fixture entry should exist");
    }

    if let Some(report) = entry_id_by_name(app, "月报.pdf") {
        app.set_view_mode(ViewMode::List);
        app.select_single(report);
        app.open_properties();
        let labels: Vec<&str> = match app.state.properties.as_ref() {
            Some(Ok(snapshot)) => snapshot.rows.iter().map(|row| row.label).collect(),
            _ => Vec::new(),
        };
        check!(
            labels == vec!["名称", "所在位置", "类型", "修改时间", "大小", "占用空间"],
            "file properties should list fields in documented order"
        );
        let before = property_value(app, "大小");
        fs::write(fixture.workspace.join("月报.pdf"), vec![b'Z'; 8192]).unwrap();
        app.refresh();
        let after = property_value(app, "大小");
        check!(
            before.is_some() && after.is_some() && before != after,
            "refreshing the directory should refresh an open properties summary"
        );
        app.close_properties();
    }

    if let Some(first) = entry_id_by_name(app, "月报.pdf") {
        app.state.browse.selection_mut().clear();
        app.open_item_menu(first.clone(), false);
        let menu = app.state.context_menu.clone();
        check!(
            menu.as_ref()
                .is_some_and(|menu| menu.model.title == "月报.pdf"),
            "context menu on an unselected file should target only that file"
        );
        check!(
            menu.as_ref().is_some_and(|menu| {
                menu.trigger_focus.as_deref()
                    == Some(collection::item_widget_name(app.state.browse.view(), &first).as_str())
            }),
            "context menu should remember the triggering item for focus return"
        );
        app.close_menu();

        if let Some(second) = entry_id_by_name(app, "月报摘要.txt") {
            app.select_single(first.clone());
            app.toggle_select(second);
            app.open_item_menu(first.clone(), true);
            let multi = app.state.context_menu.clone();
            check!(
                multi
                    .as_ref()
                    .is_some_and(|menu| menu.model.title == "已选 2 项"),
                "context menu on an already-selected item should use the full selection"
            );
            check!(
                multi.as_ref().is_some_and(|menu| {
                    menu.model.actions()
                        == vec![MenuAction::Cut, MenuAction::Copy, MenuAction::MoveToTrash]
                }),
                "multi-selection menu should expose only allowed batch actions"
            );
            app.close_menu();
        }
        app.open_blank_menu();
        check!(
            app.state
                .context_menu
                .as_ref()
                .is_some_and(|menu| matches!(menu.trigger, MenuTrigger::BlankDirectory { .. })),
            "blank area menu should target the current directory, not the selection"
        );
        app.close_menu();
    }

    let jobs_before_drop = app.state.jobs.len();
    app.begin_drop(
        vec![
            fixture.job_src.join("report.txt"),
            fixture.job_src.join("notes.txt"),
        ],
        fixture.job_dst.clone(),
    );
    check!(
        app.state.drop_menu.is_some(),
        "dropping valid local items should show an explicit action menu"
    );
    check!(
        app.state.jobs.len() == jobs_before_drop,
        "releasing a drop should not submit a job before the user chooses"
    );
    app.choose_drop_option(DropOption::Cancel);
    check!(
        app.state.drop_menu.is_none() && app.state.jobs.len() == jobs_before_drop,
        "cancelling the drop menu should not submit a job"
    );
    app.begin_drop(
        vec![fixture.job_src.join("report.txt")],
        fixture.job_src.join("report.txt"),
    );
    check!(
        app.state.drop_menu.is_none(),
        "dropping onto a non-directory should be rejected"
    );
    app.begin_drop(
        vec![fixture.job_src.join("folder")],
        fixture.job_src.join("folder"),
    );
    check!(
        app.state.drop_menu.is_none(),
        "dropping a directory onto itself should be rejected"
    );

    app.state.jobs.clear();
    app.state.next_job_id = 1;
    demo_conflict_job(app, &fixture);
    check!(
        app.state
            .jobs
            .last()
            .is_some_and(|job| job.phase == JobPhase::AwaitingConflict),
        "copy conflict should wait for an explicit user decision"
    );
    check!(
        matches!(app.state.prompt, Some(PromptState::Conflict { .. })),
        "copy conflict should open the conflict dialog"
    );
    check!(
        fs::read(fixture.job_dst.join("report.txt")).ok().as_deref()
            == Some("旧目标内容".as_bytes()),
        "opening a conflict must not overwrite the existing target"
    );
    app.resolve_conflict(ConflictChoice::Cancel);
    check!(
        app.state
            .jobs
            .last()
            .is_some_and(|job| job.phase == JobPhase::Cancelled),
        "cancelling a conflict should mark the job cancelled"
    );
    check!(
        fs::read(fixture.job_dst.join("report.txt")).ok().as_deref()
            == Some("旧目标内容".as_bytes()),
        "cancelling a conflict should leave both sides unchanged"
    );

    demo_conflict_job(app, &fixture);
    app.resolve_conflict(ConflictChoice::KeepBoth);
    check!(
        wait_for_active_job(app),
        "keep-both conflict job should finish promptly"
    );
    check!(
        fs::read(fixture.job_dst.join("report (1).txt"))
            .ok()
            .as_deref()
            == Some("新版本内容".as_bytes()),
        "keep-both should create a second copy with a unique name"
    );
    check!(
        fs::read(fixture.job_dst.join("report.txt")).ok().as_deref()
            == Some("旧目标内容".as_bytes()),
        "keep-both should preserve the original target"
    );

    demo_conflict_job(app, &fixture);
    app.resolve_conflict(ConflictChoice::Skip);
    check!(
        wait_for_active_job(app),
        "skip conflict job should finish promptly"
    );
    check!(
        app.state
            .jobs
            .last()
            .is_some_and(|job| job.items[0].state.label().starts_with("已跳过")),
        "skip should report the item as skipped"
    );
    check!(
        fs::read(fixture.job_dst.join("report.txt")).ok().as_deref()
            == Some("旧目标内容".as_bytes()),
        "skip should leave the existing target untouched"
    );

    app.navigate(
        Location::Local(LocalLocation::new(fixture.partial_dst.clone())),
        true,
    );
    app.submit_job(
        JobKind::Copy,
        vec![
            fixture.partial_src.join("first.txt"),
            fixture.root.join("已拔出的卷").join("缺失.txt"),
            fixture.partial_src.join("third.txt"),
        ],
        fixture.partial_dst.clone(),
    );
    check!(
        wait_for_active_job(app),
        "partial copy job should finish promptly"
    );
    check!(
        app.state.jobs.last().is_some_and(|job| {
            job.is_partial() && job.committed_count() == 2 && job.failed_count() == 1
        }),
        "partial job should report committed and failed items separately"
    );
    check!(
        fixture.partial_dst.join("first.txt").exists()
            && fixture.partial_dst.join("third.txt").exists(),
        "committed partial items should exist at the target"
    );

    let cancel_source = fixture.cancel_src.join("large.bin");
    fs::write(&cancel_source, vec![7_u8; 256 * 1024]).unwrap();
    let cancel = CancelToken::new();
    let mut job = preflight(
        1,
        JobRequest {
            kind: JobKind::Copy,
            sources: vec![cancel_source.clone()],
            target_dir: fixture.cancel_dst.clone(),
        },
        &RealJobFs,
    );
    let mut saw_progress = false;
    run_job(&mut job, &RealJobFs, &cancel, &mut |snapshot| {
        if let ItemState::InProgress { done, .. } = &snapshot.items[0].state {
            if *done > 0 {
                saw_progress = true;
                cancel.cancel();
            }
        }
    });
    check!(
        saw_progress,
        "cancellation should occur during copy progress"
    );
    check!(
        job.phase == JobPhase::Cancelled && job.items[0].state == ItemState::Cancelled,
        "cancelled copy should report the item as cancelled"
    );
    check!(
        cancel_source.exists(),
        "cancelled copy should keep the source"
    );
    check!(
        fs::read_dir(&fixture.cancel_dst)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false),
        "cancelled copy should remove incomplete target artifacts"
    );

    let terminal_location = Location::Local(LocalLocation::new(fixture.workspace.clone()));
    app.state.handoff = HandoffController::new();
    let cancel_session = ScriptedSession::new();
    cancel_session.push_dispatch(DispatchReceipt::Queued {
        operation_id: "op-self-1".to_string(),
    });
    cancel_session.push_cancel(CancelReceipt::CancelledBeforeDispatch);
    app.state.handoff_session = Box::new(cancel_session);
    app.request_open_terminal(&terminal_location);
    check!(
        app.state
            .handoff
            .active()
            .is_some_and(|operation| matches!(operation.stage, HandoffStage::Pending { .. })),
        "handoff queue receipt should enter the pending stage"
    );
    app.handoff_cancel();
    check!(
        app.state
            .handoff
            .active()
            .is_some_and(|operation| operation.stage == HandoffStage::Cancelled),
        "confirmed cancel before dispatch should show the cancelled stage"
    );

    app.state.handoff = HandoffController::new();
    let dispatched_session = ScriptedSession::new();
    dispatched_session.push_dispatch(DispatchReceipt::Dispatched {
        operation_id: "op-self-2".to_string(),
    });
    app.state.handoff_session = Box::new(dispatched_session);
    app.request_open_terminal(&terminal_location);
    app.handoff_cancel();
    check!(
        app.state
            .handoff
            .active()
            .is_some_and(|operation| matches!(operation.stage, HandoffStage::Dispatched { .. })),
        "dispatch already started should remain dispatched after cancel attempt"
    );
    app.handoff_dismiss();
    check!(
        app.state.handoff.active().is_some(),
        "closing handoff feedback should not terminate the operation"
    );

    app.state.handoff = HandoffController::new();
    let unknown_session = ScriptedSession::new();
    unknown_session.push_dispatch(DispatchReceipt::Dispatched {
        operation_id: "op-self-3".to_string(),
    });
    unknown_session.push_query(QueryReceipt::NoReceipt);
    unknown_session.push_query(QueryReceipt::NoReceipt);
    app.state.handoff_session = Box::new(unknown_session);
    app.request_open_terminal(&terminal_location);
    app.handoff_refresh();
    check!(
        app.state
            .handoff
            .active()
            .is_some_and(|operation| operation.stage == HandoffStage::Unknown),
        "missing receipt should report an unknown result"
    );
    app.handoff_refresh();
    check!(
        app.state
            .handoff
            .active()
            .is_some_and(|operation| operation.dispatch_count == 1 && operation.query_count == 2),
        "refreshing an unknown handoff should query without re-dispatching"
    );

    app.state.network = NetworkRegistry::new();
    app.state.network.register(Box::new(network_provider()));
    app.visit_network_address("smb://nas/share");
    check!(
        matches!(app.state.browse.status(), BrowseStatus::Ready)
            && app.state.browse.entries().len() == 3,
        "authorized network directory should show the provider entries"
    );
    let network_pin = app
        .state
        .browse
        .entries()
        .iter()
        .find(|entry| entry.name == "docs")
        .map(|entry| entry.id.clone());
    if let Some(id) = network_pin {
        app.open_item_menu(id, false);
        let pin_enabled = app
            .state
            .context_menu
            .as_ref()
            .and_then(|menu| menu.model.item(MenuAction::PinBookmark))
            .is_some_and(|item| item.enabled);
        check!(
            pin_enabled,
            "network directory menu should allow pinning a bookmark"
        );
        app.close_menu();
        app.pin_current_location();
        check!(
            app.state
                .bookmarks
                .bookmarks()
                .iter()
                .any(|bookmark| matches!(bookmark.location, Location::Network(_))),
            "network bookmark should preserve its location type"
        );
    } else {
        check!(false, "network docs directory should exist");
    }
    app.navigate(
        Location::Local(LocalLocation::new(fixture.workspace.clone())),
        true,
    );
    app.visit_network_address("smb://nas/private");
    check!(
        app.state.browse.location().local_path() == Some(fixture.workspace.as_path()),
        "failed network address should not replace the current local directory"
    );
    check!(
        app.state
            .message
            .as_ref()
            .is_some_and(|message| message.title == "网络位置不可用"),
        "denied network address should explain the failure"
    );

    app.state.bookmarks =
        BookmarkController::load(FileBookmarkStore::new(fixture.config.clone()), "self-check");
    app.navigate(
        Location::Local(LocalLocation::new(fixture.workspace.clone())),
        true,
    );
    app.pin_current_location();
    let reloaded_bookmarks =
        BookmarkController::load(FileBookmarkStore::new(fixture.config.clone()), "self-check");
    check!(
        reloaded_bookmarks
            .bookmarks()
            .iter()
            .any(|bookmark| bookmark.location.local_path() == Some(fixture.workspace.as_path())),
        "bookmark should be saved and readable after reload"
    );
    let other_user =
        BookmarkController::load(FileBookmarkStore::new(fixture.config.clone()), "other-user");
    check!(
        other_user.bookmarks().is_empty(),
        "bookmarks should be isolated per user"
    );

    fs::write(&fixture.blocked_config, b"not a directory").unwrap();
    app.state.bookmarks = BookmarkController::load(
        FileBookmarkStore::new(fixture.blocked_config.clone()),
        "self-check",
    );
    app.pin_current_location();
    check!(
        app.state.message.as_ref().is_some_and(|message| {
            message.title == "无法固定到书签" && message.body.contains("书签保存失败")
        }),
        "bookmark save failure should be reported to the user"
    );
    check!(
        app.state.bookmarks.bookmarks().is_empty(),
        "failed bookmark save should keep the last saved list"
    );

    app.state.prefs = PreferencesController::load(
        FilePreferenceStore::new(fixture.blocked_config.clone()),
        "self-check",
    );
    app.set_view_mode(ViewMode::Grid);
    check!(
        app.state.browse.view() == ViewMode::Grid,
        "preference save failure should keep the change in the current window"
    );
    check!(
        app.state
            .prefs
            .save_error()
            .is_some_and(|error| error.contains("仅在当前窗口生效")),
        "preference save failure should state its scope"
    );
    check!(
        app.state
            .message
            .as_ref()
            .is_some_and(|message| message.title == "偏好设置未保存"),
        "preference save failure should show a visible message"
    );

    app.state.prefs = PreferencesController::load(
        FilePreferenceStore::new(fixture.config.clone()),
        "self-check",
    );
    app.apply_preferences(
        Preferences::default()
            .with_view(ViewMode::Grid)
            .with_sort_field(SortField::Size)
            .with_direction(SortDirection::Descending)
            .with_hidden(true),
    );
    let reopened_prefs = PreferencesController::load(
        FilePreferenceStore::new(fixture.config.clone()),
        "self-check",
    );
    check!(
        reopened_prefs.preferences() == app.state.prefs.preferences(),
        "saved preferences should reload for the same user"
    );

    app.navigate(
        Location::Local(LocalLocation::new(fixture.workspace.clone())),
        true,
    );
    app.set_view_mode(ViewMode::List);
    app.set_sort(SortOrder::default());
    app.set_hidden(false);
    let trash_source = fixture.workspace.join("待删除.txt");
    fs::write(&trash_source, "trash me").unwrap();
    app.refresh();
    if let Some(id) = entry_id_by_name(app, "待删除.txt") {
        app.select_single(id);
        app.move_selection_to_trash();
        check!(
            !trash_source.exists(),
            "moving to trash should remove the original location"
        );
        app.enter_trash();
        check!(
            app.state
                .trash_entries
                .iter()
                .any(|entry| entry.name.starts_with("待删除")),
            "trashed item should be listed in the trash"
        );
        if let Some(entry) = app
            .state
            .trash_entries
            .iter()
            .find(|entry| entry.name.starts_with("待删除"))
        {
            let name = entry.name.clone();
            app.state.trash_selected.insert(name);
        }
        app.restore_selected_trash();
        check!(
            trash_source.exists(),
            "restoring a trash item should return it to the original location"
        );
    } else {
        check!(false, "newly created file should appear after refresh");
    }

    app.navigate(
        Location::Local(LocalLocation::new(fixture.empty.clone())),
        true,
    );
    check!(
        matches!(app.state.browse.status(), BrowseStatus::Empty),
        "empty directory should have a distinct empty state"
    );
    check!(
        !app.state.browse.can_perform_selection_actions(),
        "empty directory should not expose selection actions"
    );
    app.navigate(
        Location::Local(LocalLocation::new(fixture.root.join("已拔出的卷"))),
        true,
    );
    check!(
        matches!(
            app.state.browse.status(),
            BrowseStatus::Unavailable {
                reason: crate::browse::UnavailableReason::VolumeRemoved(_)
            }
        ),
        "missing volume directory should show the unavailable state"
    );
    check!(
        app.state.browse.entries().is_empty() && app.state.browse.selection().is_empty(),
        "unavailable location should clear the old list and selection"
    );

    let _ = fs::remove_dir_all(&fixture.root);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub fn interactive_self_check(shared: &SharedApp) -> Vec<String> {
    let mut errors = Vec::new();
    macro_rules! check {
        ($condition:expr, $($message:tt)*) => {
            if !($condition) {
                errors.push(format!($($message)*));
            }
        };
    }
    {
        // Missing GTK properties must read as absent instead of panicking on
        // versions that predate them, and existing enum properties must be
        // decoded through the enum accessor rather than as plain integers.
        let settings = gtk4::Settings::default().expect("default GTK settings");
        check!(
            crate::ui::gtk_bool_property(&settings, "luwe-files-nonexistent-bool").is_none(),
            "a missing boolean GTK setting property should read as absent"
        );
        check!(
            crate::ui::gtk_string_property(&settings, "luwe-files-nonexistent-string").is_none(),
            "a missing string GTK setting property should read as absent"
        );
        check!(
            crate::ui::gtk_enum_property(&settings, "luwe-files-nonexistent-enum").is_none(),
            "a missing enum GTK setting property should read as absent"
        );
        check!(
            crate::ui::gtk_color_scheme_property(&settings).is_some(),
            "the GTK interface color scheme enum property should be readable when present"
        );
        check!(
            crate::ui::gtk_contrast_property(&settings).is_some(),
            "the GTK interface contrast enum property should be readable when present"
        );
    }
    let is_root = unsafe { libc::getuid() == 0 };
    let fixture = make_demo_fixture("ui-check");

    {
        let mut app = shared.borrow_mut();
        configure_fixture_app(&mut app, &fixture, "ui-check");
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        let bound = app.state.volume.clone();
        check!(
            bound.as_ref().is_some_and(VolumeInstance::is_verifiable),
            "fixture workspace should have a verifiable volume instance"
        );
        if let Some(id) = entry_id_by_name(&app, "月报.pdf") {
            app.open_item_menu(id.clone(), false);
            app.open_properties();
        }
        check!(
            !app.state.browse.selection().is_empty()
                && app.state.context_menu.is_some()
                && app.state.properties.is_some(),
            "volume-loss setup should have a selection, an open menu, and properties"
        );
        if let Some(bound) = bound.clone() {
            let remounted = VolumeInstance {
                id: format!("mount:{}:dev:{}", bound.mount_id + 1000, bound.device),
                mount_point: bound.mount_point.clone(),
                device: bound.device,
                mount_id: bound.mount_id + 1000,
            };
            app.state.volume_provider = Box::new(FixedVolumeProvider {
                volume: Some(remounted),
            });
            check!(
                app.tick_watch(true),
                "volume replacement should revoke the view even while jobs are active"
            );
            check!(
                matches!(
                    app.state.browse.status(),
                    BrowseStatus::Unavailable {
                        reason: UnavailableReason::VolumeRemoved(_)
                    }
                ),
                "changed volume generation should report the volume as unavailable"
            );
            check!(
                app.state.browse.entries().is_empty()
                    && app.state.browse.selection().is_empty()
                    && app.state.context_menu.is_none()
                    && app.state.drop_menu.is_none()
                    && app.state.properties.is_none(),
                "volume loss should clear the old list, selection, menu, drop, and properties"
            );
            let restored = VolumeInstance {
                id: format!("mount:{}:dev:{}", bound.mount_id + 2000, bound.device),
                mount_point: bound.mount_point.clone(),
                device: bound.device,
                mount_id: bound.mount_id + 2000,
            };
            fs::write(fixture.workspace.join("恢复后新文件.txt"), "fresh").unwrap();
            app.state.volume_provider = Box::new(FixedVolumeProvider {
                volume: Some(restored.clone()),
            });
            check!(
                app.tick_watch(true),
                "a verified readable volume should trigger a fresh read"
            );
            check!(
                matches!(app.state.browse.status(), BrowseStatus::Ready)
                    && app
                        .state
                        .browse
                        .entries()
                        .iter()
                        .any(|entry| entry.name == "恢复后新文件.txt")
                    && app.state.browse.selection().is_empty()
                    && app.state.volume == Some(restored),
                "recovery should apply only the new read and bind the new volume"
            );
            let _ = fs::remove_file(fixture.workspace.join("恢复后新文件.txt"));
        }
        app.state.volume_provider = Box::new(RealVolumeProvider);
        app.refresh();
    }

    if !is_root {
        let mut app = shared.borrow_mut();
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        if let Some(id) = entry_id_by_name(&app, "月报.pdf") {
            app.select_single(id);
        }
        let original_mode = fs::metadata(&fixture.workspace)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777;
        fs::set_permissions(&fixture.workspace, fs::Permissions::from_mode(0o000)).unwrap();
        let revoked = app.tick_watch(false);
        check!(
            revoked
                && matches!(
                    app.state.browse.status(),
                    BrowseStatus::Unavailable {
                        reason: UnavailableReason::PermissionDenied(_)
                    }
                ),
            "revoking directory read permission should mark the view unavailable"
        );
        check!(
            app.state.browse.entries().is_empty() && app.state.browse.selection().is_empty(),
            "permission revocation should clear the old list and selection"
        );
        fs::set_permissions(
            &fixture.workspace,
            fs::Permissions::from_mode(original_mode),
        )
        .unwrap();
        fs::write(fixture.workspace.join("权限恢复后.txt"), "fresh").unwrap();
        let recovered = app.tick_watch(false);
        check!(
            recovered
                && matches!(app.state.browse.status(), BrowseStatus::Ready)
                && app
                    .state
                    .browse
                    .entries()
                    .iter()
                    .any(|entry| entry.name == "权限恢复后.txt")
                && app.state.browse.selection().is_empty(),
            "restoring permission should use a fresh read without restoring old selection"
        );
        let _ = fs::remove_file(fixture.workspace.join("权限恢复后.txt"));
    }

    {
        let mut app = shared.borrow_mut();
        let memory = Arc::new(
            MemoryNetworkProvider::new("ui-check", vec![NetworkScheme::Smb]).with_directory(
                "smb://nas/share",
                vec![RemoteEntry {
                    name: "docs".to_string(),
                    kind: crate::entry::EntryKind::Directory,
                    size: None,
                }],
            ),
        );
        app.state.network = NetworkRegistry::new();
        app.state.network.register(Box::new(memory.clone()));
        app.visit_network_address("smb://nas/share");
        if let Some(id) = entry_id_by_name(&app, "docs") {
            app.open_item_menu(id, false);
        }
        memory.set_failure(Some(NetworkError::Disconnected("连接已中断".to_string())));
        check!(
            app.tick_watch(false),
            "network disconnect should revoke the current remote directory"
        );
        check!(
            matches!(
                app.state.browse.status(),
                BrowseStatus::Unavailable {
                    reason: UnavailableReason::NetworkUnavailable(_)
                }
            ) && app.state.browse.entries().is_empty()
                && app.state.browse.selection().is_empty()
                && app.state.context_menu.is_none(),
            "network loss should clear the old list, selection, and actions"
        );
        memory.set_directory(
            "smb://nas/share",
            vec![RemoteEntry {
                name: "fresh.txt".to_string(),
                kind: crate::entry::EntryKind::File,
                size: Some(5),
            }],
        );
        memory.set_failure(None);
        check!(
            app.tick_watch(false),
            "network recovery should apply a fresh provider read"
        );
        check!(
            matches!(app.state.browse.status(), BrowseStatus::Ready)
                && app
                    .state
                    .browse
                    .entries()
                    .iter()
                    .any(|entry| entry.name == "fresh.txt")
                && app.state.browse.selection().is_empty(),
            "network recovery should replace stale entries and keep selection clear"
        );
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
    }

    {
        let mut app = shared.borrow_mut();
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        let drop_root = fixture.root.join("drop-check");
        let src_dir = drop_root.join("src");
        let dst = drop_root.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let source = src_dir.join("a.txt");
        fs::write(&source, "original").unwrap();
        app.state.jobs.clear();
        let jobs_before = app.state.jobs.len();
        app.begin_drop(vec![source.clone()], dst.clone());
        check!(
            app.state.drop_menu.is_some(),
            "valid drop should open the explicit action menu"
        );
        let held = src_dir.join("held.txt");
        fs::rename(&source, &held).unwrap();
        fs::write(&source, "replacement").unwrap();
        app.choose_drop_option(DropOption::MoveHere);
        check!(
            app.state.drop_menu.is_none()
                && app.state.jobs.len() == jobs_before
                && app.state.message.as_ref().is_some_and(|message| {
                    message.title == "拖放已失效"
                        && !dst.join("a.txt").exists()
                        && fs::read(&source).ok().as_deref() == Some(b"replacement")
                        && fs::read(&held).ok().as_deref() == Some(b"original")
                }),
            "replacing the source after opening drop must not submit or move the replacement"
        );

        let source2 = src_dir.join("b.txt");
        fs::write(&source2, "two").unwrap();
        app.begin_drop(vec![source2], dst.clone());
        let old_dst = drop_root.join("dst-old");
        fs::rename(&dst, &old_dst).unwrap();
        fs::create_dir(&dst).unwrap();
        app.choose_drop_option(DropOption::CopyHere);
        check!(
            app.state.jobs.len() == jobs_before
                && app
                    .state
                    .message
                    .as_ref()
                    .is_some_and(|message| message.title == "拖放已失效")
                && fs::read_dir(&dst).unwrap().flatten().next().is_none(),
            "replacing the drop target after opening drop must not submit a job"
        );

        if !is_root {
            let dst2 = drop_root.join("dst2");
            fs::create_dir(&dst2).unwrap();
            let source3 = src_dir.join("c.txt");
            fs::write(&source3, "three").unwrap();
            app.begin_drop(vec![source3], dst2.clone());
            let mode = fs::metadata(&dst2).unwrap().permissions().mode() & 0o7777;
            fs::set_permissions(&dst2, fs::Permissions::from_mode(0o555)).unwrap();
            app.choose_drop_option(DropOption::CopyHere);
            fs::set_permissions(&dst2, fs::Permissions::from_mode(mode)).unwrap();
            check!(
                app.state.jobs.len() == jobs_before
                    && app.state.message.as_ref().is_some_and(|message| {
                        message.title == "拖放已失效" && message.body.contains("不可写")
                    })
                    && fs::read_dir(&dst2).unwrap().flatten().next().is_none(),
                "revoking target write permission after opening drop must reject the drop"
            );
        }
    }

    {
        let mut app = shared.borrow_mut();
        app.state.bookmarks =
            BookmarkController::load(FileBookmarkStore::new(fixture.config.clone()), "ui-check");
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        if let Some(dir_id) = entry_id_by_name(&app, "项目资料") {
            app.select_single(dir_id.clone());
            app.open_blank_menu();
            check!(
                app.state
                    .context_menu
                    .as_ref()
                    .is_some_and(|menu| matches!(menu.target, MenuTarget::BlankDirectory { .. })),
                "blank menu with a selected subdirectory should target the blank directory"
            );
            app.run_menu_action(MenuAction::PinBookmark);
            check!(
                app.state
                    .bookmarks
                    .bookmarks()
                    .last()
                    .and_then(|bookmark| bookmark.location.local_path())
                    == Some(fixture.workspace.as_path()),
                "blank-area pin should use the blank directory, not the selected subdirectory"
            );
            app.open_blank_menu();
            app.run_menu_action(MenuAction::NewFolder);
            check!(
                matches!(
                    app.state.prompt.as_ref(),
                    Some(PromptState::NewFolder { target_dir, .. })
                        if target_dir == &fixture.workspace
                ),
                "blank-area new folder should use the blank directory"
            );
            app.state.prompt = None;
            app.state.handoff = HandoffController::new();
            app.state.handoff_session = Box::new(ScriptedSession::new());
            app.open_blank_menu();
            app.run_menu_action(MenuAction::OpenTerminal);
            check!(
                app.state
                    .handoff
                    .active()
                    .is_some_and(|operation| operation.request.binding.path == fixture.workspace),
                "blank-area terminal action should use the blank directory"
            );
            app.handoff_dismiss();
        }

        app.navigate(
            Location::Local(LocalLocation::new(fixture.job_src.clone())),
            true,
        );
        if let Some(report) = entry_id_by_name(&app, "report.txt") {
            app.select_single(report);
            app.run_menu_action(MenuAction::Copy);
        }
        check!(
            app.state.clipboard.is_some(),
            "copying a file should fill the clipboard before the paste check"
        );
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        if let Some(file) = entry_id_by_name(&app, "月报.pdf") {
            app.select_single(file);
        }
        if let Some(dir_id) = entry_id_by_name(&app, "项目资料") {
            app.open_item_menu(dir_id.clone(), false);
            check!(
                app.state.context_menu.as_ref().is_some_and(|menu| {
                    menu.model.title == "项目资料"
                        && matches!(
                            &menu.target,
                            MenuTarget::Entries { entries, .. }
                                if entries.len() == 1 && entries[0].id == dir_id
                        )
                }),
                "unselected directory menu should target only the triggering item"
            );
            check!(
                app.state.browse.selection().len() == 1
                    && app.state.browse.selection().contains(&dir_id),
                "opening a menu on an unselected item should select only that item"
            );
            app.run_menu_action(MenuAction::Paste);
            let target = fixture.workspace.join("项目资料");
            check!(
                app.state.jobs.len() == 1
                    && app
                        .state
                        .jobs
                        .last()
                        .is_some_and(|job| job.target_dir == target),
                "paste from a directory item menu should target that directory"
            );
            check!(
                wait_for_active_job(&mut app),
                "directory-targeted paste job should finish promptly"
            );
            check!(
                target.join("report.txt").exists(),
                "directory-targeted paste should create the file inside that directory"
            );
            let _ = fs::remove_file(target.join("report.txt"));
        }

        app.navigate(
            Location::Local(LocalLocation::new(fixture.empty.clone())),
            true,
        );
        app.pin_current_location();
        let index = app.state.bookmarks.bookmarks().len().saturating_sub(1);
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        if let Some(file) = entry_id_by_name(&app, "月报.pdf") {
            app.select_single(file);
        }
        app.open_bookmark_menu(index);
        app.run_menu_action(MenuAction::Open);
        check!(
            app.state.browse.location().local_path() == Some(fixture.empty.as_path()),
            "bookmark menu open should navigate to the bookmark, not the selected file"
        );
    }

    if !is_root {
        let ro_dir = fixture.root.join("readonly-dir");
        fs::create_dir_all(&ro_dir).unwrap();
        let ro_file = ro_dir.join("readable.txt");
        fs::write(&ro_file, "readable").unwrap();
        let original_mode = fs::metadata(&ro_dir).unwrap().permissions().mode() & 0o7777;
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        {
            let mut app = shared.borrow_mut();
            app.navigate(Location::Local(LocalLocation::new(ro_dir.clone())), true);
            if let Some(file_id) = entry_id_by_name(&app, "readable.txt") {
                app.select_single(file_id.clone());
                let context = app.context_for();
                check!(
                    context.actions.copy.enabled
                        && !context.actions.cut.enabled
                        && !context.actions.rename.enabled
                        && !context.actions.move_to_trash.enabled,
                    "a readable file in a read-only directory should be copyable but not movable"
                );
                app.open_item_menu(file_id, true);
                check!(
                    app.state.context_menu.as_ref().is_some_and(|menu| {
                        menu.model
                            .item(MenuAction::Copy)
                            .is_some_and(|item| item.enabled)
                            && menu
                                .model
                                .item(MenuAction::Cut)
                                .is_some_and(|item| !item.enabled)
                            && menu
                                .model
                                .item(MenuAction::Rename)
                                .is_some_and(|item| !item.enabled)
                            && menu
                                .model
                                .item(MenuAction::MoveToTrash)
                                .is_some_and(|item| !item.enabled)
                    }),
                    "read-only context menu should match the shared action permissions"
                );
                app.close_menu();
            }
        }
        render_all(shared);
        {
            let app = shared.borrow();
            let copy = find_widget_by_name(&app.window, "focus:action:action.copy");
            let cut = find_widget_by_name(&app.window, "focus:action:action.cut");
            let trash = find_widget_by_name(&app.window, "focus:action:action.trash");
            check!(
                copy.as_ref().is_some_and(|widget| widget.is_sensitive()),
                "read-only toolbar should keep Copy enabled"
            );
            check!(
                cut.as_ref().is_some_and(|widget| !widget.is_sensitive()),
                "read-only toolbar should disable Cut"
            );
            check!(
                trash.as_ref().is_some_and(|widget| !widget.is_sensitive()),
                "read-only toolbar should disable Move to Trash"
            );
            if let Some(cut) = cut {
                let reason = find_widget_by_name(&app.window, "reason:focus:action:action.cut");
                let reason_label = reason.and_then(|widget| widget.downcast::<Label>().ok());
                check!(
                    reason_label
                        .as_ref()
                        .is_some_and(|label| label.text() == "没有移除源对象的权限"),
                    "disabled cut should show the adjacent permission reason"
                );
                check!(
                    reason_label
                        .as_ref()
                        .is_some_and(|label| !label.is_focusable()),
                    "disabled reason text must not enter the Tab order"
                );
                check!(
                    accessible_property_matches(
                        &cut,
                        gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                        "没有移除源对象的权限"
                    ),
                    "disabled cut should keep the accessible description"
                );
            }
        }
        let mut app = shared.borrow_mut();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(original_mode)).unwrap();
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
    }

    {
        let mut app = shared.borrow_mut();
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        app.set_view_mode(ViewMode::Grid);
        app.set_hidden(false);
        app.state.show_sidebar = false;
        app.state.show_properties = false;
        app.state.preview.index_ready = true;
        let png_id = entry_id_by_name(&app, "设计稿.png");
        check!(
            png_id.is_some(),
            "fixture image should exist for preview check"
        );
        drop(app);
        render_all(shared);
        if let Some(key) = png_id.as_ref().map(collection::entry_key) {
            let app = shared.borrow();
            check!(
                find_widget_by_name(&app.window, &format!("grid-thumb:{key}")).is_some(),
                "a decoded fixture preview should be attached to its grid card"
            );
        }
        let png_path = fixture.workspace.join("设计稿.png");
        if !is_root {
            let original_mode = fs::metadata(&png_path).unwrap().permissions().mode() & 0o7777;
            fs::set_permissions(&png_path, fs::Permissions::from_mode(0o000)).unwrap();
            render_all(shared);
            if let Some(key) = png_id.as_ref().map(collection::entry_key) {
                let app = shared.borrow();
                check!(
                    find_widget_by_name(&app.window, &format!("grid-thumb:{key}")).is_none()
                        && find_widget_by_name(&app.window, &format!("grid-icon:{key}")).is_some(),
                    "revoking image read permission should replace the thumbnail with an icon"
                );
            }
            fs::set_permissions(&png_path, fs::Permissions::from_mode(original_mode)).unwrap();
        } else {
            let mut app = shared.borrow_mut();
            app.state.preview.index_ready = false;
            drop(app);
            render_all(shared);
            if let Some(key) = png_id.as_ref().map(collection::entry_key) {
                let app = shared.borrow();
                check!(
                    find_widget_by_name(&app.window, &format!("grid-thumb:{key}")).is_none()
                        && find_widget_by_name(&app.window, &format!("grid-icon:{key}")).is_some(),
                    "unavailable preview access should fall back to the type icon"
                );
            }
            let mut app = shared.borrow_mut();
            app.state.preview.index_ready = true;
        }
        let mut app = shared.borrow_mut();
        app.set_view_mode(ViewMode::List);
    }

    {
        let ext_dir = fixture.root.join("external-volume");
        fs::create_dir_all(&ext_dir).unwrap();
        let home_volume = LocalFs::volume_instance(&fixture.home).unwrap();
        let external_volume = VolumeInstance {
            id: format!("mount:901:dev:{}", home_volume.device),
            mount_point: ext_dir.clone(),
            device: home_volume.device,
            mount_id: 901,
        };
        let home_trash = fixture.root.join("home-trash-ui-check");
        let uid = unsafe { libc::getuid() };
        let trash = TrashService::new(home_trash, uid, home_volume.id.clone());
        let home_sentinel = fixture.home.join("home-sentinel.txt");
        fs::write(&home_sentinel, "home").unwrap();
        let home_entry = trash.move_to_trash(&home_sentinel, &home_volume).unwrap();
        let external_file = ext_dir.join("external.txt");
        fs::write(&external_file, "external").unwrap();
        let mut app = shared.borrow_mut();
        app.state.trash = trash;
        app.state.volume_provider = Box::new(FixedVolumeProvider {
            volume: Some(external_volume.clone()),
        });
        app.navigate(Location::Local(LocalLocation::new(ext_dir.clone())), true);
        if let Some(id) = entry_id_by_name(&app, "external.txt") {
            app.select_single(id);
            app.move_selection_to_trash();
        }
        check!(
            !external_file.exists(),
            "external file should move into its volume trash"
        );
        app.enter_trash();
        check!(
            app.state
                .trash_scope
                .as_ref()
                .is_some_and(|scope| scope.volume == external_volume)
                && app
                    .state
                    .trash_entries
                    .iter()
                    .any(|entry| entry.name.starts_with("external")),
            "trash view should list the external volume's trash for the current volume"
        );
        if let Some(entry) = app
            .state
            .trash_entries
            .iter()
            .find(|entry| entry.name.starts_with("external"))
            .cloned()
        {
            app.state.trash_selected.insert(entry.name);
            app.restore_selected_trash();
        }
        check!(
            external_file.exists(),
            "restoring an external trash item should return it to its original path"
        );

        app.navigate(Location::Local(LocalLocation::new(ext_dir.clone())), true);
        if let Some(id) = entry_id_by_name(&app, "external.txt") {
            app.select_single(id);
            app.move_selection_to_trash();
        }
        app.enter_trash();
        app.open_blank_menu();
        app.run_menu_action(MenuAction::EmptyTrash);
        check!(
            matches!(
                &app.state.prompt,
                Some(PromptState::EmptyTrash { scope_dir, .. })
                    if scope_dir == &ext_dir.join(format!(".Trash-{uid}"))
            ),
            "empty-trash confirmation should retain the current external volume scope"
        );
        app.confirm_empty_trash();
        check!(
            app.state.trash_entries.is_empty() && !external_file.exists(),
            "empty trash should remove only the current volume's trash entries"
        );
        check!(
            home_entry.trash_path.exists(),
            "emptying an external volume trash must not touch the home trash"
        );
        app.state.volume_provider = Box::new(RealVolumeProvider);
        app.state.trash = TrashService::for_home(&fixture.home);
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
    }

    {
        let mut app = shared.borrow_mut();
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        app.state.jobs.clear();
        app.state.next_job_id = 1;
        let first_target = fixture.root.join("track-dst-1");
        let second_target = fixture.root.join("track-dst-2");
        fs::create_dir_all(&first_target).unwrap();
        fs::create_dir_all(&second_target).unwrap();
        let large = fixture.root.join("track-large.bin");
        fs::write(&large, vec![3_u8; 16 * 1024 * 1024]).unwrap();
        app.submit_job(JobKind::Copy, vec![large.clone()], first_target.clone());
        app.submit_job(
            JobKind::Copy,
            vec![fixture.job_src.join("report.txt")],
            second_target.clone(),
        );
        check!(
            app.state.jobs.len() == 2
                && app.state.active_jobs.contains_job(0)
                && app.state.active_jobs.contains_job(1),
            "submitting a second job must keep both job receivers tracked"
        );
        app.cancel_job(0);
        check!(
            wait_for_active_job(&mut app),
            "both tracked jobs should reach a terminal state promptly"
        );
        check!(
            app.state
                .jobs
                .first()
                .is_some_and(|job| job.phase == JobPhase::Cancelled),
            "cancelling job 0 should not be overwritten by job 1"
        );
        check!(
            app.state
                .jobs
                .get(1)
                .is_some_and(|job| job.committed_count() == 1)
                && second_target.join("report.txt").exists(),
            "job 1 should still commit when job 0 is cancelled"
        );
        check!(
            fs::read_dir(&first_target)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false),
            "cancelled job 0 should not leave a partial target"
        );
        let _ = fs::remove_file(&large);

        app.state.active_jobs = ActiveJobs::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        let token = CancelToken::new();
        let observed_token = token.clone();
        app.state.active_jobs.push(ActiveJobRun {
            job_index: 0,
            cancel: token,
            receiver,
        });
        check!(
            !app.begin_window_close() && app.state.closing && observed_token.is_cancelled(),
            "closing while a job is active should wait and cancel that job"
        );
        let mut final_snapshot = app.state.jobs[0].clone();
        final_snapshot.phase = JobPhase::Finished;
        sender.send(final_snapshot).unwrap();
        drop(sender);
        check!(
            wait_for_active_job(&mut app) && app.state.active_jobs.is_empty(),
            "active jobs should drain before the window is allowed to close"
        );
        check!(
            app.begin_window_close(),
            "closing should proceed only after active jobs finish safely"
        );
        app.state.closing = false;
    }

    {
        let mut app = shared.borrow_mut();
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        let location = Location::Local(LocalLocation::new(fixture.workspace.clone()));
        let session = Arc::new(ScriptedSession::new());
        session.push_dispatch(DispatchReceipt::Queued {
            operation_id: "op-repeat".to_string(),
        });
        session.push_query(QueryReceipt::Pending);
        app.state.handoff = HandoffController::new();
        app.state.request_counter = 0;
        app.state.handoff_session = Box::new(SharedSession(session.clone()));
        app.request_open_terminal(&location);
        app.request_open_terminal(&location);
        let counts = session.counts();
        check!(
            counts.dispatch == 1 && counts.query == 1 && app.state.request_counter == 1,
            "repeated activation should query the original handoff request without re-dispatching"
        );
        check!(
            app.state
                .handoff
                .active()
                .is_some_and(|operation| operation.request.request_id == RequestId("req-1".into())),
            "repeated activation should keep the original request identifier"
        );

        let unknown = Arc::new(ScriptedSession::new());
        unknown.push_dispatch(DispatchReceipt::NoReceipt);
        unknown.push_query(QueryReceipt::NoReceipt);
        app.state.handoff = HandoffController::new();
        app.state.request_counter = 0;
        app.state.handoff_session = Box::new(SharedSession(unknown.clone()));
        app.request_open_terminal(&location);
        check!(
            app.state.handoff.active().is_some_and(|operation| {
                operation.stage == HandoffStage::Unknown && operation.dispatch_count == 1
            }),
            "a first dispatch without a receipt should enter an unknown stage"
        );
        app.handoff_refresh();
        check!(
            app.state.handoff.active().is_some_and(|operation| {
                operation.stage == HandoffStage::Unknown
                    && operation.dispatch_count == 1
                    && operation.query_count == 1
            }) && unknown.counts().dispatch == 1
                && unknown.counts().query == 1,
            "refreshing an unknown first dispatch should query only the original request"
        );
        app.handoff_dismiss();
    }

    {
        let mut app = shared.borrow_mut();
        app.state.bookmarks = BookmarkController::load(
            FileBookmarkStore::new(fixture.config.clone()),
            "ui-check-sidebar",
        );
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        app.state.clipboard = None;
        app.state.browse.selection_mut().clear();
        app.close_menu();
        app.set_view_mode(ViewMode::List);
        drop(app);
        render_all(shared);
        wait_for_layout(shared);
    }

    {
        let app = shared.borrow();
        let paste = find_widget_by_name(&app.window, "focus:action:action.paste")
            .expect("paste button should be rendered in browse mode");
        check!(
            !paste.is_sensitive(),
            "empty clipboard should disable paste"
        );
        let reason = find_widget_by_name(&app.window, "reason:focus:action:action.paste");
        let reason_label = reason.and_then(|widget| widget.downcast::<Label>().ok());
        check!(
            reason_label
                .as_ref()
                .is_some_and(|label| label.text() == "剪贴板为空"),
            "disabled paste should show the adjacent clipboard reason without hover"
        );
        check!(
            reason_label
                .as_ref()
                .is_some_and(|label| !label.is_focusable()),
            "disabled reason text must not enter the Tab order"
        );
        check!(
            accessible_property_matches(
                &paste,
                gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                "剪贴板为空"
            ),
            "disabled paste should keep the accessible description"
        );
        let properties = find_widget_by_name(&app.window, "focus:action:action.properties")
            .expect("properties button should be rendered in browse mode");
        check!(
            !properties.is_sensitive(),
            "no selection should disable properties"
        );
        check!(
            find_widget_by_name(&app.window, "reason:focus:action:action.properties")
                .and_then(|widget| widget.downcast::<Label>().ok())
                .is_some_and(|label| label.text() == "请选一项"),
            "disabled properties should show the adjacent selection reason without hover"
        );
        check!(
            accessible_property_matches(
                &properties,
                gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                "请选一项"
            ),
            "disabled properties should keep the accessible description"
        );
    }

    {
        let app = shared.borrow();
        let clear = find_widget_by_name(&app.window, "search-clear")
            .expect("search clear button should be rendered");
        check!(
            !clear.is_visible(),
            "search clear should be hidden while the query is empty"
        );
        let entry = find_widget_by_name(&app.window, "search-entry")
            .and_then(|widget| widget.downcast_ref::<GtkEntry>().cloned())
            .expect("search entry should be rendered");
        drop(app);
        entry.set_text("周报");
        drain_main_loop(20);
    }
    {
        let app = shared.borrow();
        check!(
            app.state.browse.query() == "周报",
            "typing in the search entry should update the browse query"
        );
        let clear = find_widget_by_name(&app.window, "search-clear")
            .expect("search clear button should be rendered");
        check!(
            clear.is_visible(),
            "typing from an empty query should show the search clear entry immediately"
        );
        check!(
            !app.state.browse.entries().is_empty()
                && app
                    .state
                    .browse
                    .entries()
                    .iter()
                    .all(|entry| entry.name.starts_with("周报")),
            "typed query should filter the current directory by name prefix"
        );
        drop(app);
        clear.emit_by_name::<()>("clicked", &[]);
        drain_main_loop(30);
        wait_for_layout(shared);
    }
    {
        let app = shared.borrow();
        check!(
            app.state.browse.query().is_empty(),
            "activating the clear control should empty the query"
        );
        check!(
            app.state.browse.entries().len() > 2,
            "activating the clear control should restore the full directory listing"
        );
        let entry = find_widget_by_name(&app.window, "search-entry")
            .expect("search entry should be rendered after clearing");
        check!(
            contains_focus(&entry),
            "clearing the query should return focus to the search entry"
        );
        let clear = find_widget_by_name(&app.window, "search-clear")
            .expect("search clear button should be rendered after clearing");
        check!(
            !clear.is_visible(),
            "clearing the query should hide the clear control again"
        );
    }

    {
        let mut app = shared.borrow_mut();
        app.navigate(
            Location::Local(LocalLocation::new(fixture.workspace.clone())),
            true,
        );
        app.set_view_mode(ViewMode::List);
        app.state.show_sidebar = false;
        app.state.show_properties = false;
        drop(app);
        let mut check_header = |sort: SortOrder, name: &str, size: &str, modified: Option<&str>| {
            {
                let mut app = shared.borrow_mut();
                app.set_sort(sort);
            }
            render_all(shared);
            let app = shared.borrow();
            check!(
                header_label(&app.window, "list-header-name").as_deref() == Some(name),
                "list header should project the active name sort ({name})"
            );
            check!(
                header_label(&app.window, "list-header-size").as_deref() == Some(size),
                "list header should project the active size sort ({size})"
            );
            if app.state.narrow {
                check!(
                    header_label(&app.window, "list-header-modified").is_none(),
                    "narrow list header should omit the modified column"
                );
            } else {
                check!(
                    header_label(&app.window, "list-header-modified").as_deref() == modified,
                    "list header should project the active modified sort"
                );
            }
        };
        check_header(SortOrder::default(), "名称 ↑", "大小", Some("修改时间"));
        check_header(
            SortOrder {
                field: SortField::Name,
                direction: SortDirection::Descending,
            },
            "名称 ↓",
            "大小",
            Some("修改时间"),
        );
        check_header(
            SortOrder {
                field: SortField::Size,
                direction: SortDirection::Descending,
            },
            "名称",
            "大小 ↓",
            Some("修改时间"),
        );
        check_header(
            SortOrder {
                field: SortField::Modified,
                direction: SortDirection::Ascending,
            },
            "名称",
            "大小",
            Some("修改时间 ↑"),
        );
        {
            let mut app = shared.borrow_mut();
            app.set_sort(SortOrder::default());
        }
        render_all(shared);
    }

    {
        let pref_path = fixture.config.join("preferences-ui-check.json");
        let send_popover_key = |shared: &SharedApp, key: gdk::Key| -> bool {
            let controllers: Vec<EventControllerKey> = {
                let app = shared.borrow();
                let Some(popover) = app.auxiliary_popover.as_ref() else {
                    return false;
                };
                let Some(content) = popover.child() else {
                    return false;
                };
                let list = content.observe_controllers();
                (0..list.n_items())
                    .filter_map(|index| list.item(index))
                    .filter_map(|item| item.downcast::<EventControllerKey>().ok())
                    .collect()
            };
            let keyval = key.into_glib();
            let mut stopped = false;
            for controller in controllers {
                let handled: bool = controller.emit_by_name(
                    "key-pressed",
                    &[&keyval, &0u32, &gdk::ModifierType::empty()],
                );
                stopped |= handled;
            }
            stopped
        };
        let click_popover_row = |shared: &SharedApp, name: &str| -> bool {
            let row = {
                let app = shared.borrow();
                app.auxiliary_popover
                    .as_ref()
                    .and_then(|popover| find_widget_by_name(popover, name))
                    .and_then(|widget| widget.downcast::<gtk4::ListBoxRow>().ok())
            };
            let Some(row) = row else {
                return false;
            };
            let controllers = row.observe_controllers();
            let mut emitted = false;
            for index in 0..controllers.n_items() {
                if let Some(gesture) = controllers
                    .item(index)
                    .and_then(|item| item.downcast::<GestureClick>().ok())
                {
                    gesture.emit_by_name::<()>("released", &[&1i32, &0.0f64, &0.0f64]);
                    emitted = true;
                }
            }
            emitted
        };
        let popover_open_mapped = |shared: &SharedApp| -> bool {
            let app = shared.borrow();
            app.state.sort_popover_open
                && app
                    .auxiliary_popover
                    .as_ref()
                    .is_some_and(gtk4::prelude::WidgetExt::is_mapped)
        };
        let rendered_rows = |shared: &SharedApp| -> Vec<String> {
            let app = shared.borrow();
            let Some(view) = find_widget_by_name(&app.window, "collection-view") else {
                return Vec::new();
            };
            collect_widgets(&view, &|widget| widget.widget_name().starts_with("row:"))
                .into_iter()
                .map(|widget| widget.widget_name().to_string())
                .collect()
        };
        let expected_rows = |shared: &SharedApp| -> Vec<String> {
            let app = shared.borrow();
            app.state
                .browse
                .entries()
                .iter()
                .map(|entry| format!("row:{}", collection::entry_key(&entry.id)))
                .collect()
        };
        let focused_option = |app: &App, name: &str| -> bool {
            app.auxiliary_popover
                .as_ref()
                .and_then(|popover| find_widget_by_name(popover, name))
                .is_some_and(|row| row.has_focus())
        };
        let saved_preferences = |path: &std::path::Path| -> Option<serde_json::Value> {
            fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
        };
        {
            let mut app = shared.borrow_mut();
            app.set_sort(SortOrder::default());
            app.state.sort_popover_open = false;
            app.state.context_menu = None;
            app.state.more_paths_open = false;
            app.state.show_sidebar = false;
            app.state.show_properties = false;
        }
        render_all(shared);
        wait_for_layout(shared);
        let asc_rows = rendered_rows(shared);
        check!(
            !asc_rows.is_empty(),
            "the fixture list should render rows before sorting"
        );
        let saved_before = fs::read(&pref_path).ok();
        let sort_button = find_widget_by_name(&shared.borrow().window, "focus:action:action.sort")
            .expect("sort command button should be rendered");
        sort_button.emit_by_name::<()>("clicked", &[]);
        check!(
            pump_main_loop_until(shared, 1000, |app| {
                app.state.sort_popover_open && app.auxiliary_popover.is_some()
            }),
            "clicking the sort command should open the sort popover"
        );
        wait_for_layout(shared);
        pump_main_loop_until(shared, 250, |_| false);
        check!(
            popover_open_mapped(shared),
            "the sort popover should stay open and mapped after the SDK event pump"
        );
        check!(
            pump_main_loop_until(shared, 500, |app| focused_option(
                app,
                "focus:option:name-asc"
            )),
            "the sort popover should focus the current option"
        );
        {
            let app = shared.borrow();
            let Some(popover) = app.auxiliary_popover.as_ref() else {
                errors.push("sort popover closed during synthetic input. Run the interaction checks with GDK_BACKEND=x11 xvfb-run -a luwe-files --self-check".into());
                return errors;
            };
            let current = find_widget_by_name(popover, "focus:option:name-asc")
                .expect("current sort option should be rendered");
            let next = find_widget_by_name(popover, "focus:option:name-desc")
                .expect("next sort option should be rendered");
            check!(
                accessible_state_matches(&current, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 1)
                    && accessible_state_matches(&next, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 0),
                "the sort options should expose the current selection to assistive technology"
            );
        }
        render_all(shared);
        wait_for_layout(shared);
        pump_main_loop_until(shared, 250, |_| false);
        check!(
            popover_open_mapped(shared),
            "re-rendering with an open sort popover should keep it open and mapped"
        );
        check!(
            pump_main_loop_until(shared, 500, |app| focused_option(
                app,
                "focus:option:name-asc"
            )),
            "the rebuilt sort popover should focus the current option"
        );

        check!(
            send_popover_key(shared, gdk::Key::Down),
            "Down should be handled by the sort popover"
        );
        pump_main_loop_until(shared, 150, |_| false);
        check!(
            focused_option(&shared.borrow(), "focus:option:name-desc"),
            "Down should move focus to the next sort option"
        );
        check!(
            shared.borrow().state.browse.sort() == SortOrder::default()
                && shared.borrow().state.prefs.preferences().sort == SortOrder::default(),
            "browsing sort options with Down must not change the sort"
        );
        check!(
            shared
                .borrow()
                .auxiliary_popover
                .as_ref()
                .is_some_and(|popover| {
                    find_widget_by_name(popover, "focus:option:name-asc").is_some_and(|row| {
                        accessible_state_matches(&row, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 1)
                    }) && find_widget_by_name(popover, "focus:option:name-desc").is_some_and(
                        |row| {
                            accessible_state_matches(
                                &row,
                                gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED,
                                0,
                            )
                        },
                    )
                }),
            "moving focus must not move the current sort marker"
        );
        check!(
            header_label(&shared.borrow().window, "list-header-name").as_deref() == Some("名称 ↑"),
            "moving focus must not change the list header"
        );
        check!(
            rendered_rows(shared) == asc_rows,
            "browsing sort options must not reorder the rendered list"
        );
        check!(
            fs::read(&pref_path).ok() == saved_before,
            "browsing sort options must not persist preferences"
        );
        check!(
            popover_open_mapped(shared),
            "the sort popover should stay open and mapped while focus moves"
        );
        check!(
            send_popover_key(shared, gdk::Key::Down),
            "Down should be handled again"
        );
        check!(
            focused_option(&shared.borrow(), "focus:option:size-asc"),
            "a second Down should focus the next option"
        );
        check!(
            shared.borrow().state.browse.sort() == SortOrder::default(),
            "browsing further must not change the sort"
        );
        check!(
            send_popover_key(shared, gdk::Key::Up),
            "Up should be handled by the sort popover"
        );
        check!(
            focused_option(&shared.borrow(), "focus:option:name-desc"),
            "Up should move focus back without committing"
        );
        check!(
            shared.borrow().state.browse.sort() == SortOrder::default(),
            "moving focus back must not change the sort"
        );
        check!(
            send_popover_key(shared, gdk::Key::Return),
            "Return should be handled by the sort popover"
        );
        check!(
            pump_main_loop_until(shared, 1500, |app| {
                app.state.browse.sort()
                    == SortOrder {
                        field: SortField::Name,
                        direction: SortDirection::Descending,
                    }
            }),
            "pressing Return on a focused sort option should apply it"
        );
        check!(
            pump_main_loop_until(shared, 500, |app| {
                !app.state.sort_popover_open && app.auxiliary_popover.is_none()
            }),
            "pressing Return should close the sort popover"
        );
        wait_for_layout(shared);
        check!(
            pump_main_loop_until(shared, 500, |app| {
                find_widget_by_name(&app.window, "focus:action:action.sort")
                    .is_some_and(|button| button.has_focus())
            }),
            "committing the sort should return focus to the sort command"
        );
        check!(
            header_label(&shared.borrow().window, "list-header-name").as_deref() == Some("名称 ↓"),
            "the list header should follow the sort chosen with Return"
        );
        let desc_rows = rendered_rows(shared);
        check!(
            desc_rows == expected_rows(shared),
            "the rendered list rows should match the order chosen with Return"
        );
        check!(
            desc_rows != asc_rows,
            "choosing name-desc should reorder the rendered list"
        );
        check!(
            saved_preferences(&pref_path)
                .and_then(|value| value.get("sort").cloned())
                .is_some_and(|sort| {
                    sort.get("field") == Some(&serde_json::json!("Name"))
                        && sort.get("direction") == Some(&serde_json::json!("Descending"))
                }),
            "committing a sort should persist the preference"
        );

        {
            let app = shared.borrow();
            let popover = app.auxiliary_popover.as_ref();
            check!(
                popover.is_none(),
                "the sort popover should be dismissed after committing"
            );
        }
        render_all(shared);
        wait_for_layout(shared);

        let sort_button = find_widget_by_name(&shared.borrow().window, "focus:action:action.sort")
            .expect("sort command button should be rendered after reset");
        sort_button.emit_by_name::<()>("clicked", &[]);
        check!(
            pump_main_loop_until(shared, 1000, |app| {
                app.state.sort_popover_open && app.auxiliary_popover.is_some()
            }),
            "clicking the sort command should reopen the sort popover"
        );
        wait_for_layout(shared);
        pump_main_loop_until(shared, 250, |_| false);
        check!(
            popover_open_mapped(shared),
            "the reopened sort popover should stay mapped until a choice is made"
        );
        check!(
            pump_main_loop_until(shared, 500, |app| focused_option(
                app,
                "focus:option:name-desc"
            )),
            "reopening the sort popover should focus the current option"
        );
        {
            let app = shared.borrow();
            let popover = app
                .auxiliary_popover
                .as_ref()
                .expect("sort popover should stay open for the Space check");
            let current = find_widget_by_name(popover, "focus:option:name-desc")
                .expect("current descending option should be rendered");
            let other = find_widget_by_name(popover, "focus:option:name-asc")
                .expect("ascending option should be rendered");
            check!(
                accessible_state_matches(&current, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 1)
                    && accessible_state_matches(
                        &other,
                        gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED,
                        0
                    ),
                "the reopened popover should mark the active descending sort"
            );
        }
        check!(
            send_popover_key(shared, gdk::Key::Down),
            "Down should be handled in the reopened sort popover"
        );
        check!(
            focused_option(&shared.borrow(), "focus:option:size-asc"),
            "Down should focus the size sort option"
        );
        check!(
            shared.borrow().state.browse.sort()
                == SortOrder {
                    field: SortField::Name,
                    direction: SortDirection::Descending,
                },
            "browsing from the reopened popover must not change the sort"
        );
        check!(
            rendered_rows(shared) == desc_rows,
            "browsing from the reopened popover must not reorder the list"
        );
        check!(
            send_popover_key(shared, gdk::Key::space),
            "Space should be handled by the sort popover"
        );
        check!(
            pump_main_loop_until(shared, 1500, |app| {
                app.state.browse.sort()
                    == SortOrder {
                        field: SortField::Size,
                        direction: SortDirection::Ascending,
                    }
            }),
            "pressing Space on a focused sort option should apply it"
        );
        check!(
            pump_main_loop_until(shared, 500, |app| {
                !app.state.sort_popover_open && app.auxiliary_popover.is_none()
            }),
            "pressing Space should close the sort popover"
        );
        wait_for_layout(shared);
        check!(
            pump_main_loop_until(shared, 500, |app| {
                find_widget_by_name(&app.window, "focus:action:action.sort")
                    .is_some_and(|button| button.has_focus())
            }),
            "committing with Space should return focus to the sort command"
        );
        check!(
            header_label(&shared.borrow().window, "list-header-name").as_deref() == Some("名称")
                && header_label(&shared.borrow().window, "list-header-size").as_deref()
                    == Some("大小 ↑"),
            "the list header should follow the size sort chosen with Space"
        );
        let size_rows = rendered_rows(shared);
        check!(
            size_rows == expected_rows(shared) && size_rows != desc_rows,
            "the rendered list rows should match the size sort chosen with Space"
        );
        check!(
            saved_preferences(&pref_path)
                .and_then(|value| value.get("sort").cloned())
                .is_some_and(|sort| {
                    sort.get("field") == Some(&serde_json::json!("Size"))
                        && sort.get("direction") == Some(&serde_json::json!("Ascending"))
                }),
            "committing with Space should persist the preference"
        );

        let saved_size = fs::read(&pref_path).ok();
        let sort_button = find_widget_by_name(&shared.borrow().window, "focus:action:action.sort")
            .expect("sort command button should be rendered for the Escape check");
        sort_button.emit_by_name::<()>("clicked", &[]);
        check!(
            pump_main_loop_until(shared, 1000, |app| {
                app.state.sort_popover_open && app.auxiliary_popover.is_some()
            }),
            "clicking the sort command should open the sort popover for the Escape check"
        );
        wait_for_layout(shared);
        pump_main_loop_until(shared, 250, |_| false);
        check!(
            pump_main_loop_until(shared, 500, |app| focused_option(
                app,
                "focus:option:size-asc"
            )),
            "the sort popover should focus the active size sort"
        );
        check!(
            send_popover_key(shared, gdk::Key::Down),
            "Down should move focus before Escape"
        );
        check!(
            focused_option(&shared.borrow(), "focus:option:size-desc"),
            "Down should focus the next option before Escape"
        );
        check!(
            shared.borrow().state.browse.sort()
                == SortOrder {
                    field: SortField::Size,
                    direction: SortDirection::Ascending,
                },
            "focus movement before Escape must not change the sort"
        );
        check!(
            send_popover_key(shared, gdk::Key::Escape),
            "Escape should be handled by the sort popover"
        );
        check!(
            pump_main_loop_until(shared, 500, |app| {
                !app.state.sort_popover_open && app.auxiliary_popover.is_none()
            }),
            "Escape should close the sort popover"
        );
        wait_for_layout(shared);
        check!(
            pump_main_loop_until(shared, 500, |app| {
                find_widget_by_name(&app.window, "focus:action:action.sort")
                    .is_some_and(|button| button.has_focus())
            }),
            "Escape should return focus to the sort command"
        );
        check!(
            shared.borrow().state.browse.sort()
                == SortOrder {
                    field: SortField::Size,
                    direction: SortDirection::Ascending,
                }
                && header_label(&shared.borrow().window, "list-header-size").as_deref()
                    == Some("大小 ↑"),
            "Escape should keep the previous sort and header"
        );
        check!(
            rendered_rows(shared) == size_rows && fs::read(&pref_path).ok() == saved_size,
            "Escape must not reorder the list or persist the browsed option"
        );

        let sort_button = find_widget_by_name(&shared.borrow().window, "focus:action:action.sort")
            .expect("sort command button should be rendered for the click check");
        sort_button.emit_by_name::<()>("clicked", &[]);
        check!(
            pump_main_loop_until(shared, 1000, |app| {
                app.state.sort_popover_open && app.auxiliary_popover.is_some()
            }),
            "clicking the sort command should open the sort popover for the click check"
        );
        wait_for_layout(shared);
        pump_main_loop_until(shared, 250, |_| false);
        check!(
            click_popover_row(shared, "focus:option:name-desc"),
            "clicking a sort option should reach its row gesture"
        );
        check!(
            pump_main_loop_until(shared, 1500, |app| {
                app.state.browse.sort()
                    == SortOrder {
                        field: SortField::Name,
                        direction: SortDirection::Descending,
                    }
            }),
            "clicking a sort option should apply it"
        );
        check!(
            pump_main_loop_until(shared, 500, |app| {
                !app.state.sort_popover_open && app.auxiliary_popover.is_none()
            }),
            "clicking a sort option should close the sort popover"
        );
        wait_for_layout(shared);
        check!(
            header_label(&shared.borrow().window, "list-header-name").as_deref() == Some("名称 ↓")
                && rendered_rows(shared) == desc_rows,
            "clicking a sort option should update the header and list order"
        );
        {
            let mut app = shared.borrow_mut();
            app.set_sort(SortOrder::default());
        }
        render_all(shared);
    }

    {
        {
            let mut app = shared.borrow_mut();
            app.navigate(
                Location::Local(LocalLocation::new(fixture.home.clone())),
                true,
            );
            app.state.show_sidebar = true;
            app.state.show_properties = false;
            drop(app);
        }
        render_all(shared);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            let home = find_widget_by_name(&app.window, "focus:action:nav.home")
                .expect("home navigation item should be rendered");
            let volume = find_widget_by_name(&app.window, "focus:action:nav.volume")
                .expect("volume navigation item should be rendered");
            check!(
                home.has_css_class("files-nav-current"),
                "home should be the current sidebar item at the home directory"
            );
            check!(
                accessible_state_matches(&home, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 1),
                "current sidebar item should expose selected=true to assistive technology"
            );
            check!(
                accessible_property_matches(
                    &home,
                    gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                    "当前位置"
                ),
                "current sidebar item should expose a current description"
            );
            check!(
                !volume.has_css_class("files-nav-current"),
                "non-current sidebar item should not carry the current class"
            );
            check!(
                accessible_state_matches(&volume, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 0),
                "non-current sidebar item should expose selected=false"
            );
            check!(
                volume.grab_focus() && volume.has_focus(),
                "focusing another sidebar item should move focus"
            );
            check!(
                home.has_css_class("files-nav-current")
                    && !volume.has_css_class("files-nav-current"),
                "focus-only movement must not move the current sidebar marker"
            );
            check!(
                accessible_state_matches(&home, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 1)
                    && accessible_state_matches(
                        &volume,
                        gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED,
                        0
                    ),
                "focus-only movement must not change accessible current state"
            );
            let trash = find_widget_by_name(&app.window, "focus:action:nav.trash")
                .expect("trash navigation item should be rendered");
            drop(app);
            trash.emit_by_name::<()>("clicked", &[]);
        }
        drain_main_loop(30);
        {
            let mut app = shared.borrow_mut();
            app.state.show_sidebar = true;
            app.state.show_properties = false;
        }
        render_all(shared);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            check!(
                app.state.mode == crate::ui::Mode::Trash,
                "activating the trash navigation item should enter trash mode"
            );
            let trash = find_widget_by_name(&app.window, "focus:action:nav.trash")
                .expect("trash navigation item should be rendered in trash mode");
            let home = find_widget_by_name(&app.window, "focus:action:nav.home")
                .expect("home navigation item should be rendered in trash mode");
            check!(
                trash.has_css_class("files-nav-current")
                    && !home.has_css_class("files-nav-current"),
                "switching location should move the current sidebar marker"
            );
            check!(
                accessible_state_matches(&trash, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 1)
                    && accessible_state_matches(&home, gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED, 0),
                "switching location should update accessible current state"
            );
        }
        {
            let mut app = shared.borrow_mut();
            app.state.mode = crate::ui::Mode::Browse;
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            app.state.bookmarks = BookmarkController::load(
                FileBookmarkStore::new(fixture.config.clone()),
                "ui-check-bookmark",
            );
            app.pin_current_location();
            app.state.show_sidebar = true;
            app.state.show_properties = false;
            drop(app);
        }
        render_all(shared);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            let bookmark = find_widget_by_name(&app.window, "bookmark-0")
                .expect("pinned bookmark should be rendered");
            check!(
                bookmark.has_css_class("files-bookmark-current")
                    && accessible_state_matches(
                        &bookmark,
                        gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED,
                        1
                    )
                    && accessible_property_matches(
                        &bookmark,
                        gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                        "当前书签"
                    ),
                "bookmark for the current directory should expose current state"
            );
        }
        {
            let mut app = shared.borrow_mut();
            app.navigate(
                Location::Local(LocalLocation::new(fixture.empty.clone())),
                true,
            );
            app.state.show_sidebar = true;
            app.state.show_properties = false;
            drop(app);
        }
        render_all(shared);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            let bookmark = find_widget_by_name(&app.window, "bookmark-0")
                .expect("pinned bookmark should be rendered outside its directory");
            check!(
                !bookmark.has_css_class("files-bookmark-current")
                    && accessible_state_matches(
                        &bookmark,
                        gtk4::ffi::GTK_ACCESSIBLE_STATE_SELECTED,
                        0
                    )
                    && accessible_property_matches(
                        &bookmark,
                        gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                        "书签位置"
                    ),
                "bookmark outside the current directory should expose a non-current state"
            );
        }
    }

    {
        let short_dir = fixture.home.join("a");
        fs::create_dir_all(&short_dir).unwrap();
        {
            let mut app = shared.borrow_mut();
            app.state.mode = crate::ui::Mode::Browse;
            app.navigate(Location::Local(LocalLocation::new(short_dir)), true);
        }
        for narrow in [false, true] {
            {
                let mut app = shared.borrow_mut();
                app.state.narrow = narrow;
                app.state.show_sidebar = false;
                app.state.show_properties = false;
                app.state.clipboard = None;
                app.close_menu();
            }
            render_all(shared);
            wait_for_layout(shared);
            let app = shared.borrow();
            let context = if narrow { "narrow" } else { "wide" };
            let crumbs =
                collect_widgets(&app.window, &|widget| widget.has_css_class("files-crumb"));
            check!(
                !crumbs.is_empty(),
                "{context} breadcrumbs should be rendered for hit-area check"
            );
            for (index, crumb) in crumbs.iter().enumerate() {
                let width = crumb.allocated_width();
                let height = crumb.allocated_height();
                println!("hit-area {context} breadcrumb-{index} {width}x{height}");
                check!(
                    width >= 48 && height >= 48,
                    "{context} breadcrumb {index} hit area should be at least 48x48, got {width}x{height}"
                );
            }
            for name in [
                "action.back",
                "action.refresh",
                "parent-dir",
                "focus:action:action.view.list",
                "focus:action:action.view.grid",
                "focus:action:action.sort",
                "focus:action:action.new_folder",
            ] {
                match find_widget_by_name(&app.window, name) {
                    Some(widget) => {
                        let width = widget.allocated_width();
                        let height = widget.allocated_height();
                        println!("hit-area {context} {name} {width}x{height}");
                        check!(
                            width >= 48 && height >= 48,
                            "{context} {name} hit area should be at least 48x48, got {width}x{height}"
                        );
                    }
                    None => check!(
                        false,
                        "{context} {name} should be rendered for hit-area check"
                    ),
                }
            }
            let controls = window_control_buttons(&app.window);
            check!(
                !controls.is_empty(),
                "{context} titlebar window controls should be rendered for hit-area check"
            );
            for (index, control) in controls.iter().enumerate() {
                let width = control.allocated_width();
                let height = control.allocated_height();
                println!("hit-area {context} titlebar-{index} {width}x{height}");
                check!(
                    width >= 48 && height >= 48,
                    "{context} titlebar control {index} hit area should be at least 48x48, got {width}x{height}"
                );
            }
        }
        {
            let mut app = shared.borrow_mut();
            app.state.narrow = false;
        }
        render_all(shared);
        wait_for_layout(shared);
    }

    {
        // Narrow layout "打开方式" availability, target isolation and the live
        // presentation fallback round trip flagged by review.
        {
            let mut app = shared.borrow_mut();
            app.state.narrow = true;
            app.state.show_sidebar = false;
            app.state.show_properties = false;
            app.state.mode = crate::ui::Mode::Browse;
            app.state.show_jobs = false;
            app.state.jobs.clear();
            app.state.clipboard = None;
            app.close_menu();
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            if let Some(file) = entry_id_by_name(&app, "月报.pdf") {
                app.select_single(file);
            }
        }
        render_all(shared);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            let single_file = entry_id_by_name(&app, "月报.pdf").expect("fixture report pdf");
            let button = find_widget_by_name(
                &app.window,
                &format!("row-open-with:{}", collection::entry_key(&single_file)),
            );
            check!(
                button.is_some(),
                "a single selected local file should offer open-with in the narrow row"
            );
            if let Some(button) = &button {
                check!(
                    button.has_css_class("files-row-action"),
                    "narrow open-with button should carry the row action class"
                );
                check!(
                    button.has_css_class("files-visual-button")
                        && button.has_css_class("files-surface-button"),
                    "narrow open-with button should use the shared button classes"
                );
                check!(
                    accessible_property_matches(
                        button,
                        gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL,
                        "打开方式"
                    ),
                    "narrow open-with button should expose its label to accessibility"
                );
            }
            let open_buttons = collect_widgets(&app.window, &|widget| {
                widget.widget_name().starts_with("row-open-with:")
            });
            check!(
                open_buttons.len() == 1,
                "narrow layout should render exactly one open-with button for a single selection, got {}",
                open_buttons.len()
            );
        }
        {
            let app = shared.borrow();
            let single_file = entry_id_by_name(&app, "月报.pdf").expect("fixture report pdf");
            let row = find_widget_by_name(
                &app.window,
                &format!("row:{}", collection::entry_key(&single_file)),
            )
            .expect("narrow row");
            let button = find_widget_by_name(
                &row,
                &format!("row-open-with:{}", collection::entry_key(&single_file)),
            )
            .expect("narrow open-with button");
            let refresh =
                find_widget_by_name(&app.window, "action.refresh").expect("refresh action");
            let rect = button
                .compute_bounds(&row)
                .expect("open-with button bounds inside its row");
            let center_x = rect.x() as f64 + rect.width() as f64 / 2.0;
            let center_y = rect.y() as f64 + rect.height() as f64 / 2.0;
            let button_below_name = rect.y() > 0.0;
            check!(
                button_below_name,
                "narrow open-with button should sit below the row name for the geometry check"
            );
            check!(
                collection::point_in_widget(&row, &button, center_x, center_y),
                "row click guard should treat the open-with button center as inside the action button"
            );
            check!(
                !collection::point_in_widget(&row, &button, center_x, 1.0),
                "row click guard should treat a click on the row name area as a row click"
            );
            drop(app);
            button.grab_focus();
            drain_main_loop(4);
            check!(
                collection::focus_is_row_action(shared),
                "focus on the row action button should be recognized by the keyboard guard"
            );
            refresh.grab_focus();
            drain_main_loop(4);
            check!(
                !collection::focus_is_row_action(shared),
                "focus on a toolbar action should not trigger the row action guard"
            );
        }
        // The open-with action is only rendered for a single selected local
        // file, old rows must be released on re-render, and pointer and
        // keyboard paths must each act on that exact file without changing
        // the selection.
        {
            let (report, other) = {
                let app = shared.borrow();
                (
                    entry_id_by_name(&app, "月报.pdf").expect("fixture report pdf"),
                    entry_id_by_name(&app, "月报摘要.txt").expect("fixture report summary"),
                )
            };
            let report_key = collection::entry_key(&report);
            let other_key = collection::entry_key(&other);
            let report_path = {
                let app = shared.borrow();
                app.state
                    .browse
                    .entries()
                    .iter()
                    .find(|entry| entry.id == report)
                    .map(|entry| entry.path.clone())
                    .expect("report entry path")
            };

            {
                let mut app = shared.borrow_mut();
                app.toggle_select(other.clone());
            }
            render_all(shared);
            wait_for_layout(shared);
            drain_main_loop(4);
            {
                let app = shared.borrow();
                let open_buttons = collect_widgets(&app.window, &|widget| {
                    widget.widget_name().starts_with("row-open-with:")
                });
                check!(
                    open_buttons.is_empty(),
                    "a multi-selection narrow list must not offer open-with, found {} buttons",
                    open_buttons.len()
                );
                let other_row = find_widget_by_name(&app.window, &format!("row:{other_key}"))
                    .expect("other narrow row");
                check!(
                    find_widget_by_name(&other_row, &format!("row-open-with:{other_key}"))
                        .is_none(),
                    "an unselected narrow row must not offer open-with"
                );
            }

            {
                let mut app = shared.borrow_mut();
                app.select_single(report.clone());
                app.state.prompt = None;
                app.state.message = None;
            }
            render_all(shared);
            wait_for_layout(shared);
            drain_main_loop(4);

            // Re-rendering must drop the previous row and its action button;
            // a strong reference from a controller closure keeps them alive
            // on every redraw.
            {
                let (weak_row, weak_button) = {
                    let app = shared.borrow();
                    let row = find_widget_by_name(&app.window, &format!("row:{report_key}"))
                        .expect("report narrow row before release check");
                    let button = find_widget_by_name(&row, &format!("row-open-with:{report_key}"))
                        .expect("open-with button before release check");
                    (row.downgrade(), button.downgrade())
                };
                render_all(shared);
                wait_for_layout(shared);
                drain_main_loop(12);
                check!(
                    weak_row.upgrade().is_none(),
                    "re-rendering must release the previous narrow row widget"
                );
                check!(
                    weak_button.upgrade().is_none(),
                    "re-rendering must release the previous narrow row action button"
                );
            }

            let report_selected_alone = |shared: &SharedApp| {
                let app = shared.borrow();
                let selection = app.state.browse.selection();
                selection.len() == 1
                    && selection.contains(&report)
                    && selection.focus() == Some(&report)
            };

            // Pointer path: a press on the row over the action button is
            // ignored by the row click handler, while a press on the row
            // name still selects that row. Activating the button opens the
            // chooser (or reports missing handlers) for the selected file.
            {
                let (row, button, root, row_gesture, blank_gesture) = {
                    let app = shared.borrow();
                    let row = find_widget_by_name(&app.window, &format!("row:{report_key}"))
                        .expect("report narrow row for pointer check");
                    let button = find_widget_by_name(&row, &format!("row-open-with:{report_key}"))
                        .expect("open-with button for pointer check");
                    let root = find_widget_by_name(&app.window, "collection-view")
                        .expect("collection view for pointer check");
                    let row_gesture =
                        find_gesture_click(&row, 1).expect("row primary click gesture");
                    let blank_gesture = find_gesture_click(&root, 0).expect("blank click gesture");
                    (row, button, root, row_gesture, blank_gesture)
                };
                button.grab_focus();
                drain_main_loop(4);
                check!(
                    focused_widget_name(&shared.borrow().window).as_deref()
                        == Some(format!("row-open-with:{report_key}").as_str()),
                    "the narrow open-with button should take keyboard focus"
                );
                let row_rect = button
                    .compute_bounds(&row)
                    .expect("open-with button bounds inside its row");
                let row_x = row_rect.x() as f64 + row_rect.width() as f64 / 2.0;
                let row_y = row_rect.y() as f64 + row_rect.height() as f64 / 2.0;
                row_gesture.emit_by_name::<()>("pressed", &[&1i32, &row_x, &row_y]);
                drain_main_loop(10);
                check!(
                    report_selected_alone(shared),
                    "a row press on the open-with button must not change the selection"
                );
                check!(
                    focused_widget_name(&shared.borrow().window).as_deref()
                        == Some(format!("row-open-with:{report_key}").as_str()),
                    "a row press on the open-with button must leave focus on the button"
                );
                let root_rect = button
                    .compute_bounds(&root)
                    .expect("open-with button bounds inside the collection");
                blank_gesture.emit_by_name::<()>(
                    "pressed",
                    &[
                        &1i32,
                        &(root_rect.x() as f64 + root_rect.width() as f64 / 2.0),
                        &(root_rect.y() as f64 + root_rect.height() as f64 / 2.0),
                    ],
                );
                drain_main_loop(10);
                check!(
                    report_selected_alone(shared),
                    "a blank-area press over the row action must not clear the selection"
                );
                drop((row, button, root, row_gesture, blank_gesture));

                let (other_row, other_gesture) = {
                    let app = shared.borrow();
                    let row = find_widget_by_name(&app.window, &format!("row:{other_key}"))
                        .expect("other row for row click check");
                    let gesture =
                        find_gesture_click(&row, 1).expect("other row primary click gesture");
                    (row, gesture)
                };
                other_gesture.emit_by_name::<()>("pressed", &[&1i32, &8.0f64, &8.0f64]);
                drain_main_loop(12);
                wait_for_layout(shared);
                {
                    let app = shared.borrow();
                    let selection = app.state.browse.selection();
                    check!(
                        selection.len() == 1
                            && selection.contains(&other)
                            && selection.focus() == Some(&other),
                        "a row press on the row name must still select that row"
                    );
                }
                drop((other_row, other_gesture));
            }

            {
                let mut app = shared.borrow_mut();
                app.select_single(report.clone());
                app.state.prompt = None;
                app.state.message = None;
            }
            render_all(shared);
            wait_for_layout(shared);
            drain_main_loop(4);
            let pointer_button = {
                let app = shared.borrow();
                let row = find_widget_by_name(&app.window, &format!("row:{report_key}"))
                    .expect("report row after pointer selection");
                find_widget_by_name(&row, &format!("row-open-with:{report_key}"))
                    .expect("open-with button after pointer selection")
            };
            pointer_button.emit_by_name::<()>("clicked", &[]);
            check!(
                pump_main_loop_until(shared, 1500, |app| {
                    matches!(
                        &app.state.prompt,
                        Some(PromptState::OpenWith { path }) if path == &report_path
                    ) || app
                        .state
                        .message
                        .as_ref()
                        .is_some_and(|message| message.title == "没有可用的打开方式")
                }),
                "activating the narrow open-with button should open the chooser or explain missing apps for the selected file"
            );
            check!(
                report_selected_alone(shared),
                "activating open-with must not change the single-file selection"
            );
            {
                let mut app = shared.borrow_mut();
                app.state.prompt = None;
                app.state.message = None;
            }
            drop(pointer_button);

            // Keyboard path: the collection capture controller must let
            // Space/Return reach a focused row action, and the activation
            // must land on the same file without touching the selection.
            render_all(shared);
            wait_for_layout(shared);
            drain_main_loop(4);
            let (key_button, key_controller) = {
                let app = shared.borrow();
                let row = find_widget_by_name(&app.window, &format!("row:{report_key}"))
                    .expect("report row for keyboard activation");
                let button = find_widget_by_name(&row, &format!("row-open-with:{report_key}"))
                    .expect("open-with button for keyboard activation");
                let root = find_widget_by_name(&app.window, "collection-view")
                    .expect("collection view for keyboard activation");
                let controller = find_key_controller(&root).expect("collection key controller");
                (button, controller)
            };
            key_button.grab_focus();
            drain_main_loop(4);
            let space = gdk::Key::space.into_glib();
            let enter = gdk::Key::Return.into_glib();
            let space_handled: bool = key_controller
                .emit_by_name("key-pressed", &[&space, &0u32, &gdk::ModifierType::empty()]);
            check!(
                !space_handled,
                "space on a focused row action must pass through the collection key guard"
            );
            let enter_handled: bool = key_controller
                .emit_by_name("key-pressed", &[&enter, &0u32, &gdk::ModifierType::empty()]);
            check!(
                !enter_handled,
                "return on a focused row action must pass through the collection key guard"
            );
            key_button.emit_by_name::<()>("clicked", &[]);
            check!(
                pump_main_loop_until(shared, 1500, |app| {
                    matches!(
                        &app.state.prompt,
                        Some(PromptState::OpenWith { path }) if path == &report_path
                    ) || app
                        .state
                        .message
                        .as_ref()
                        .is_some_and(|message| message.title == "没有可用的打开方式")
                }),
                "keyboard activation of the narrow open-with button should target the selected file or explain missing apps"
            );
            check!(
                report_selected_alone(shared),
                "keyboard activation of open-with must not change the single-file selection"
            );
            {
                let mut app = shared.borrow_mut();
                app.state.prompt = None;
                app.state.message = None;
            }
            drop(key_button);
            drop(key_controller);

            render_all(shared);
            wait_for_layout(shared);
            drain_main_loop(4);
            let (refresh, key_controller) = {
                let app = shared.borrow();
                let refresh = find_widget_by_name(&app.window, "action.refresh")
                    .expect("refresh action for key guard check");
                let root = find_widget_by_name(&app.window, "collection-view")
                    .expect("collection view for key guard check");
                let controller = find_key_controller(&root).expect("collection key controller");
                (refresh, controller)
            };
            refresh.grab_focus();
            drain_main_loop(4);
            check!(
                !collection::focus_is_row_action(shared),
                "focus on the toolbar refresh action should not be treated as a row action"
            );
            let space_handled: bool = key_controller
                .emit_by_name("key-pressed", &[&space, &0u32, &gdk::ModifierType::empty()]);
            check!(
                space_handled,
                "space outside a row action should stay in the collection keyboard contract"
            );
            drain_main_loop(12);
            wait_for_layout(shared);
            {
                let mut app = shared.borrow_mut();
                app.select_single(report.clone());
            }
            render_all(shared);
            wait_for_layout(shared);
        }
        {
            let mut app = shared.borrow_mut();
            let target = entry_id_by_name(&app, "月报.pdf").expect("fixture report pdf");
            let path = app
                .state
                .browse
                .entries()
                .iter()
                .find(|entry| entry.id == target)
                .map(|entry| entry.path.clone())
                .expect("target entry path");
            app.state.prompt = None;
            app.state.message = None;
            app.open_with_apps_for_entry_id(&target);
            let opened_correct_target = matches!(
                &app.state.prompt,
                Some(PromptState::OpenWith { path: open }) if open == &path
            );
            let explained_missing_apps = app
                .state
                .message
                .as_ref()
                .is_some_and(|message| message.title == "没有可用的打开方式");
            check!(
                opened_correct_target || explained_missing_apps,
                "open-with on the exact single selection should target that file or explain missing apps"
            );
            app.state.prompt = None;
            app.state.message = None;
            if let Some(other) = entry_id_by_name(&app, "月报摘要.txt") {
                app.toggle_select(other);
            }
            app.open_with_apps_for_entry_id(&target);
            check!(
                app.state.prompt.is_none() && app.state.message.is_none(),
                "open-with must not act when the target is no longer the only selection"
            );
            if let Some(other) = entry_id_by_name(&app, "月报摘要.txt") {
                app.toggle_select(other);
            }
            app.select_single(target);
        }
        render_all(shared);
        wait_for_layout(shared);
        let job_dir = fixture.root.join("presentation-job-target");
        fs::create_dir_all(&job_dir).unwrap();
        let job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![fixture.job_src.join("report.txt")],
                target_dir: job_dir.clone(),
            },
            &RealJobFs,
        );
        check!(
            job.phase == JobPhase::Running,
            "the presentation round trip fixture should preflight into a running job"
        );
        let (job_sender, job_receiver) = std::sync::mpsc::channel();
        let job_cancel = CancelToken::new();
        let job_cancel_identity = job_cancel.identity();
        {
            let mut app = shared.borrow_mut();
            app.state.narrow = false;
            app.state.show_sidebar = false;
            app.state.show_properties = false;
            app.state.mode = crate::ui::Mode::Browse;
            app.navigate(
                Location::Local(LocalLocation::new(fixture.workspace.clone())),
                true,
            );
            if let Some(file) = entry_id_by_name(&app, "月报.pdf") {
                app.select_single(file);
            }
            if let Some(file) = entry_id_by_name(&app, "月报.pdf") {
                app.open_item_menu(file, false);
            }
            app.state.jobs.push(job.clone());
            app.state.next_job_id = 2;
            app.state.show_jobs = true;
            app.state.active_jobs.push(ActiveJobRun {
                job_index: 0,
                cancel: job_cancel.clone(),
                receiver: job_receiver,
            });
            drop(app);
        }
        // The in-flight state must arrive through the live worker channel:
        // a presentation change has to preserve that receiver, not just a
        // hand-written `JobPhase::Running` snapshot in the job table.
        let mut progress = job.clone();
        for item in &mut progress.items {
            item.state = ItemState::InProgress {
                done: 1,
                total: Some(3),
            };
        }
        job_sender
            .send(progress.clone())
            .expect("presentation fixture job receiver should be live");
        {
            let mut app = shared.borrow_mut();
            check!(
                app.poll_active_jobs(),
                "the first worker progress snapshot should update the job table"
            );
        }
        render_all(shared);
        wait_for_layout(shared);
        let baseline = PresentationSnapshot::capture(shared);
        check!(
            baseline.menu.is_some(),
            "the presentation round trip should start with an open item menu"
        );
        check!(
            baseline.jobs.len() == 1 && baseline.jobs[0].phase == JobPhase::Running,
            "the presentation round trip should start with an in-flight job"
        );
        check!(
            baseline.active_jobs.len() == 1
                && baseline.active_jobs[0].job_index == 0
                && !baseline.active_jobs[0].cancelled
                && baseline.active_jobs[0].cancel_identity == job_cancel_identity,
            "the presentation round trip should start with the live worker registered and uncancelled"
        );
        check!(
            baseline.focused_widget.as_deref() == Some("menu-item-open"),
            "the open item menu should own focus before the presentation round trip"
        );
        check!(
            baseline.selection.len() == 1,
            "the presentation round trip should start with one selected file"
        );
        let baseline_revision = shared.borrow().presentation_revision;
        let available = PresentationPreferences {
            titlebar: SurfaceCapabilities::available(),
            popup: SurfaceCapabilities::available(),
            shadow: Capability::Available,
            outer_rounding: Capability::Available,
            ..PresentationPreferences::default()
        };
        let titlebar_blur_unavailable = PresentationPreferences {
            titlebar: SurfaceCapabilities {
                blur: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..available
        };
        let popup_blur_unavailable = PresentationPreferences {
            popup: SurfaceCapabilities {
                blur: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..available
        };
        let titlebar_contrast_unavailable = PresentationPreferences {
            titlebar: SurfaceCapabilities {
                material_contrast: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..available
        };
        let popup_contrast_unavailable = PresentationPreferences {
            popup: SurfaceCapabilities {
                material_contrast: Capability::Unavailable,
                ..SurfaceCapabilities::available()
            },
            ..available
        };
        let titlebar_blur_unknown = PresentationPreferences {
            titlebar: SurfaceCapabilities {
                blur: Capability::Unknown,
                ..SurfaceCapabilities::available()
            },
            ..available
        };
        let popup_blur_unknown = PresentationPreferences {
            popup: SurfaceCapabilities {
                blur: Capability::Unknown,
                ..SurfaceCapabilities::available()
            },
            ..available
        };
        let cycles = [
            (
                "all capabilities available",
                available,
                [false, false, false, false, false, false, true, true],
            ),
            (
                "all capabilities unknown",
                PresentationPreferences::default(),
                [false, false, false, false, false, false, false, false],
            ),
            (
                "dark with unknown capabilities",
                PresentationPreferences {
                    theme: ThemePreference::Dark,
                    ..PresentationPreferences::default()
                },
                [true, false, false, false, false, false, false, false],
            ),
            (
                "dark plus high contrast",
                PresentationPreferences {
                    theme: ThemePreference::Dark,
                    high_contrast: true,
                    ..available
                },
                [false, true, true, true, true, false, false, false],
            ),
            (
                "reduced transparency",
                PresentationPreferences {
                    reduced_transparency: true,
                    ..available
                },
                [false, false, true, true, true, false, false, false],
            ),
            (
                "no compositing",
                PresentationPreferences {
                    no_compositing: true,
                    ..available
                },
                [false, false, true, true, true, false, false, false],
            ),
            (
                "only titlebar blur unavailable",
                titlebar_blur_unavailable,
                [false, false, true, false, false, false, false, true],
            ),
            (
                "only popup blur unavailable",
                popup_blur_unavailable,
                [false, false, false, true, false, false, true, false],
            ),
            (
                "only titlebar material contrast unavailable",
                titlebar_contrast_unavailable,
                [false, false, true, false, false, false, false, true],
            ),
            (
                "only popup material contrast unavailable",
                popup_contrast_unavailable,
                [false, false, false, true, false, false, true, false],
            ),
            (
                "only blur unavailable",
                PresentationPreferences {
                    titlebar: SurfaceCapabilities {
                        blur: Capability::Unavailable,
                        ..SurfaceCapabilities::available()
                    },
                    popup: SurfaceCapabilities {
                        blur: Capability::Unavailable,
                        ..SurfaceCapabilities::available()
                    },
                    ..available
                },
                [false, false, true, true, false, false, false, false],
            ),
            (
                "only shadow unavailable",
                PresentationPreferences {
                    shadow: Capability::Unavailable,
                    ..available
                },
                [false, false, false, false, true, false, true, true],
            ),
            (
                "only outer rounding unavailable",
                PresentationPreferences {
                    outer_rounding: Capability::Unavailable,
                    ..available
                },
                [false, false, false, false, false, true, true, true],
            ),
            (
                "only material contrast unavailable",
                PresentationPreferences {
                    titlebar: SurfaceCapabilities {
                        material_contrast: Capability::Unavailable,
                        ..SurfaceCapabilities::available()
                    },
                    popup: SurfaceCapabilities {
                        material_contrast: Capability::Unavailable,
                        ..SurfaceCapabilities::available()
                    },
                    ..available
                },
                [false, false, true, true, false, false, false, false],
            ),
            (
                "titlebar blur unknown",
                titlebar_blur_unknown,
                [false, false, false, false, false, false, false, true],
            ),
            (
                "popup blur unknown",
                popup_blur_unknown,
                [false, false, false, false, false, false, true, false],
            ),
        ];
        for (
            name,
            presentation,
            [dark, hc, titlebar_opaque, popup_opaque, no_shadow, square, titlebar_material, popup_material],
        ) in cycles
        {
            {
                let mut app = shared.borrow_mut();
                app.set_presentation(presentation);
            }
            drain_main_loop(6);
            wait_for_layout(shared);
            {
                let app = shared.borrow();
                let resolved = presentation.resolve();
                check!(
                    app.window.has_css_class("files-theme-dark") == dark
                        && app.window.has_css_class("files-theme-hc") == hc
                        && app.window.has_css_class("files-opaque") == titlebar_opaque
                        && app.window.has_css_class("files-no-shadow") == no_shadow
                        && app.window.has_css_class("files-square-frame") == square
                        && app.window.has_css_class("files-material") == titlebar_material,
                    "{name}: window presentation classes must match the resolved preference"
                );
                check!(
                    resolved.titlebar_opaque == titlebar_opaque
                        && resolved.popup_opaque == popup_opaque
                        && resolved.no_shadow == no_shadow
                        && resolved.outer_square == square
                        && resolved.titlebar_material == titlebar_material
                        && resolved.popup_material == popup_material,
                    "{name}: resolved presentation must match the expected capability decision"
                );
                let root = &app.ui.root;
                check!(
                    root.has_css_class("files-opaque") == resolved.titlebar_opaque
                        && root.has_css_class("files-no-shadow") == resolved.no_shadow
                        && root.has_css_class("files-square-frame") == resolved.outer_square
                        && root.has_css_class("files-material") == resolved.titlebar_material,
                    "{name}: inner root must follow the resolved presentation fallbacks"
                );
                if let Some(popover) = &app.context_popover {
                    check!(
                        popover.has_css_class("files-theme-dark") == dark
                            && popover.has_css_class("files-theme-hc") == hc
                            && popover.has_css_class("files-opaque") == popup_opaque
                            && popover.has_css_class("files-no-shadow") == no_shadow
                            && popover.has_css_class("files-square-frame") == square
                            && popover.has_css_class("files-material") == popup_material,
                        "{name}: popup presentation classes must follow the popup surface decision"
                    );
                } else {
                    check!(
                        false,
                        "{name}: the open item menu popover must remain present"
                    );
                }
                check!(
                    app.presentation_revision > baseline_revision,
                    "{name}: presentation revision should advance"
                );
                for view in app
                    .bar_views
                    .iter()
                    .chain(app.body_views.iter())
                    .chain(app.dialog_views.iter())
                {
                    check!(
                        view.model_revision() == app.presentation_revision,
                        "{name}: bound SDK controls should follow the presentation revision"
                    );
                }
                let switch_root = app
                    .bar_views
                    .iter()
                    .find_map(|view| match view.model() {
                        sdk::ControlModel::Switch(_) => Some(view.widget().clone()),
                        _ => None,
                    })
                    .expect("hidden files switch should be bound");
                check!(
                    switch_root.has_css_class("luwe-dark") == (resolved.theme == sdk::Theme::Dark)
                        && switch_root.has_css_class("luwe-hc")
                            == (resolved.theme == sdk::Theme::HighContrast)
                        && switch_root.has_css_class("luwe-light")
                            == (resolved.theme == sdk::Theme::Light),
                    "{name}: bound switch root should carry the shared theme class"
                );
                if let Some(selected_row) = find_widget_by_name(
                    &app.window,
                    &format!(
                        "row:{}",
                        collection::entry_key(
                            baseline
                                .selection
                                .focus()
                                .expect("baseline selected entry should keep focus")
                        )
                    ),
                ) {
                    check!(
                        selected_row.has_css_class("files-row-selected"),
                        "{name}: selected row must keep its selected background class"
                    );
                    check!(
                        !selected_row.has_css_class("files-row-focused"),
                        "{name}: a selected row must not show the focus outline while the menu owns focus"
                    );
                }
            }
            let after = PresentationSnapshot::capture(shared);
            check!(
                after == baseline,
                "{name}: presentation change must preserve selection, focus, menu and the in-flight job"
            );
        }
        {
            let mut app = shared.borrow_mut();
            app.set_presentation(PresentationPreferences::default());
        }
        drain_main_loop(6);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            check!(
                !app.window.has_css_class("files-theme-hc")
                    && !app.window.has_css_class("files-theme-dark")
                    && !app.window.has_css_class("files-opaque")
                    && !app.window.has_css_class("files-no-shadow")
                    && !app.window.has_css_class("files-square-frame")
                    && !app.window.has_css_class("files-material"),
                "returning to the neutral presentation should remove every fallback class"
            );
            let switch_root = app
                .bar_views
                .iter()
                .find_map(|view| match view.model() {
                    sdk::ControlModel::Switch(_) => Some(view.widget().clone()),
                    _ => None,
                })
                .expect("hidden files switch should be bound");
            check!(
                switch_root.has_css_class("luwe-light"),
                "returning to the neutral presentation should restore the shared light class"
            );
        }
        let restored = PresentationSnapshot::capture(shared);
        check!(
            restored == baseline,
            "returning to the neutral presentation must restore selection, focus, menu and the in-flight job in place"
        );
        // A snapshot alone could be preserved while the worker channel is
        // detached. Send through the receiver retained before the round trip
        // and require the same registered run to deliver it.
        let mut second_progress = job.clone();
        for item in &mut second_progress.items {
            item.state = ItemState::InProgress {
                done: 2,
                total: Some(3),
            };
        }
        job_sender
            .send(second_progress.clone())
            .expect("presentation round trip should keep the worker channel open");
        {
            let mut app = shared.borrow_mut();
            check!(
                app.poll_active_jobs(),
                "progress sent after the presentation round trip should reach the job table"
            );
            check!(
                app.state
                    .jobs
                    .first()
                    .and_then(|job| job.items.first())
                    .map(|item| &item.state)
                    == second_progress.items.first().map(|item| &item.state),
                "progress sent after the presentation round trip should update the same job slot"
            );
            check!(
                app.state.active_jobs.contains_job(0),
                "the presentation round trip must keep the live worker registered"
            );
            check!(
                !job_cancel.is_cancelled(),
                "the presentation round trip must not cancel the live worker"
            );
        }
        {
            let mut app = shared.borrow_mut();
            app.close_menu();
        }
        render_all(shared);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            check!(
                app.state.jobs.len() == 1 && app.state.jobs[0].phase == JobPhase::Running,
                "closing the menu after the presentation round trip must not drop the in-flight job"
            );
        }
        {
            let mut finished = second_progress;
            finished.phase = JobPhase::Finished;
            for item in &mut finished.items {
                item.state = ItemState::Committed {
                    target: job_dir.join("report.txt"),
                };
            }
            job_sender
                .send(finished)
                .expect("presentation fixture worker should accept the final snapshot");
        }
        drop(job_sender);
        let drained = {
            let mut app = shared.borrow_mut();
            wait_for_active_job(&mut app)
        };
        check!(
            drained
                && shared
                    .borrow()
                    .state
                    .jobs
                    .first()
                    .is_some_and(|job| job.phase == JobPhase::Finished),
            "the live worker registered before the presentation round trip should reach completion"
        );
        {
            let focused = pump_main_loop_until(shared, 2000, |app| {
                if focused_widget_name(&app.window).as_deref() == Some("focus:action:action.hidden")
                {
                    return true;
                }
                if let Some(switch) = find_widget_by_name(&app.window, "focus:action:action.hidden")
                {
                    switch.grab_focus();
                }
                false
            });
            check!(
                focused,
                "bound switch should take focus before the live theme update, focus was {:?}",
                focused_widget_name(&shared.borrow().window)
            );
        }
        {
            let mut app = shared.borrow_mut();
            app.set_presentation(PresentationPreferences {
                theme: ThemePreference::Dark,
                ..PresentationPreferences::default()
            });
        }
        drain_main_loop(6);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            let switch_root = app
                .bar_views
                .iter()
                .find_map(|view| match view.model() {
                    sdk::ControlModel::Switch(_) => Some(view.widget().clone()),
                    _ => None,
                })
                .expect("hidden files switch should be bound");
            check!(
                switch_root.has_css_class("luwe-dark"),
                "bound switch root should follow the live dark theme"
            );
            check!(
                focused_widget_name(&app.window).as_deref() == Some("focus:action:action.hidden"),
                "focus must return to the bound switch after the live theme update"
            );
            for view in app
                .bar_views
                .iter()
                .chain(app.body_views.iter())
                .chain(app.dialog_views.iter())
            {
                check!(
                    view.model_revision() == app.presentation_revision,
                    "live theme update should advance every bound SDK control"
                );
            }
        }
        {
            let mut app = shared.borrow_mut();
            app.set_presentation(PresentationPreferences::default());
        }
        drain_main_loop(6);
        wait_for_layout(shared);
        {
            let app = shared.borrow();
            check!(
                !app.window.has_css_class("files-theme-hc")
                    && !app.window.has_css_class("files-theme-dark")
                    && !app.window.has_css_class("files-opaque")
                    && !app.window.has_css_class("files-no-shadow")
                    && !app.window.has_css_class("files-square-frame")
                    && !app.window.has_css_class("files-material"),
                "returning to the neutral presentation should remove every fallback class"
            );
            let switch_root = app
                .bar_views
                .iter()
                .find_map(|view| match view.model() {
                    sdk::ControlModel::Switch(_) => Some(view.widget().clone()),
                    _ => None,
                })
                .expect("hidden files switch should be bound");
            check!(
                switch_root.has_css_class("luwe-light"),
                "returning to the neutral presentation should restore the shared light class"
            );
            check!(
                focused_widget_name(&app.window).as_deref() == Some("focus:action:action.hidden"),
                "focus must stay on the bound switch after returning to the neutral theme"
            );
        }
        {
            // Same-surface capability transitions: true -> false -> unknown
            // -> true, plus all-true to all-unknown retention.
            let mut state = MaterialState {
                selected: true,
                present: true,
                contrast_verified: true,
            };
            for surface in [MaterialSurface::Titlebar, MaterialSurface::Popup] {
                check!(
                    available.resolve_material(surface, state),
                    "available blur and contrast should present selected material"
                );
                let mut unavailable = available;
                let mut unknown = available;
                match surface {
                    MaterialSurface::Titlebar => {
                        unavailable.titlebar.blur = Capability::Unavailable;
                        unknown.titlebar.blur = Capability::Unknown;
                    }
                    MaterialSurface::Popup => {
                        unavailable.popup.blur = Capability::Unavailable;
                        unknown.popup.blur = Capability::Unknown;
                    }
                }
                check!(
                    !unavailable.resolve_material(surface, state),
                    "unavailable blur must fall back to a solid surface"
                );
                state.present = false;
                check!(
                    !unknown.resolve_material(surface, state),
                    "unavailable to unknown must keep the surface solid"
                );
                check!(
                    available.resolve_material(surface, state),
                    "available blur and contrast must restore selected material"
                );
            }
            let unknown_all = PresentationPreferences::default();
            check!(
                unknown_all.resolve_material(
                    MaterialSurface::Titlebar,
                    MaterialState {
                        selected: true,
                        present: true,
                        contrast_verified: true,
                    }
                ),
                "all-true to all-unknown must retain already-present material while contrast still applies"
            );
            check!(
                !unknown_all.resolve_material(
                    MaterialSurface::Titlebar,
                    MaterialState {
                        selected: true,
                        present: true,
                        contrast_verified: false,
                    }
                ),
                "all-true to all-unknown must fall back when contrast cannot be confirmed"
            );
            check!(
                !unknown_all.resolve_material(MaterialSurface::Popup, MaterialState::default()),
                "all-true to all-unknown must keep an originally solid surface solid"
            );
            check!(
                !available.resolve_material(MaterialSurface::Popup, MaterialState::default()),
                "withdrawn inputs must not enable material when none was selected"
            );
            let mut high_contrast_and_reduced = available;
            high_contrast_and_reduced.theme = ThemePreference::Dark;
            high_contrast_and_reduced.high_contrast = true;
            high_contrast_and_reduced.reduced_transparency = true;
            let both = high_contrast_and_reduced.resolve();
            check!(
                both.titlebar_opaque && both.popup_opaque && both.no_shadow,
                "dark high contrast plus reduced transparency must force solids without shadows"
            );
            let mut reduced_only = high_contrast_and_reduced;
            reduced_only.high_contrast = false;
            let reduced_only = reduced_only.resolve();
            check!(
                reduced_only.titlebar_opaque
                    && reduced_only.popup_opaque
                    && reduced_only.no_shadow
                    && !reduced_only.titlebar_material
                    && !reduced_only.popup_material,
                "withdrawing high contrast while reduced transparency remains must keep the forced solid surface"
            );
            let mut square_then_unknown = available;
            square_then_unknown.outer_rounding = Capability::Unavailable;
            let square_then_unknown = square_then_unknown.resolve();
            check!(
                square_then_unknown.outer_square
                    && !square_then_unknown.titlebar_opaque
                    && square_then_unknown.titlebar_material,
                "outer rounding unavailable must only force the square outer frame"
            );
            let mut rounded_unknown = available;
            rounded_unknown.outer_rounding = Capability::Unknown;
            let rounded_unknown = rounded_unknown.resolve();
            check!(
                !rounded_unknown.outer_square
                    && !rounded_unknown.titlebar_opaque
                    && rounded_unknown.titlebar_material,
                "unavailable to unknown outer rounding must only withdraw the square restriction"
            );
            let mut blur_unknown = available;
            blur_unknown.titlebar.blur = Capability::Unknown;
            let blur_unknown = blur_unknown.resolve();
            check!(
                !blur_unknown.titlebar_opaque && !blur_unknown.titlebar_material,
                "unavailable to unknown blur must keep the surface solid without claiming material"
            );
        }
        {
            let mut app = shared.borrow_mut();
            app.state.jobs.clear();
            app.state.show_jobs = false;
            app.state.message = None;
            app.state.prompt = None;
        }
        let _ = fs::remove_dir_all(fixture.root.join("presentation-job-target"));
        render_all(shared);
        wait_for_layout(shared);
    }

    // Fig 28: while the item menu owns keyboard focus, the selected row
    // keeps its selected background and check marker without a focus
    // outline; moving focus out and back changes only keyboard focus.
    {
        let report = {
            let app = shared.borrow();
            entry_id_by_name(&app, "月报.pdf").expect("fixture report pdf")
        };
        let report_key = collection::entry_key(&report);
        {
            let mut app = shared.borrow_mut();
            app.state.narrow = false;
            app.state.show_sidebar = false;
            app.state.show_properties = false;
            app.state.mode = crate::ui::Mode::Browse;
            app.state.jobs.clear();
            app.state.show_jobs = false;
            app.select_single(report.clone());
            app.open_item_menu(report.clone(), true);
        }
        render_all(shared);
        wait_for_layout(shared);
        drain_main_loop(8);

        let wide_state = |shared: &SharedApp| -> (bool, bool, Option<String>) {
            let app = shared.borrow();
            match find_widget_by_name(&app.window, &format!("row:{report_key}")) {
                Some(row) => (
                    row.has_css_class("files-row-selected"),
                    row.has_css_class("files-row-focused"),
                    row_marker_text(&row),
                ),
                None => (false, false, None),
            }
        };
        let report_selected_alone = |shared: &SharedApp| {
            let app = shared.borrow();
            let selection = app.state.browse.selection();
            selection.len() == 1
                && selection.contains(&report)
                && selection.focus() == Some(&report)
        };
        let focus_refresh = |shared: &SharedApp| {
            let refresh = {
                let app = shared.borrow();
                find_widget_by_name(&app.window, "action.refresh")
                    .expect("refresh action for fig 28 check")
            };
            refresh.grab_focus();
        };
        let focus_first_menu_item = |shared: &SharedApp| {
            let item = {
                let app = shared.borrow();
                find_widget_by_name(&app.window, "menu-item-open")
                    .expect("first menu item for fig 28 check")
            };
            item.grab_focus();
        };

        check!(
            shared.borrow().state.context_menu.is_some(),
            "fig 28 check should start with an open item menu"
        );
        check!(
            focused_widget_name(&shared.borrow().window).as_deref() == Some("menu-item-open"),
            "fig 28: the first menu item should own keyboard focus"
        );
        let (selected, focused, marker) = wide_state(shared);
        check!(
            selected,
            "fig 28: the selected row must keep its selected background while the menu owns focus"
        );
        check!(
            !focused,
            "fig 28: the selected row must not show a focus outline while the menu owns focus"
        );
        check!(
            marker.as_deref() == Some("✓"),
            "fig 28: the selected row must keep its check marker while the menu owns focus"
        );
        check!(
            report_selected_alone(shared),
            "fig 28: opening the menu must not change the selection or focused item"
        );

        focus_refresh(shared);
        drain_main_loop(6);
        check!(
            focused_widget_name(&shared.borrow().window).as_deref() == Some("action.refresh"),
            "fig 28: moving focus out of the menu should reach the toolbar action"
        );
        check!(
            shared.borrow().state.context_menu.is_some(),
            "fig 28: the item menu should stay open when focus moves out"
        );
        let (selected, focused, marker) = wide_state(shared);
        check!(
            selected && !focused && marker.as_deref() == Some("✓"),
            "fig 28: moving focus out of the menu must only change keyboard focus"
        );
        check!(
            report_selected_alone(shared),
            "fig 28: moving focus out of the menu must keep the selection"
        );

        focus_first_menu_item(shared);
        drain_main_loop(6);
        check!(
            focused_widget_name(&shared.borrow().window).as_deref() == Some("menu-item-open"),
            "fig 28: moving focus back should return to the first menu item"
        );
        let (selected, focused, marker) = wide_state(shared);
        check!(
            selected && !focused && marker.as_deref() == Some("✓"),
            "fig 28: moving focus back into the menu must only change keyboard focus"
        );
        check!(
            report_selected_alone(shared),
            "fig 28: moving focus back into the menu must keep the selection"
        );

        {
            let mut app = shared.borrow_mut();
            app.close_menu();
        }
        render_all(shared);
        wait_for_layout(shared);
        drain_main_loop(8);
        check!(
            shared.borrow().state.context_menu.is_none(),
            "closing the item menu should clear the menu state"
        );
        let (selected, focused, marker) = wide_state(shared);
        check!(
            selected,
            "closing the item menu must keep the selected background"
        );
        check!(
            focused,
            "closing the item menu must return the focus outline to the selected row"
        );
        check!(
            marker.as_deref() == Some("✓"),
            "closing the item menu must keep the check marker"
        );
        check!(
            report_selected_alone(shared),
            "closing the item menu must keep the selection and focused item"
        );

        {
            let mut app = shared.borrow_mut();
            app.state.narrow = true;
            app.state.show_sidebar = false;
            app.state.show_properties = false;
            app.select_single(report.clone());
            app.open_item_menu(report.clone(), true);
        }
        render_all(shared);
        wait_for_layout(shared);
        drain_main_loop(8);
        let narrow_state = |shared: &SharedApp| -> (bool, bool, Option<String>) {
            let app = shared.borrow();
            match find_widget_by_name(&app.window, &format!("row:{report_key}")) {
                Some(row) => (
                    row.has_css_class("files-row-selected"),
                    row.has_css_class("files-row-focused"),
                    row_name_text(&row),
                ),
                None => (false, false, None),
            }
        };
        let (selected, focused, name) = narrow_state(shared);
        check!(
            selected,
            "fig 28 narrow: the selected row must keep its selected background while the menu owns focus"
        );
        check!(
            !focused,
            "fig 28 narrow: the selected row must not show a focus outline while the menu owns focus"
        );
        check!(
            name.as_deref() == Some("✓ 月报.pdf"),
            "fig 28 narrow: the selected row must keep its check marker in the name, got {:?}",
            name
        );
        focus_refresh(shared);
        drain_main_loop(6);
        let (selected, focused, name) = narrow_state(shared);
        check!(
            selected && !focused && name.as_deref() == Some("✓ 月报.pdf"),
            "fig 28 narrow: moving focus out of the menu must only change keyboard focus"
        );
        check!(
            report_selected_alone(shared),
            "fig 28 narrow: moving focus out of the menu must keep the selection"
        );
        focus_first_menu_item(shared);
        drain_main_loop(6);
        let (selected, focused, name) = narrow_state(shared);
        check!(
            selected && !focused && name.as_deref() == Some("✓ 月报.pdf"),
            "fig 28 narrow: moving focus back into the menu must only change keyboard focus"
        );
        check!(
            report_selected_alone(shared),
            "fig 28 narrow: moving focus back into the menu must keep the selection"
        );
        {
            let mut app = shared.borrow_mut();
            app.close_menu();
        }
        render_all(shared);
        wait_for_layout(shared);
        drain_main_loop(8);
        let (selected, focused, name) = narrow_state(shared);
        check!(
            selected && focused && name.as_deref() == Some("✓ 月报.pdf"),
            "fig 28 narrow: closing the menu must return the outline while keeping the selected marker"
        );
        check!(
            report_selected_alone(shared),
            "fig 28 narrow: closing the menu must keep the selection"
        );
    }

    // The current-view marker belongs to the active view button and must
    // not follow keyboard focus or disappear when the other view is
    // selected.
    {
        let report = {
            let app = shared.borrow();
            entry_id_by_name(&app, "月报.pdf").expect("fixture report pdf")
        };
        let report_key = collection::entry_key(&report);
        {
            let mut app = shared.borrow_mut();
            app.state.narrow = false;
            app.state.show_sidebar = false;
            app.state.show_properties = false;
            app.state.mode = crate::ui::Mode::Browse;
            app.state.jobs.clear();
            app.state.show_jobs = false;
            app.close_menu();
            app.set_view_mode(ViewMode::List);
            app.select_single(report.clone());
        }
        render_all(shared);
        wait_for_layout(shared);
        drain_main_loop(6);
        let view_active = |shared: &SharedApp, name: &str| -> bool {
            let app = shared.borrow();
            find_widget_by_name(&app.window, name)
                .is_some_and(|widget| widget.has_css_class("files-view-active"))
        };
        let report_selected_alone = |shared: &SharedApp| {
            let app = shared.borrow();
            let selection = app.state.browse.selection();
            selection.len() == 1
                && selection.contains(&report)
                && selection.focus() == Some(&report)
        };
        check!(
            view_active(shared, "focus:action:action.view.list"),
            "the list view button should carry the current-view marker"
        );
        check!(
            !view_active(shared, "focus:action:action.view.grid"),
            "the grid view button must not carry the current-view marker while the list is active"
        );
        check!(
            report_selected_alone(shared),
            "rendering the list view should keep the selection"
        );

        {
            let refresh = {
                let app = shared.borrow();
                find_widget_by_name(&app.window, "action.refresh")
                    .expect("refresh action for view marker check")
            };
            refresh.grab_focus();
        }
        drain_main_loop(4);
        check!(
            view_active(shared, "focus:action:action.view.list")
                && !view_active(shared, "focus:action:action.view.grid"),
            "moving keyboard focus away from the view buttons must not move the current-view marker"
        );
        {
            let list = {
                let app = shared.borrow();
                find_widget_by_name(&app.window, "focus:action:action.view.list")
                    .expect("list view button")
            };
            list.grab_focus();
        }
        drain_main_loop(4);
        check!(
            view_active(shared, "focus:action:action.view.list")
                && !view_active(shared, "focus:action:action.view.grid"),
            "focusing the current view button must not change the current-view marker"
        );

        {
            let mut app = shared.borrow_mut();
            app.set_view_mode(ViewMode::Grid);
        }
        render_all(shared);
        wait_for_layout(shared);
        drain_main_loop(6);
        check!(
            !view_active(shared, "focus:action:action.view.list")
                && view_active(shared, "focus:action:action.view.grid"),
            "switching to grid should move the current-view marker to the grid button"
        );
        check!(
            report_selected_alone(shared),
            "switching to grid must keep the selection and focused item"
        );
        {
            let app = shared.borrow();
            let card = find_widget_by_name(&app.window, &format!("grid-item:{report_key}"))
                .expect("selected grid card");
            check!(
                card.has_css_class("files-grid-selected"),
                "the selected grid card should keep its selected background"
            );
        }

        {
            let mut app = shared.borrow_mut();
            app.set_view_mode(ViewMode::List);
        }
        render_all(shared);
        wait_for_layout(shared);
        drain_main_loop(6);
        check!(
            view_active(shared, "focus:action:action.view.list")
                && !view_active(shared, "focus:action:action.view.grid"),
            "restoring the list view should move the current-view marker back"
        );
        check!(
            report_selected_alone(shared),
            "restoring the list view must keep the selection and focused item"
        );
    }

    {
        let mut app = shared.borrow_mut();
        let target = std::env::temp_dir();
        app.state.volume_provider = Box::new(RealVolumeProvider);
        app.state.trash = TrashService::for_home(&app.state.home);
        app.navigate(Location::Local(LocalLocation::new(target)), true);
    }

    // TC-tech-131 isolated primary-button fixture. It uses the same
    // `visual_button` + `add_button_reason` path as ordinary Files dialogs,
    // starts enabled, then locks in place without changing its role, label
    // or symbolic icon. Only the fixture-local activation counter is touched.
    {
        let wait_fixture_draw = |window: &Window| unsafe {
            gtk4::ffi::gtk_test_widget_wait_for_draw(
                window.upcast_ref::<gtk4::Widget>().to_glib_none().0,
            );
            drain_main_loop(5);
        };
        let fixture_parts = |button: &GtkButton| -> (Option<String>, Option<String>, bool, bool) {
            let Some(visual) = button
                .child()
                .and_then(|child| child.downcast::<GtkBox>().ok())
            else {
                return (None, None, false, false);
            };
            let mut child = visual.first_child();
            let mut icon = None;
            let mut label = None;
            let mut icon_class = false;
            let mut label_class = false;
            while let Some(widget) = child {
                if let Some(image) = widget.downcast_ref::<Image>() {
                    icon = image.icon_name().map(|name| name.to_string());
                    icon_class = image.has_css_class("files-control-icon");
                }
                if let Some(text) = widget.downcast_ref::<Label>() {
                    label = Some(text.text().to_string());
                    label_class = text.has_css_class("files-control-label");
                }
                child = widget.next_sibling();
            }
            (icon, label, icon_class, label_class)
        };
        let icon_theme = gtk4::IconTheme::for_display(
            &gdk::Display::default().expect("default display for icon fixture"),
        );
        check!(
            icon_theme.has_icon(PRIMARY_BUTTON_FIXTURE_ICON),
            "fixture symbolic icon {PRIMARY_BUTTON_FIXTURE_ICON} must resolve in the icon theme"
        );
        for (theme, dark) in [
            (ThemePreference::Light, false),
            (ThemePreference::Dark, true),
        ] {
            let fixture = PrimaryButtonFixture::new(false);
            let presentation = PresentationPreferences {
                theme,
                ..PresentationPreferences::default()
            };
            crate::ui::theme::apply_window_presentation(&fixture.window, presentation.resolve());
            fixture.window.present();
            wait_fixture_draw(&fixture.window);
            check!(
                fixture.window.has_css_class(if dark {
                    "files-theme-dark"
                } else {
                    "files-theme-light"
                }),
                "{theme:?}: fixture host should carry the selected theme scope"
            );
            check!(
                fixture.button.widget_name() == "fixture-apply"
                    && fixture.button.has_css_class("files-visual-button")
                    && fixture.button.has_css_class("files-primary-button")
                    && fixture.button.is_sensitive(),
                "{theme:?}: fixture primary button should start enabled on the dialog button path"
            );
            let (icon, label, icon_class, label_class) = fixture_parts(&fixture.button);
            check!(
                icon.as_deref() == Some(PRIMARY_BUTTON_FIXTURE_ICON)
                    && icon_class
                    && label.as_deref() == Some(PRIMARY_BUTTON_FIXTURE_LABEL)
                    && label_class,
                "{theme:?}: fixture primary button should keep its symbolic icon and label"
            );
            check!(
                accessible_property_matches(
                    fixture.button.upcast_ref::<gtk4::Widget>(),
                    gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL,
                    PRIMARY_BUTTON_FIXTURE_LABEL
                ),
                "{theme:?}: fixture primary button should expose its accessible label"
            );
            check!(
                fixture.count_label.text() == "激活次数：0",
                "{theme:?}: fixture activation counter should start at zero"
            );
            check!(
                accessible_state_matches(
                    fixture.button.upcast_ref::<gtk4::Widget>(),
                    gtk4::ffi::GTK_ACCESSIBLE_STATE_DISABLED,
                    0
                ),
                "{theme:?}: enabled fixture primary button must not expose the disabled state"
            );
            fixture.button.emit_clicked();
            println!(
                "activation {theme:?} enabled count={}",
                fixture.activations.get()
            );
            check!(
                fixture.activations.get() == 1,
                "{theme:?}: enabled fixture primary button should record one activation"
            );
            check!(
                fixture.count_label.text() == "激活次数：1",
                "{theme:?}: enabled fixture activation should update the visible counter"
            );

            fixture.lock();
            check!(
                !fixture.button.is_sensitive(),
                "{theme:?}: fixture primary button should become insensitive when locked"
            );
            check!(
                accessible_state_matches(
                    fixture.button.upcast_ref::<gtk4::Widget>(),
                    gtk4::ffi::GTK_ACCESSIBLE_STATE_DISABLED,
                    1
                ),
                "{theme:?}: locked fixture primary button must expose the disabled state"
            );
            let (icon_after, label_after, icon_class_after, label_class_after) =
                fixture_parts(&fixture.button);
            check!(
                icon_after == icon
                    && label_after == label
                    && icon_class_after == icon_class
                    && label_class_after == label_class
                    && fixture.button.has_css_class("files-primary-button"),
                "{theme:?}: locking the fixture must keep the button role, label and icon unchanged"
            );
            let reason = find_widget_by_name(&fixture.window, "reason:fixture-apply");
            let reason_label = reason.and_then(|widget| widget.downcast::<Label>().ok());
            check!(
                reason_label
                    .as_ref()
                    .is_some_and(|label| label.text() == PRIMARY_BUTTON_FIXTURE_REASON),
                "{theme:?}: disabled fixture primary button should show its adjacent reason"
            );
            check!(
                reason_label
                    .as_ref()
                    .is_some_and(|label| !label.is_focusable()),
                "{theme:?}: disabled fixture reason must not enter the Tab order"
            );
            check!(
                accessible_property_matches(
                    fixture.button.upcast_ref::<gtk4::Widget>(),
                    gtk4::ffi::GTK_ACCESSIBLE_PROPERTY_DESCRIPTION,
                    PRIMARY_BUTTON_FIXTURE_REASON
                ),
                "{theme:?}: disabled fixture primary button should keep its accessible description"
            );
            // A real X pointer click is checked by the Xvfb fixture script;
            // here the same `clicked` signal is sent with the button in its
            // actual insensitive state and must not record an activation.
            fixture.button.emit_clicked();
            println!(
                "activation {theme:?} disabled count={}",
                fixture.activations.get()
            );
            check!(
                fixture.activations.get() == 1,
                "{theme:?}: clicking a disabled fixture primary button must not activate"
            );
            check!(
                fixture.count_label.text() == "激活次数：1",
                "{theme:?}: disabled fixture activation attempt must leave the counter unchanged"
            );
            fixture.window.close();
        }
    }

    render_all(shared);
    let _ = fs::remove_dir_all(&fixture.root);
    errors
}
