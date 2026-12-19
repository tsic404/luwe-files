pub mod collection;
pub mod render;
pub mod theme;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use gtk4::prelude::*;
use gtk4::{
    glib, Application, ApplicationWindow, Box as GtkBox, HeaderBar, Image, Label, Orientation,
};
use luwe_sdk_controls::{
    AccessibilityPreferences, DisplayTokens, MessageSeverity, Theme, UserEventKind, View,
};

use crate::actions::{evaluate, ActionRequest, FileAction, RealActionFs};
use crate::bookmarks::{BookmarkController, FileBookmarkStore};
use crate::browse::{BrowseState, DirectorySnapshot, UnavailableReason};
use crate::entry::{format_size_optional, Entry, EntryId, EntryKind};
use crate::filesystem::local::{
    FileIdentity, LocalFs, RealVolumeProvider, VolumeInstance, VolumeProvider,
};
use crate::filesystem::network::{NetworkError, NetworkRegistry};
use crate::filesystem::preview::LocalPreviewAccess;
use crate::filesystem::watch::{DirectoryWatch, WatchEvent};
use crate::handoff::{
    build_handoff_request, CancelReceipt, DispatchReceipt, FailureReason, HandoffContext,
    HandoffController, HandoffStage, QueryReceipt, RealHandoffFs, RequestId, SessionDispatch,
};
use crate::jobs::fs::RealJobFs;
use crate::jobs::{
    preflight, resolve_all, run_job, undo_job, CancelToken, ConflictChoice, Job, JobKind, JobPhase,
    JobRequest, UndoResult,
};
use crate::location::{self, LocalLocation, Location, NetworkLocation};
use crate::menu::{
    evaluate_drop, menu_for, ActionPermissions, DropFs, DropMenuModel, DropOption, MenuAction,
    MenuContext, MenuModel, MenuTrigger,
};
use crate::prefs::{FilePreferenceStore, Preferences, PreferencesController, ViewMode};
use crate::properties::{
    read_properties, read_volume_usage, FieldValue, PropertyRow, PropertySnapshot,
    RealMetadataSource, VolumeUsage,
};
use crate::sort::SortOrder;
use crate::trash::{TrashEntry, TrashItemResult, TrashService};

pub type SharedApp = Rc<RefCell<App>>;

type AppAction = Rc<dyn Fn(&mut App)>;
type AppSwitchAction = Rc<dyn Fn(&mut App, bool)>;
type AppFieldAction = Rc<dyn Fn(&mut App, String)>;

#[derive(Clone)]
pub enum ViewBinding {
    Activated(AppAction),
    Switch(AppSwitchAction),
    Field(AppFieldAction),
    Selection(AppFieldAction),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Browse,
    Trash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTarget {
    Home,
    Volume,
    Network,
    Trash,
    Other,
}

#[derive(Debug, Clone)]
pub struct StatusMessage {
    pub title: String,
    pub body: String,
    pub severity: MessageSeverity,
}

#[derive(Debug, Clone)]
pub struct ClipboardState {
    pub sources: Vec<PathBuf>,
    pub cut: bool,
}

#[derive(Debug, Clone)]
pub struct TrashScope {
    pub volume: VolumeInstance,
    pub trash_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct AddressEdit {
    pub text: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NetworkPanelState {
    pub address: String,
    pub error: Option<String>,
    pub loading: bool,
}

#[derive(Debug, Clone)]
pub enum PromptState {
    NewFolder {
        target_dir: PathBuf,
        name: String,
        error: Option<String>,
    },
    Rename {
        path: PathBuf,
        identity: Option<FileIdentity>,
        name: String,
        error: Option<String>,
    },
    EmptyTrash {
        scope_dir: PathBuf,
        entries: Vec<TrashEntry>,
    },
    Conflict {
        job_index: usize,
    },
    OpenWith {
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct DropMenuState {
    pub sources: Vec<PathBuf>,
    pub target_dir: PathBuf,
    pub model: DropMenuModel,
    pub source_bindings: Vec<PathBinding>,
    pub target_binding: PathBinding,
}

#[derive(Debug, Clone)]
pub struct PathBinding {
    pub path: PathBuf,
    pub identity: FileIdentity,
    pub volume: VolumeInstance,
}

#[derive(Debug, Clone)]
pub enum MenuTarget {
    Entries {
        entries: Vec<Entry>,
        paste_into: Option<Entry>,
    },
    BlankDirectory {
        location: Location,
        binding: Option<PathBinding>,
    },
    NetworkBlank {
        location: Location,
    },
    Bookmark {
        index: usize,
        location: Location,
    },
    Trash {
        selected: Vec<TrashEntry>,
    },
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub trigger: MenuTrigger,
    pub model: MenuModel,
    pub target: MenuTarget,
    pub trigger_focus: Option<String>,
}

pub struct ActiveJobRun {
    pub job_index: usize,
    pub cancel: CancelToken,
    pub receiver: Receiver<Job>,
}

#[derive(Default)]
pub struct ActiveJobs {
    runs: Vec<ActiveJobRun>,
}

pub struct JobPollResult {
    pub changed: bool,
    pub finished_indices: Vec<usize>,
}

impl ActiveJobs {
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    pub fn contains_job(&self, index: usize) -> bool {
        self.runs.iter().any(|run| run.job_index == index)
    }

    pub fn push(&mut self, run: ActiveJobRun) {
        if !self.contains_job(run.job_index) {
            self.runs.push(run);
        }
    }

    pub fn cancel_job(&mut self, index: usize) {
        for run in &self.runs {
            if run.job_index == index {
                run.cancel.cancel();
            }
        }
    }

    pub fn cancel_all(&mut self) {
        for run in &self.runs {
            run.cancel.cancel();
        }
    }

    pub fn poll(&mut self, jobs: &mut [Job]) -> JobPollResult {
        let mut changed = false;
        let mut finished_indices = Vec::new();
        let mut remaining = Vec::new();
        for run in self.runs.drain(..) {
            let mut disconnected = false;
            loop {
                match run.receiver.try_recv() {
                    Ok(snapshot) => {
                        if let Some(slot) = jobs.get_mut(run.job_index) {
                            *slot = snapshot;
                            changed = true;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if disconnected {
                finished_indices.push(run.job_index);
            } else {
                remaining.push(run);
            }
        }
        self.runs = remaining;
        JobPollResult {
            changed,
            finished_indices,
        }
    }
}

#[derive(Clone)]
pub struct WindowUi {
    pub root: GtkBox,
    pub titlebar_heading: GtkBox,
    pub titlebar_title: Label,
    pub title: GtkBox,
    pub nav_row: GtkBox,
    pub path_bar: GtkBox,
    pub search_bar: GtkBox,
    pub command_bar: GtkBox,
    pub body: GtkBox,
    pub sidebar: GtkBox,
    pub center: GtkBox,
    pub properties: GtkBox,
    pub feedback: GtkBox,
    pub handoff_bar: GtkBox,
    pub status_bar: GtkBox,
}

pub struct AppState {
    pub user_id: String,
    pub home: PathBuf,
    pub mode: Mode,
    pub prefs: PreferencesController<FilePreferenceStore>,
    pub bookmarks: BookmarkController<FileBookmarkStore>,
    pub browse: BrowseState,
    pub volume: Option<VolumeInstance>,
    pub volume_usage: Option<VolumeUsage>,
    pub network: NetworkRegistry,
    pub network_panel: Option<NetworkPanelState>,
    pub preview: LocalPreviewAccess,
    pub trash: TrashService,
    pub trash_scope: Option<TrashScope>,
    pub trash_entries: Vec<TrashEntry>,
    pub trash_selected: BTreeSet<String>,
    pub jobs: Vec<Job>,
    pub next_job_id: u64,
    pub active_jobs: ActiveJobs,
    pub closing: bool,
    pub clipboard: Option<ClipboardState>,
    pub editing_address: Option<AddressEdit>,
    pub context_menu: Option<ContextMenuState>,
    pub prompt: Option<PromptState>,
    pub open_with_apps: Vec<gtk4::gio::AppInfo>,
    pub drop_menu: Option<DropMenuState>,
    pub properties: Option<Result<PropertySnapshot, String>>,
    pub property_target: Option<PathBuf>,
    pub handoff: HandoffController,
    pub handoff_session: Box<dyn SessionDispatch>,
    pub handoff_context: Option<HandoffContext>,
    pub handoff_visible: bool,
    pub request_counter: u64,
    pub message: Option<StatusMessage>,
    pub narrow: bool,
    pub show_sidebar: bool,
    pub show_properties: bool,
    pub show_jobs: bool,
    pub sort_popover_open: bool,
    pub more_paths_open: bool,
    pub watch: DirectoryWatch,
    pub volume_provider: Box<dyn VolumeProvider>,
}

pub struct App {
    pub state: AppState,
    pub window: ApplicationWindow,
    pub ui: WindowUi,
    pub bindings: HashMap<String, ViewBinding>,
    pub bar_views: Vec<View>,
    pub body_views: Vec<View>,
    pub dialog_views: Vec<View>,
    pub dialog_window: Option<gtk4::Window>,
    pub dialog_kind: Option<String>,
    pub jobs_window: Option<gtk4::Window>,
    pub context_popover: Option<gtk4::Popover>,
    pub auxiliary_popover: Option<gtk4::Popover>,
    pub menu_generation: u64,
    pub focus_after_render: Option<String>,
    pub exit_after_ms: Option<u64>,
}

#[derive(Clone)]
pub struct UiOptions {
    pub initial_path: Option<PathBuf>,
    pub width: i32,
    pub height: i32,
    pub config_root: Option<PathBuf>,
    pub user_id: Option<String>,
    pub home: Option<PathBuf>,
    pub demo: Option<String>,
    pub exit_after_ms: Option<u64>,
    pub self_check: bool,
}

impl Default for UiOptions {
    fn default() -> Self {
        Self {
            initial_path: None,
            width: 1120,
            height: 700,
            config_root: None,
            user_id: None,
            home: None,
            demo: None,
            exit_after_ms: None,
            self_check: false,
        }
    }
}

struct UnavailableSession;

impl SessionDispatch for UnavailableSession {
    fn dispatch(&self, _request: &crate::handoff::HandoffRequest) -> DispatchReceipt {
        DispatchReceipt::Failed(FailureReason::CannotOpenInSession)
    }

    fn cancel(&self, _request_id: &RequestId) -> CancelReceipt {
        CancelReceipt::Unknown
    }

    fn query(&self, _request_id: &RequestId) -> QueryReceipt {
        QueryReceipt::NoReceipt
    }
}

struct DisplayDropFs;

impl DropFs for DisplayDropFs {
    fn is_directory(&self, path: &Path) -> bool {
        LocalFs::is_directory(path)
    }
    fn can_write_dir(&self, path: &Path) -> bool {
        LocalFs::can_write_dir(path)
    }
    fn can_read(&self, path: &Path) -> bool {
        if LocalFs::is_directory(path) {
            LocalFs::can_read_dir(path)
        } else {
            LocalFs::can_read_file(path)
        }
    }
    fn can_remove(&self, path: &Path) -> bool {
        LocalFs::can_remove_entry(path)
    }
}

pub fn tokens() -> DisplayTokens {
    DisplayTokens {
        theme: Theme::Light,
    }
}

pub fn accessibility() -> AccessibilityPreferences {
    AccessibilityPreferences {
        reduced_motion: false,
    }
}

impl AppState {
    fn new(options: &UiOptions) -> Self {
        let home = options
            .home
            .clone()
            .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        let user_id = options
            .user_id
            .clone()
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| "user".to_string());
        let config_root = options
            .config_root
            .clone()
            .unwrap_or_else(crate::prefs::default_config_root);
        let prefs = PreferencesController::load(
            FilePreferenceStore::new(config_root.clone()),
            user_id.clone(),
        );
        let bookmarks =
            BookmarkController::load(FileBookmarkStore::new(config_root), user_id.clone());
        let initial = options.initial_path.clone().unwrap_or_else(|| home.clone());
        let browse = BrowseState::new(
            Location::Local(LocalLocation::new(initial.clone())),
            prefs.preferences(),
        );
        let volume = LocalFs::volume_instance(&home);
        let trash = TrashService::for_home(&home);
        let narrow = options.width < 640;
        Self {
            user_id: user_id.clone(),
            home,
            mode: Mode::Browse,
            prefs,
            bookmarks,
            browse,
            volume,
            volume_usage: None,
            network: NetworkRegistry::new(),
            network_panel: None,
            preview: LocalPreviewAccess::default(),
            trash,
            trash_scope: None,
            trash_entries: Vec::new(),
            trash_selected: BTreeSet::new(),
            jobs: Vec::new(),
            next_job_id: 1,
            active_jobs: ActiveJobs::default(),
            closing: false,
            clipboard: None,
            editing_address: None,
            context_menu: None,
            prompt: None,
            open_with_apps: Vec::new(),
            drop_menu: None,
            properties: None,
            property_target: None,
            handoff: HandoffController::new(),
            handoff_session: Box::new(UnavailableSession),
            handoff_context: None,
            handoff_visible: false,
            request_counter: 0,
            message: None,
            narrow,
            show_sidebar: false,
            show_properties: false,
            show_jobs: false,
            sort_popover_open: false,
            more_paths_open: false,
            watch: DirectoryWatch::new(),
            volume_provider: Box::new(RealVolumeProvider),
        }
    }
}

impl App {
    pub fn window_title(&self) -> String {
        let name = self
            .state
            .browse
            .location()
            .display_name(Some(&self.state.home));
        if self.state.mode == Mode::Trash {
            "回收站 — 文件".to_string()
        } else {
            format!("{name} — 文件")
        }
    }

    pub fn nav_target(&self) -> NavTarget {
        if self.state.mode == Mode::Trash {
            return NavTarget::Trash;
        }
        match self.state.browse.location() {
            Location::Network(_) => NavTarget::Network,
            Location::Local(local) => {
                if local.path == self.state.home {
                    NavTarget::Home
                } else if self
                    .state
                    .volume
                    .as_ref()
                    .is_some_and(|volume| volume.mount_point == local.path)
                {
                    NavTarget::Volume
                } else {
                    NavTarget::Other
                }
            }
            Location::DocumentGrant(_) => NavTarget::Other,
        }
    }

    pub fn set_message(&mut self, title: &str, body: impl Into<String>, severity: MessageSeverity) {
        self.state.message = Some(StatusMessage {
            title: title.to_string(),
            body: body.into(),
            severity,
        });
    }

    pub fn clear_message(&mut self) {
        self.state.message = None;
    }

    fn current_location(&self) -> Location {
        self.state.browse.location().clone()
    }

    fn current_local_dir(&self) -> Option<PathBuf> {
        self.current_location()
            .local_path()
            .map(|path| path.to_path_buf())
    }

    fn current_volume(&self) -> Option<VolumeInstance> {
        self.current_local_dir()
            .and_then(|path| self.state.volume_provider.volume_instance(&path))
            .or_else(|| self.state.volume.clone())
    }

    fn trash_volume(&self) -> Option<VolumeInstance> {
        self.current_volume()
            .or_else(|| self.state.volume_provider.volume_instance(&self.state.home))
    }

    pub fn load_current_directory(&mut self) {
        let generation = self.state.browse.generation();
        let location = self.current_location();
        let (result, usage) = match &location {
            Location::Local(local) => {
                let listing = LocalFs::list_dir(&local.path).map(|entries| {
                    let usage = read_volume_usage(&local.path);
                    let volume = self.state.volume_provider.volume_instance(&local.path);
                    (entries, Some(usage), volume)
                });
                match listing {
                    Ok((entries, usage, volume)) => {
                        self.state.volume = volume;
                        (
                            Ok(DirectorySnapshot {
                                location: location.clone(),
                                entries,
                                volume: usage.clone(),
                            }),
                            usage,
                        )
                    }
                    Err(reason) => (Err(reason), None),
                }
            }
            Location::Network(network) => {
                let result = self
                    .state
                    .network
                    .open(&network.uri)
                    .map(|entries| DirectorySnapshot {
                        location: location.clone(),
                        entries,
                        volume: None,
                    })
                    .map_err(map_network_error);
                (result, None)
            }
            Location::DocumentGrant(document) => (
                Err(UnavailableReason::PermissionDenied(format!(
                    "{} 仅有临时文档访问权，不能作为目录浏览",
                    document.display
                ))),
                None,
            ),
        };
        self.state.volume_usage = usage;
        self.state
            .browse
            .apply_result(generation, &location, result);
        self.state.watch = DirectoryWatch::new();
        if let Some(path) = location.local_path() {
            let _ = self.state.watch.observe(path);
        }
        self.refresh_properties_if_open();
    }

    pub fn navigate(&mut self, location: Location, record_history: bool) {
        self.state.mode = Mode::Browse;
        self.state.show_sidebar = false;
        self.state.network_panel = None;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        self.state.editing_address = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.trash_selected.clear();
        self.state.trash_scope = None;
        self.state.browse.begin_navigation(location, record_history);
        self.load_current_directory();
        self.focus_after_render = Some("directory-title".to_string());
    }

    pub fn navigate_home(&mut self) {
        let home = self.state.home.clone();
        self.navigate(Location::Local(LocalLocation::new(home)), true);
    }

    pub fn navigate_volume(&mut self) {
        if let Some(volume) = self.state.volume.clone() {
            self.navigate(
                Location::Local(LocalLocation::new(volume.mount_point)),
                true,
            );
        }
    }

    pub fn enter_trash(&mut self) {
        let scope_volume = self.trash_volume();
        self.state.mode = Mode::Trash;
        self.state.show_sidebar = false;
        self.state.network_panel = None;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        self.state.editing_address = None;
        self.state.volume_usage = None;
        self.state.browse.selection_mut().clear();
        self.state.trash_selected.clear();
        self.state.properties = None;
        self.state.property_target = None;
        self.state.trash_scope = None;
        match scope_volume {
            Some(volume) => match self.state.trash.is_available_for(&volume) {
                Ok(trash_dir) => {
                    self.state.trash_scope = Some(TrashScope { volume, trash_dir });
                    self.reload_trash();
                }
                Err(error) => {
                    self.state.trash_entries.clear();
                    self.state.trash_selected.clear();
                    self.set_message("无法读取回收站", error.reason(), MessageSeverity::Error);
                }
            },
            None => {
                self.state.trash_entries.clear();
                self.state.trash_selected.clear();
                self.set_message(
                    "无法读取回收站",
                    "当前没有可识别的本地卷",
                    MessageSeverity::Error,
                );
            }
        }
        self.focus_after_render = Some("directory-title".to_string());
    }

    fn reload_trash(&mut self) {
        let Some(scope) = self.state.trash_scope.clone() else {
            self.state.trash_entries.clear();
            self.state.trash_selected.clear();
            return;
        };
        match self.state.trash.list(&scope.trash_dir) {
            Ok(entries) => {
                self.state.trash_entries = entries;
                self.state.trash_selected.clear();
            }
            Err(error) => {
                self.state.trash_entries.clear();
                self.state.trash_selected.clear();
                self.set_message("无法读取回收站", error.reason(), MessageSeverity::Error);
            }
        }
    }

    pub fn open_network_panel(&mut self) {
        self.state.mode = Mode::Browse;
        self.state.show_sidebar = false;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        self.state.editing_address = None;
        self.state.browse.selection_mut().clear();
        self.state.properties = None;
        self.state.property_target = None;
        self.state.network_panel = Some(NetworkPanelState {
            address: String::new(),
            error: None,
            loading: false,
        });
        self.focus_after_render = Some("network-entry".to_string());
    }

    fn open_network_location(&mut self, uri: crate::location::NetworkUri) -> Result<(), String> {
        let entries = self
            .state
            .network
            .open(&uri)
            .map_err(|error| format!("{}：{}", error.title(), error.detail()))?;
        let location = Location::Network(NetworkLocation { uri });
        self.state.mode = Mode::Browse;
        self.state.browse.begin_navigation(location.clone(), true);
        let generation = self.state.browse.generation();
        self.state.browse.apply_result(
            generation,
            &location,
            Ok(DirectorySnapshot {
                location: location.clone(),
                entries,
                volume: None,
            }),
        );
        self.state.network_panel = None;
        self.state.volume = None;
        self.state.volume_usage = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.watch = DirectoryWatch::new();
        Ok(())
    }

    pub fn visit_network_address(&mut self, address: &str) {
        let parsed = match location::parse_address(address) {
            Ok(location::AddressTarget::Network(uri)) => uri,
            Ok(location::AddressTarget::Local(path)) => {
                if let Some(panel) = &mut self.state.network_panel {
                    panel.error = Some(format!(
                        "网络位置需要 smb:// 或 sftp:// 地址，本地路径请从地址栏打开：{}",
                        path.display()
                    ));
                }
                self.focus_after_render = Some("network-entry".to_string());
                return;
            }
            Err(error) => {
                if let Some(panel) = &mut self.state.network_panel {
                    panel.error = Some(error.reason());
                } else {
                    self.set_message("地址无效", error.reason(), MessageSeverity::Error);
                }
                self.focus_after_render = Some("network-entry".to_string());
                return;
            }
        };
        // Validate before replacing the current directory so a failed address
        // never clears or redirects the current view (C-124/C-127).
        match self.state.network.open(&parsed) {
            Ok(entries) => {
                let location = Location::Network(NetworkLocation { uri: parsed });
                // Start a navigation with the already fetched result.
                self.state.browse.begin_navigation(location.clone(), true);
                let generation = self.state.browse.generation();
                let snapshot = DirectorySnapshot {
                    location: location.clone(),
                    entries,
                    volume: None,
                };
                self.state
                    .browse
                    .apply_result(generation, &location, Ok(snapshot));
                self.state.network_panel = None;
                self.state.volume = None;
                self.state.volume_usage = None;
                self.state.properties = None;
                self.state.property_target = None;
                self.state.watch = DirectoryWatch::new();
            }
            Err(error) => {
                let detail = format!("{}：{}", error.title(), error.detail());
                if let Some(panel) = &mut self.state.network_panel {
                    panel.error = Some(detail);
                } else {
                    self.set_message("网络位置不可用", detail, MessageSeverity::Error);
                }
                self.focus_after_render = Some("network-entry".to_string());
            }
        }
    }

    pub fn back(&mut self) {
        let index = self.state.browse.history_index();
        if index == 0 {
            return;
        }
        let target = self.state.browse.history()[index - 1].clone();
        self.state.mode = Mode::Browse;
        self.state.network_panel = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.browse.begin_navigation(target, false);
        self.state.browse.set_history_index(index - 1);
        self.load_current_directory();
    }

    pub fn forward(&mut self) {
        let index = self.state.browse.history_index();
        if index + 1 >= self.state.browse.history().len() {
            return;
        }
        let target = self.state.browse.history()[index + 1].clone();
        self.state.mode = Mode::Browse;
        self.state.network_panel = None;
        self.state.properties = None;
        self.state.property_target = None;
        self.state.browse.begin_navigation(target, false);
        self.state.browse.set_history_index(index + 1);
        self.load_current_directory();
    }

    pub fn refresh(&mut self) {
        if self.state.mode == Mode::Trash {
            self.reload_trash();
            return;
        }
        self.state.browse.begin_refresh();
        self.load_current_directory();
    }

    pub fn retry_current(&mut self) {
        self.refresh();
    }

    pub fn tick_watch(&mut self, jobs_active: bool) -> bool {
        if self.state.mode != Mode::Browse {
            return false;
        }
        match self.current_location() {
            Location::Local(local) => {
                let current_volume = self.state.volume_provider.volume_instance(&local.path);
                let volume_matches = match (&self.state.volume, &current_volume) {
                    (Some(bound), Some(current)) => {
                        bound.is_verifiable() && current.is_verifiable() && bound == current
                    }
                    _ => false,
                };
                let volume_verifiable = current_volume
                    .as_ref()
                    .is_some_and(VolumeInstance::is_verifiable);
                let readable = LocalFs::can_read_dir(&local.path);
                if self.state.browse.is_available() {
                    if !volume_matches || !readable {
                        let reason = if !volume_matches {
                            UnavailableReason::VolumeRemoved(format!(
                                "{} 所在卷已卸载或更换",
                                local.path.display()
                            ))
                        } else {
                            UnavailableReason::PermissionDenied(format!(
                                "没有读取 {} 的权限",
                                local.path.display()
                            ))
                        };
                        self.revoke_browse_actions(reason);
                        return true;
                    }
                } else if readable && volume_verifiable {
                    // Recovery always uses a fresh read so stale selection and
                    // actions from before the outage cannot return.
                    self.refresh();
                    return true;
                } else {
                    return false;
                }
                if jobs_active {
                    return false;
                }
                match self.state.watch.observe(&local.path) {
                    WatchEvent::Unchanged => false,
                    WatchEvent::Changed => {
                        self.refresh();
                        true
                    }
                    WatchEvent::Gap => {
                        self.state.browse.on_watch_gap();
                        self.refresh();
                        true
                    }
                }
            }
            Location::Network(network) => match self.state.network.open(&network.uri) {
                Ok(entries) => {
                    if !self.state.browse.is_available() {
                        self.apply_fresh_network_entries(entries);
                        return true;
                    }
                    if network_entry_fingerprint(self.state.browse.entries())
                        != network_entry_fingerprint(&entries)
                    {
                        self.apply_fresh_network_entries(entries);
                        return true;
                    }
                    false
                }
                Err(error) => {
                    if self.state.browse.is_available() {
                        self.revoke_browse_actions(map_network_error(error));
                        return true;
                    }
                    false
                }
            },
            Location::DocumentGrant(document) => {
                if self.state.browse.is_available() {
                    self.revoke_browse_actions(UnavailableReason::PermissionDenied(format!(
                        "{} 仅有临时文档访问权，不能作为目录浏览",
                        document.display
                    )));
                    return true;
                }
                false
            }
        }
    }

    fn revoke_browse_actions(&mut self, reason: UnavailableReason) {
        self.state.browse.mark_unavailable(reason);
        self.state.context_menu = None;
        self.state.drop_menu = None;
        self.state.properties = None;
        self.state.property_target = None;
    }

    fn apply_fresh_network_entries(&mut self, entries: Vec<Entry>) {
        let location = self.state.browse.location().clone();
        self.state.browse.begin_refresh();
        let generation = self.state.browse.generation();
        self.state.browse.apply_result(
            generation,
            &location,
            Ok(DirectorySnapshot {
                location: location.clone(),
                entries,
                volume: None,
            }),
        );
        self.state.volume = None;
        self.state.volume_usage = None;
        self.state.properties = None;
        self.state.property_target = None;
    }

    pub fn apply_preferences(&mut self, prefs: Preferences) {
        self.state.browse.apply_preferences(prefs);
        let saved = self.state.prefs.apply(prefs);
        if !saved {
            if let Some(error) = self.state.prefs.save_error().map(str::to_string) {
                self.set_message("偏好设置未保存", error, MessageSeverity::Warning);
            }
        } else if self
            .state
            .message
            .as_ref()
            .is_some_and(|message| message.title == "偏好设置未保存")
        {
            self.state.message = None;
        }
    }

    pub fn set_view_mode(&mut self, view: ViewMode) {
        let mut prefs = self.state.prefs.preferences();
        prefs.view = view;
        self.apply_preferences(prefs);
        self.focus_after_render = Some(format!("focus:action:action.view.{}", view_action(view)));
    }

    pub fn set_sort(&mut self, sort: SortOrder) {
        let mut prefs = self.state.prefs.preferences();
        prefs.sort = sort;
        self.apply_preferences(prefs);
    }

    pub fn set_hidden(&mut self, show_hidden: bool) {
        let mut prefs = self.state.prefs.preferences();
        prefs.show_hidden = show_hidden;
        self.apply_preferences(prefs);
    }

    pub fn set_query(&mut self, query: String) {
        self.state.browse.set_query(query);
        self.state.properties = None;
        self.state.property_target = None;
    }

    pub fn clear_query(&mut self) {
        self.state.browse.clear_query();
        self.focus_after_render = Some("search-entry".to_string());
    }

    pub fn select_single(&mut self, id: EntryId) {
        self.state.browse.selection_mut().select_single(id);
    }

    pub fn toggle_select(&mut self, id: EntryId) {
        self.state.browse.selection_mut().toggle(id);
    }

    pub fn focus_item(&mut self, id: EntryId) {
        self.state.browse.selection_mut().set_focus(Some(id));
    }

    pub fn open_entry_by_id(&mut self, id: &EntryId) {
        let Some(entry) = self
            .state
            .browse
            .entries()
            .iter()
            .find(|entry| &entry.id == id)
            .cloned()
        else {
            return;
        };
        self.open_entry(entry);
    }

    fn open_entry(&mut self, entry: Entry) {
        if entry.is_directory() {
            match self.current_location() {
                Location::Local(_) => {
                    self.navigate(Location::Local(LocalLocation::new(entry.path)), true);
                }
                Location::Network(network) => {
                    let child_uri =
                        format!("{}/{}", network.uri.raw.trim_end_matches('/'), entry.name);
                    if let Ok(uri) = location::parse_network_address(&child_uri) {
                        if let Err(error) = self.open_network_location(uri) {
                            self.set_message("无法打开网络目录", error, MessageSeverity::Error);
                        }
                    }
                }
                Location::DocumentGrant(_) => {}
            }
        } else {
            self.launch_default(&entry.path);
        }
    }

    fn launch_default(&mut self, path: &Path) {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let (content_type, _) = gtk4::gio::content_type_guess(Some(name), None);
        let Some(app_info) = gtk4::gio::AppInfo::default_for_type(&content_type, false) else {
            self.set_message("无法打开", "没有找到可用的默认应用", MessageSeverity::Error);
            return;
        };
        let file = gtk4::gio::File::for_path(path);
        if let Err(error) = app_info.launch(&[file], None::<&gtk4::gio::AppLaunchContext>) {
            self.set_message(
                "无法打开",
                format!("启动应用失败：{error}"),
                MessageSeverity::Error,
            );
        }
    }

    pub fn open_with_apps_for_selected(&mut self) {
        let Some(entry) = self.selected_single_entry() else {
            return;
        };
        let entry = entry.clone();
        self.open_with_apps_for(&entry);
    }

    fn open_with_apps_for(&mut self, entry: &Entry) {
        let name = entry.name.clone();
        let path = entry.path.clone();
        let (content_type, _) = gtk4::gio::content_type_guess(Some(&name), None);
        let apps = gtk4::gio::AppInfo::all_for_type(&content_type);
        if apps.is_empty() {
            self.set_message(
                "没有可用的打开方式",
                "此文件类型没有已安装的桌面应用",
                MessageSeverity::Warning,
            );
            return;
        }
        self.state.open_with_apps = apps;
        self.state.prompt = Some(PromptState::OpenWith { path });
    }

    pub fn launch_open_with_app(&mut self, index: usize) {
        let Some(PromptState::OpenWith { path }) = self.state.prompt.clone() else {
            return;
        };
        let Some(app_info) = self.state.open_with_apps.get(index).cloned() else {
            return;
        };
        let file = gtk4::gio::File::for_path(&path);
        if let Err(error) = app_info.launch(&[file], None::<&gtk4::gio::AppLaunchContext>) {
            self.set_message(
                "无法打开",
                format!("启动应用失败：{error}"),
                MessageSeverity::Error,
            );
        }
        self.state.prompt = None;
    }

    pub fn selected_entries(&self) -> Vec<&Entry> {
        let selection = self.state.browse.selection();
        self.state
            .browse
            .entries()
            .iter()
            .filter(|entry| selection.contains(&entry.id))
            .collect()
    }

    pub fn selected_single_entry(&self) -> Option<&Entry> {
        let selected = self.selected_entries();
        if selected.len() == 1 {
            selected.first().copied()
        } else {
            None
        }
    }

    fn action_request_for(
        &self,
        entries: &[Entry],
        paste_target: Option<PathBuf>,
        terminal_dir: Option<PathBuf>,
    ) -> ActionRequest {
        let location = self.current_location();
        let local = matches!(location, Location::Local(_));
        let local_dir = location.local_path().map(|path| path.to_path_buf());
        let current_volume = local_dir
            .as_ref()
            .and_then(|path| self.state.volume_provider.volume_instance(path))
            .or_else(|| self.state.volume.clone());
        let (trash_available, trash_reason) = match current_volume {
            Some(volume) => match self.state.trash.is_available_for(&volume) {
                Ok(_) => (true, None),
                Err(error) => (false, Some(error.reason())),
            },
            None => (false, Some("当前不是本地位置".to_string())),
        };
        let traversal_dir = terminal_dir.clone().or_else(|| local_dir.clone());
        let has_traversal = match &location {
            Location::Local(_) => traversal_dir
                .as_ref()
                .is_some_and(|path| LocalFs::has_traversal(path)),
            Location::Network(_) => self.state.browse.is_available(),
            Location::DocumentGrant(_) => false,
        };
        let (can_open_terminal, terminal_reason) = match &location {
            Location::Local(_) => match traversal_dir.as_ref() {
                Some(path) if !LocalFs::is_directory(path) => {
                    (false, Some("目录已失效".to_string()))
                }
                Some(path) if !LocalFs::has_traversal(path) => {
                    (false, Some("权限不足".to_string()))
                }
                Some(_) => (true, None),
                None => (false, Some("目录已失效".to_string())),
            },
            Location::Network(_) => (false, Some("位置类型不支持".to_string())),
            Location::DocumentGrant(_) => (false, Some("位置类型不支持".to_string())),
        };
        ActionRequest {
            local,
            sources: entries.iter().map(|entry| entry.path.clone()).collect(),
            target_dir: paste_target.or_else(|| local_dir.clone()),
            clipboard_has_items: self.state.clipboard.is_some(),
            trash_available,
            trash_unavailable_reason: trash_reason,
            has_traversal,
            can_open_terminal,
            terminal_unavailable_reason: terminal_reason,
        }
    }

    fn menu_context_for(
        &self,
        entries: &[Entry],
        paste_target: Option<PathBuf>,
        terminal_dir: Option<PathBuf>,
    ) -> MenuContext {
        let request = self.action_request_for(entries, paste_target, terminal_dir);
        let fs = RealActionFs;
        MenuContext {
            actions: ActionPermissions {
                copy: evaluate(FileAction::Copy, &request, &fs),
                cut: evaluate(FileAction::Cut, &request, &fs),
                rename: evaluate(FileAction::Rename, &request, &fs),
                move_to_trash: evaluate(FileAction::MoveToTrash, &request, &fs),
                paste: evaluate(FileAction::Paste, &request, &fs),
                new_folder: evaluate(FileAction::NewFolder, &request, &fs),
                open_terminal: evaluate(FileAction::OpenTerminal, &request, &fs),
                pin_bookmark: evaluate(FileAction::PinBookmark, &request, &fs),
            },
            trash_has_selection: !self.state.trash_selected.is_empty(),
        }
    }

    pub fn context_for(&self) -> MenuContext {
        let entries: Vec<Entry> = self.selected_entries().into_iter().cloned().collect();
        let local_dir = self.current_local_dir();
        self.menu_context_for(&entries, local_dir.clone(), local_dir)
    }

    fn entry_still_matches(&self, entry: &Entry) -> bool {
        match &entry.id {
            EntryId::Local { device, inode } => LocalFs::symlink_identity(&entry.path)
                .map(|identity| identity.device == *device && identity.inode == *inode)
                .unwrap_or(false),
            EntryId::Network { uri } => entry.path.to_string_lossy() == uri.as_str(),
            EntryId::Synthetic(_) => true,
        }
    }

    pub fn open_item_menu(&mut self, id: EntryId, on_selected: bool) {
        let Some(entry) = self
            .state
            .browse
            .entries()
            .iter()
            .find(|entry| entry.id == id)
            .cloned()
        else {
            return;
        };
        let trigger_focus =
            crate::ui::collection::item_widget_name(self.state.browse.view(), &entry.id);
        let network_location = matches!(self.state.browse.location(), Location::Network(_));
        let use_selection = on_selected && self.state.browse.selection().contains(&id);
        let entries: Vec<Entry> = if use_selection {
            self.selected_entries().into_iter().cloned().collect()
        } else {
            self.select_single(entry.id.clone());
            vec![entry.clone()]
        };
        let primary = entries.first().cloned().unwrap_or_else(|| entry.clone());
        let trigger = if network_location {
            MenuTrigger::NetworkLocation {
                label: primary.name.clone(),
            }
        } else if entries.len() > 1 {
            MenuTrigger::MultiSelection {
                count: entries.len(),
            }
        } else if primary.is_directory() {
            MenuTrigger::SingleDirectory {
                name: primary.name.clone(),
            }
        } else {
            MenuTrigger::SingleFile {
                name: primary.name.clone(),
            }
        };
        let paste_into = if !network_location && entries.len() == 1 && primary.is_directory() {
            Some(primary.clone())
        } else {
            None
        };
        let paste_target = paste_into.as_ref().map(|entry| entry.path.clone());
        let terminal_dir = paste_into.as_ref().map(|entry| entry.path.clone());
        let context = self.menu_context_for(&entries, paste_target, terminal_dir);
        let model = menu_for(&trigger, &context);
        self.state.context_menu = Some(ContextMenuState {
            trigger,
            model,
            target: MenuTarget::Entries {
                entries,
                paste_into,
            },
            trigger_focus: Some(trigger_focus),
        });
        self.focus_after_render = Some("menu-first".to_string());
    }

    pub fn open_blank_menu(&mut self) {
        if self.state.mode == Mode::Trash {
            let selected: Vec<TrashEntry> = self
                .state
                .trash_entries
                .iter()
                .filter(|entry| self.state.trash_selected.contains(&entry.name))
                .cloned()
                .collect();
            let mut context = self.menu_context_for(&[], None, None);
            context.trash_has_selection = !selected.is_empty();
            let model = menu_for(&MenuTrigger::Trash, &context);
            self.state.context_menu = Some(ContextMenuState {
                trigger: MenuTrigger::Trash,
                model,
                target: MenuTarget::Trash { selected },
                trigger_focus: Some("directory-title".to_string()),
            });
            self.focus_after_render = Some("menu-first".to_string());
            return;
        }
        let location = self.state.browse.location().clone();
        let local_dir = location.local_path().map(|path| path.to_path_buf());
        let binding = local_dir
            .as_ref()
            .and_then(|path| capture_path_binding(path, self.state.volume_provider.as_ref()));
        let trigger = match &location {
            Location::Network(network) => MenuTrigger::NetworkLocation {
                label: network.uri.raw.clone(),
            },
            _ => MenuTrigger::BlankDirectory {
                name: location.display_name(Some(&self.state.home)),
            },
        };
        let context = self.menu_context_for(&[], local_dir.clone(), local_dir);
        let model = menu_for(&trigger, &context);
        let target = match &location {
            Location::Network(_) => MenuTarget::NetworkBlank {
                location: location.clone(),
            },
            _ => MenuTarget::BlankDirectory {
                location: location.clone(),
                binding,
            },
        };
        self.state.context_menu = Some(ContextMenuState {
            trigger,
            model,
            target,
            trigger_focus: Some("directory-title".to_string()),
        });
        self.focus_after_render = Some("menu-first".to_string());
    }

    pub fn open_bookmark_menu(&mut self, index: usize) {
        let Some(bookmark) = self.state.bookmarks.bookmarks().get(index).cloned() else {
            return;
        };
        let trigger = MenuTrigger::Bookmark {
            label: bookmark.label.clone(),
        };
        let model = menu_for(&trigger, &self.menu_context_for(&[], None, None));
        self.state.context_menu = Some(ContextMenuState {
            trigger,
            model,
            target: MenuTarget::Bookmark {
                index,
                location: bookmark.location,
            },
            trigger_focus: Some(format!("bookmark-{index}")),
        });
        self.focus_after_render = Some("menu-first".to_string());
    }

    pub fn close_menu(&mut self) {
        let trigger_focus = self
            .state
            .context_menu
            .as_ref()
            .and_then(|menu| menu.trigger_focus.clone());
        let sorting = self.state.sort_popover_open;
        let more_paths = self.state.more_paths_open;
        self.state.context_menu = None;
        self.state.sort_popover_open = false;
        self.state.more_paths_open = false;
        if let Some(focus) = trigger_focus {
            self.focus_after_render = Some(focus);
        } else if sorting {
            self.focus_after_render = Some("focus:action:action.sort".to_string());
        } else if more_paths {
            self.focus_after_render = Some("more-paths".to_string());
        }
    }

    pub fn run_menu_action(&mut self, action: MenuAction) {
        let menu = self.state.context_menu.take();
        let trigger_focus = menu.as_ref().and_then(|menu| menu.trigger_focus.clone());
        if let Some(menu) = &menu {
            if let Some(item) = menu.model.item(action) {
                if !item.enabled {
                    let reason = item
                        .reason
                        .clone()
                        .unwrap_or_else(|| "当前不可用".to_string());
                    self.set_message("无法执行", reason, MessageSeverity::Warning);
                    if let Some(focus) = trigger_focus {
                        self.focus_after_render = Some(focus);
                    }
                    return;
                }
            }
        }
        let target = menu.as_ref().map(|menu| menu.target.clone());
        if let Some(focus) = trigger_focus {
            self.focus_after_render = Some(focus);
        }
        match action {
            MenuAction::Open => {
                if self.state.mode == Mode::Trash {
                    return;
                }
                match &target {
                    Some(MenuTarget::Entries { entries, .. }) if entries.len() == 1 => {
                        let entry = entries[0].clone();
                        if self.entry_still_matches(&entry) {
                            self.open_entry(entry);
                        } else {
                            self.report_stale_target();
                        }
                    }
                    Some(MenuTarget::Bookmark { index, location }) => {
                        let current = self
                            .state
                            .bookmarks
                            .bookmarks()
                            .get(*index)
                            .map(|bookmark| bookmark.location.clone());
                        if current.as_ref() == Some(location) {
                            self.open_bookmark(*index);
                        } else {
                            self.set_message("书签已变化", "未打开位置", MessageSeverity::Error);
                        }
                    }
                    Some(MenuTarget::NetworkBlank {
                        location: Location::Network(network),
                    }) => {
                        if let Err(error) = self.open_network_location(network.uri.clone()) {
                            self.set_message("无法打开网络目录", error, MessageSeverity::Error);
                        }
                    }
                    None => {
                        if let Some(entry) = self.selected_single_entry().cloned() {
                            if self.entry_still_matches(&entry) {
                                self.open_entry(entry);
                            } else {
                                self.report_stale_target();
                            }
                        } else if let Some(entry) = self.focused_entry() {
                            if self.entry_still_matches(&entry) {
                                self.open_entry(entry);
                            } else {
                                self.report_stale_target();
                            }
                        }
                    }
                    _ => {}
                }
            }
            MenuAction::OpenWith => {
                if let Some(entry) = target_entries(&target)
                    .into_iter()
                    .next()
                    .or_else(|| self.selected_single_entry().cloned())
                {
                    if self.entry_still_matches(&entry) {
                        self.open_with_apps_for(&entry);
                    } else {
                        self.report_stale_target();
                    }
                }
            }
            MenuAction::Paste => match &target {
                Some(MenuTarget::Entries {
                    paste_into: Some(entry),
                    ..
                }) => {
                    if self.entry_still_matches(entry) {
                        self.paste_clipboard_to(entry.path.clone());
                    } else {
                        self.report_stale_target();
                    }
                }
                Some(MenuTarget::BlankDirectory {
                    binding: Some(binding),
                    ..
                }) => {
                    if verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                        self.paste_clipboard_to(binding.path.clone());
                    } else {
                        self.set_message(
                            "无法粘贴",
                            "目标目录已变化，未提交作业",
                            MessageSeverity::Error,
                        );
                    }
                }
                Some(MenuTarget::BlankDirectory { binding: None, .. }) => {
                    self.set_message("无法粘贴", "目标目录已失效", MessageSeverity::Error);
                }
                None => {
                    if let Some(dir) = self.current_local_dir() {
                        self.paste_clipboard_to(dir);
                    }
                }
                _ => {}
            },
            MenuAction::PinBookmark => match &target {
                Some(target) => self.pin_menu_target(target),
                None => self.pin_current_location(),
            },
            MenuAction::OpenTerminal => match &target {
                Some(MenuTarget::Entries { entries, .. })
                    if entries.len() == 1 && entries[0].is_directory() =>
                {
                    if self.entry_still_matches(&entries[0]) {
                        self.request_open_terminal_in_dir(entries[0].path.clone());
                    } else {
                        self.report_stale_target();
                    }
                }
                Some(MenuTarget::BlankDirectory {
                    binding: Some(binding),
                    ..
                }) => {
                    if verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                        self.request_open_terminal_in_dir(binding.path.clone());
                    } else {
                        self.set_message("无法在此会话打开", "目录已变", MessageSeverity::Error);
                    }
                }
                Some(MenuTarget::BlankDirectory { binding: None, .. }) => {
                    self.set_message("无法在此会话打开", "当前目录已失效", MessageSeverity::Error);
                }
                Some(MenuTarget::NetworkBlank { .. }) => {
                    self.set_message("无法在此会话打开", "位置类型不支持", MessageSeverity::Error);
                }
                None => self.request_open_terminal_for_target(),
                _ => {}
            },
            MenuAction::Cut | MenuAction::Copy => {
                let entries = if target.is_some() {
                    target_entries(&target)
                } else {
                    self.selected_entries().into_iter().cloned().collect()
                };
                if entries.is_empty() {
                    return;
                }
                if !entries.iter().all(|entry| self.entry_still_matches(entry)) {
                    self.report_stale_target();
                    return;
                }
                self.set_clipboard_for(&entries, action == MenuAction::Cut);
            }
            MenuAction::Rename => {
                let entry = target_entries(&target)
                    .into_iter()
                    .next()
                    .or_else(|| self.selected_single_entry().cloned());
                if let Some(entry) = entry {
                    if !self.entry_still_matches(&entry) {
                        self.report_stale_target();
                        return;
                    }
                    let name = entry.name.clone();
                    let path = entry.path.clone();
                    let identity = LocalFs::symlink_identity(&entry.path).ok();
                    self.state.prompt = Some(PromptState::Rename {
                        path,
                        identity,
                        name,
                        error: None,
                    });
                    self.focus_after_render = Some("dialog-entry".to_string());
                }
            }
            MenuAction::MoveToTrash => {
                let entries = if target.is_some() {
                    target_entries(&target)
                } else {
                    self.selected_entries().into_iter().cloned().collect()
                };
                if entries.is_empty() {
                    return;
                }
                if !entries.iter().all(|entry| self.entry_still_matches(entry)) {
                    self.report_stale_target();
                    return;
                }
                self.move_entries_to_trash(entries);
            }
            MenuAction::Properties => match &target {
                Some(MenuTarget::Trash { selected }) => {
                    if let Some(entry) = selected.first() {
                        self.open_properties_for_trash(entry);
                    }
                }
                Some(MenuTarget::Entries { entries, .. }) if entries.len() == 1 => {
                    let entry = entries[0].clone();
                    if self.entry_still_matches(&entry) {
                        self.open_properties_for(&entry);
                    } else {
                        self.report_stale_target();
                    }
                }
                _ => self.open_properties(),
            },
            MenuAction::NewFolder => {
                let target_dir = match &target {
                    Some(MenuTarget::BlankDirectory {
                        binding: Some(binding),
                        ..
                    }) => {
                        if verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                            Some(binding.path.clone())
                        } else {
                            self.set_message(
                                "无法新建文件夹",
                                "目录已变化，未提交",
                                MessageSeverity::Error,
                            );
                            None
                        }
                    }
                    Some(MenuTarget::BlankDirectory { binding: None, .. }) => None,
                    None => self.current_local_dir(),
                    _ => None,
                };
                if let Some(target_dir) = target_dir {
                    self.request_new_folder_in(target_dir);
                }
            }
            MenuAction::Sort => {
                self.state.sort_popover_open = true;
                self.focus_after_render = Some(format!(
                    "focus:option:{}",
                    crate::ui::render::sort_key(self.state.browse.sort())
                ));
            }
            MenuAction::ToggleHidden => {
                let next = !self.state.browse.show_hidden();
                self.set_hidden(next);
            }
            MenuAction::RemoveBookmark => {
                if let Some(MenuTarget::Bookmark { index, .. }) = &target {
                    self.remove_bookmark(*index);
                }
            }
            MenuAction::RestoreSelected => {
                if let Some(MenuTarget::Trash { selected }) = &target {
                    self.restore_trash_entries(selected);
                } else {
                    self.restore_selected_trash();
                }
            }
            MenuAction::EmptyTrash => {
                if let Some(scope) = self.state.trash_scope.clone() {
                    if !self.state.trash_entries.is_empty() {
                        self.state.prompt = Some(PromptState::EmptyTrash {
                            scope_dir: scope.trash_dir,
                            entries: self.state.trash_entries.clone(),
                        });
                        self.focus_after_render = Some("dialog-cancel".to_string());
                    }
                }
            }
        }
    }

    fn report_stale_target(&mut self) {
        self.set_message(
            "对象已变化",
            "未对同名替代对象执行操作",
            MessageSeverity::Error,
        );
        self.refresh();
    }

    pub fn focused_entry(&self) -> Option<Entry> {
        let focus = self.state.browse.selection().focus()?;
        self.state
            .browse
            .entries()
            .iter()
            .find(|entry| &entry.id == focus)
            .cloned()
    }

    fn set_clipboard_for(&mut self, entries: &[Entry], cut: bool) {
        let sources: Vec<PathBuf> = entries.iter().map(|entry| entry.path.clone()).collect();
        if sources.is_empty() {
            return;
        }
        self.state.clipboard = Some(ClipboardState { sources, cut });
    }

    fn paste_clipboard_to(&mut self, target_dir: PathBuf) {
        let Some(clipboard) = self.state.clipboard.clone() else {
            self.set_message("无法粘贴", "剪贴板为空", MessageSeverity::Warning);
            return;
        };
        if !LocalFs::is_directory(&target_dir) {
            self.set_message("无法粘贴", "目标目录已失效", MessageSeverity::Error);
            return;
        }
        if !LocalFs::can_write_dir(&target_dir) {
            self.set_message("无法粘贴", "目标目录不可写", MessageSeverity::Error);
            return;
        }
        let kind = if clipboard.cut {
            JobKind::Move
        } else {
            JobKind::Copy
        };
        self.submit_job(kind, clipboard.sources, target_dir);
    }

    pub fn pin_current_location(&mut self) {
        let current = self.current_location();
        let (location, label, has_traversal) = match &current {
            Location::Local(_) => {
                if let Some(entry) = self
                    .selected_single_entry()
                    .filter(|entry| entry.is_directory())
                {
                    (
                        Location::Local(LocalLocation::new(entry.path.clone())),
                        entry.name.clone(),
                        LocalFs::has_traversal(&entry.path),
                    )
                } else {
                    let label = current.display_name(Some(&self.state.home));
                    let has_traversal = current.local_path().is_some_and(LocalFs::has_traversal);
                    (current.clone(), label, has_traversal)
                }
            }
            Location::Network(_) => {
                let selected = self
                    .selected_single_entry()
                    .filter(|entry| entry.is_directory())
                    .and_then(|entry| match &entry.id {
                        EntryId::Network { uri } => {
                            location::parse_network_address(uri).ok().map(|uri| {
                                (
                                    Location::Network(NetworkLocation { uri }),
                                    entry.name.clone(),
                                )
                            })
                        }
                        _ => None,
                    });
                match selected {
                    Some((location, label)) => (location, label, true),
                    None => (
                        current.clone(),
                        current.display_name(Some(&self.state.home)),
                        self.state.browse.is_available(),
                    ),
                }
            }
            Location::DocumentGrant(_) => (
                current.clone(),
                current.display_name(Some(&self.state.home)),
                false,
            ),
        };
        self.pin_location(location, label, has_traversal);
    }

    fn pin_location(&mut self, location: Location, label: String, has_traversal: bool) {
        match self.state.bookmarks.pin(location, label, has_traversal) {
            Ok(()) => {
                if let Some(error) = self.state.bookmarks.last_error() {
                    self.set_message("书签保存失败", error.to_string(), MessageSeverity::Error);
                }
            }
            Err(error) => {
                self.set_message("无法固定到书签", error.reason(), MessageSeverity::Error)
            }
        }
    }

    fn pin_menu_target(&mut self, target: &MenuTarget) {
        match target {
            MenuTarget::Entries { entries, .. } if entries.len() == 1 => {
                let entry = &entries[0];
                if entry.is_directory() {
                    if !self.entry_still_matches(entry) {
                        self.report_stale_target();
                        return;
                    }
                    let location = match self.state.browse.location() {
                        Location::Network(_) => match &entry.id {
                            EntryId::Network { uri } => location::parse_network_address(uri)
                                .ok()
                                .map(|uri| Location::Network(NetworkLocation { uri })),
                            _ => None,
                        },
                        _ => Some(Location::Local(LocalLocation::new(entry.path.clone()))),
                    };
                    if let Some(location) = location {
                        let has_traversal = match &location {
                            Location::Local(local) => LocalFs::has_traversal(&local.path),
                            Location::Network(_) => self.state.browse.is_available(),
                            Location::DocumentGrant(_) => false,
                        };
                        self.pin_location(location, entry.name.clone(), has_traversal);
                    }
                } else {
                    self.pin_current_location();
                }
            }
            MenuTarget::BlankDirectory { location, binding } => {
                if let Some(binding) = binding {
                    if !verify_path_binding(binding, self.state.volume_provider.as_ref()) {
                        self.set_message("对象已变化", "未固定到书签", MessageSeverity::Error);
                        return;
                    }
                }
                let label = location.display_name(Some(&self.state.home));
                let has_traversal = location.local_path().is_some_and(LocalFs::has_traversal);
                self.pin_location(location.clone(), label, has_traversal);
            }
            MenuTarget::NetworkBlank { location } => {
                let label = location.display_name(Some(&self.state.home));
                let has_traversal = self.state.browse.is_available();
                self.pin_location(location.clone(), label, has_traversal);
            }
            _ => {}
        }
    }

    pub fn open_bookmark(&mut self, index: usize) {
        let Some(bookmark) = self.state.bookmarks.bookmarks().get(index).cloned() else {
            return;
        };
        match &bookmark.location {
            Location::Local(local) => {
                if !LocalFs::is_directory(&local.path) {
                    self.set_message(
                        "无法打开书签",
                        format!("{} 已失效或不存在", local.path.display()),
                        MessageSeverity::Error,
                    );
                    return;
                }
                if !LocalFs::can_read_dir(&local.path) {
                    self.set_message(
                        "无法打开书签",
                        "当前用户没有该目录的访问权限",
                        MessageSeverity::Error,
                    );
                    return;
                }
                self.navigate(bookmark.location.clone(), true);
            }
            Location::Network(network) => {
                if let Err(error) = self.open_network_location(network.uri.clone()) {
                    self.set_message("无法打开书签", error, MessageSeverity::Error);
                }
            }
            Location::DocumentGrant(_) => {
                self.set_message(
                    "无法打开书签",
                    "位置类型不支持书签导航",
                    MessageSeverity::Error,
                );
            }
        }
    }

    pub fn remove_bookmark(&mut self, index: usize) {
        if let Err(error) = self.state.bookmarks.remove(index) {
            self.set_message("书签保存失败", error.reason(), MessageSeverity::Error);
        } else if let Some(error) = self.state.bookmarks.last_error() {
            self.set_message("书签保存失败", error.to_string(), MessageSeverity::Error);
        }
    }

    pub fn start_edit_address(&mut self) {
        if self.state.mode == Mode::Trash || self.state.network_panel.is_some() {
            return;
        }
        let text = self
            .state
            .browse
            .location()
            .display_path(Some(&self.state.home));
        self.state.editing_address = Some(AddressEdit { text, error: None });
        self.focus_after_render = Some("address-entry".to_string());
    }

    pub fn cancel_edit_address(&mut self) {
        self.state.editing_address = None;
        self.focus_after_render = Some("edit-address".to_string());
    }

    pub fn submit_address(&mut self, text: String) {
        match location::parse_address(&text) {
            Ok(location::AddressTarget::Local(path)) => {
                if !path.exists() {
                    self.set_address_error("目录不存在或所在卷已卸载");
                    return;
                }
                if !LocalFs::is_directory(&path) {
                    self.set_address_error("该地址不是目录");
                    return;
                }
                if !LocalFs::can_read_dir(&path) {
                    self.set_address_error("权限不足，无法访问该目录");
                    return;
                }
                self.state.editing_address = None;
                self.navigate(Location::Local(LocalLocation::new(path)), true);
            }
            Ok(location::AddressTarget::Network(uri)) => match self.open_network_location(uri) {
                Ok(()) => {
                    self.state.editing_address = None;
                }
                Err(error) => self.set_address_error(&error),
            },
            Err(error) => self.set_address_error(&error.reason()),
        }
    }

    fn set_address_error(&mut self, reason: &str) {
        if let Some(edit) = &mut self.state.editing_address {
            edit.error = Some(reason.to_string());
        }
        self.focus_after_render = Some("address-entry".to_string());
    }

    pub fn move_selection_to_trash(&mut self) {
        let entries: Vec<Entry> = self.selected_entries().into_iter().cloned().collect();
        self.move_entries_to_trash(entries);
    }

    fn move_entries_to_trash(&mut self, entries: Vec<Entry>) {
        if entries.is_empty() {
            return;
        }
        let Some(volume) = self.current_volume() else {
            self.set_message(
                "无法移入回收站",
                "当前不是可识别的本地卷",
                MessageSeverity::Error,
            );
            return;
        };
        let mut moved = 0usize;
        let mut failures = Vec::new();
        for entry in entries {
            if !self.entry_still_matches(&entry) {
                failures.push(format!("{}：对象已变化，未移入回收站", entry.name));
                continue;
            }
            match self.state.trash.move_to_trash(&entry.path, &volume) {
                Ok(_) => moved += 1,
                Err(error) => failures.push(format!("{}：{}", entry.name, error.reason())),
            }
        }
        if failures.is_empty() {
            self.set_message(
                "已移入回收站",
                format!("{moved} 项已移入回收站"),
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "部分项目移入回收站失败",
                format!("已移入 {moved} 项；{}", failures.join("；")),
                MessageSeverity::Error,
            );
        }
        self.refresh();
    }

    pub fn restore_selected_trash(&mut self) {
        let selected: Vec<TrashEntry> = self
            .state
            .trash_entries
            .iter()
            .filter(|entry| self.state.trash_selected.contains(&entry.name))
            .cloned()
            .collect();
        self.restore_trash_entries(&selected);
    }

    fn restore_trash_entries(&mut self, selected: &[TrashEntry]) {
        if selected.is_empty() {
            self.set_message(
                "恢复选中项",
                "请先选择要恢复的回收站项目",
                MessageSeverity::Warning,
            );
            return;
        }
        let mut restored = 0usize;
        let mut failures = Vec::new();
        for entry in selected {
            match self.state.trash.restore(entry) {
                Ok(TrashItemResult::Restored { .. }) => restored += 1,
                Ok(TrashItemResult::Removed { name }) => {
                    failures.push(format!("{name}：对象已移除，未恢复"))
                }
                Ok(TrashItemResult::Failed { name, reason }) => {
                    failures.push(format!("{name}：{reason}"))
                }
                Err(error) => failures.push(format!("{}：{}", entry.name, error.reason())),
            }
        }
        if failures.is_empty() {
            self.set_message(
                "已恢复",
                format!("已恢复 {restored} 项"),
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "部分项目恢复失败",
                format!("已恢复 {restored} 项；{}", failures.join("；")),
                MessageSeverity::Error,
            );
        }
        self.reload_trash();
    }

    pub fn confirm_empty_trash(&mut self) {
        let (scope_dir, entries) = match self.state.prompt.clone() {
            Some(PromptState::EmptyTrash { scope_dir, entries }) => (scope_dir, entries),
            _ => {
                let Some(scope) = self.state.trash_scope.clone() else {
                    self.state.prompt = None;
                    self.set_message(
                        "回收站不可用",
                        "当前没有可操作的回收站范围",
                        MessageSeverity::Error,
                    );
                    return;
                };
                (scope.trash_dir, self.state.trash_entries.clone())
            }
        };
        if scope_dir.as_os_str().is_empty() {
            self.state.prompt = None;
            self.set_message(
                "回收站不可用",
                "当前没有可操作的回收站范围",
                MessageSeverity::Error,
            );
            return;
        }
        let results = self.state.trash.empty_in_scope(&entries, &scope_dir);
        let failures: Vec<String> = results
            .into_iter()
            .filter_map(|result| match result {
                TrashItemResult::Failed { name, reason } => Some(format!("{name}：{reason}")),
                _ => None,
            })
            .collect();
        self.state.prompt = None;
        if failures.is_empty() {
            self.set_message(
                "回收站已清空",
                "当前回收站项目已移除",
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "清空回收站部分失败",
                failures.join("；"),
                MessageSeverity::Error,
            );
        }
        self.reload_trash();
    }

    fn request_new_folder_in(&mut self, target_dir: PathBuf) {
        self.state.prompt = Some(PromptState::NewFolder {
            target_dir,
            name: String::new(),
            error: None,
        });
        self.focus_after_render = Some("dialog-entry".to_string());
    }

    pub fn confirm_new_folder(&mut self, name: String) {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.contains('/') {
            if let Some(PromptState::NewFolder { error, .. }) = &mut self.state.prompt {
                *error = Some("请输入有效的文件夹名称".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let Some(PromptState::NewFolder { target_dir, .. }) = self.state.prompt.clone() else {
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        };
        if !LocalFs::is_directory(&target_dir) || !LocalFs::can_write_dir(&target_dir) {
            if let Some(PromptState::NewFolder { error, .. }) = &mut self.state.prompt {
                *error = Some("目标目录已失效或不可写".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let target = target_dir.join(trimmed);
        if target.exists() {
            if let Some(PromptState::NewFolder { error, .. }) = &mut self.state.prompt {
                *error = Some("同名项已存在，未覆盖".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        match std::fs::create_dir(&target) {
            Ok(()) => {
                self.state.prompt = None;
                self.refresh();
                self.set_message(
                    "已新建文件夹",
                    trimmed.to_string(),
                    MessageSeverity::Success,
                );
            }
            Err(error) => {
                if let Some(PromptState::NewFolder { error: slot, .. }) = &mut self.state.prompt {
                    *slot = Some(format!("无法新建文件夹：{error}"));
                }
                self.focus_after_render = Some("dialog-entry".to_string());
            }
        }
    }

    pub fn confirm_rename(&mut self, name: String) {
        let trimmed = name.trim();
        let Some(PromptState::Rename { path, identity, .. }) = self.state.prompt.clone() else {
            return;
        };
        if trimmed.is_empty() || trimmed.contains('/') {
            if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                *error = Some("请输入有效的名称".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let Some(parent) = path.parent() else {
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        };
        if let Some(expected) = identity {
            let current = LocalFs::symlink_identity(&path).ok();
            if current != Some(expected) {
                if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                    *error = Some("对象已变化，未重命名".to_string());
                }
                self.focus_after_render = Some("dialog-entry".to_string());
                return;
            }
        }
        if !LocalFs::can_remove_entry(&path) || !LocalFs::can_write_dir(parent) {
            if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                *error = Some("没有修改所在目录的权限".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        let target = parent.join(trimmed);
        if target == path {
            self.state.prompt = None;
            return;
        }
        if target.exists() {
            if let Some(PromptState::Rename { error, .. }) = &mut self.state.prompt {
                *error = Some("同名项已存在，未覆盖".to_string());
            }
            self.focus_after_render = Some("dialog-entry".to_string());
            return;
        }
        match std::fs::rename(&path, &target) {
            Ok(()) => {
                self.state.prompt = None;
                self.refresh();
                self.set_message("已重命名", trimmed.to_string(), MessageSeverity::Success);
            }
            Err(error) => {
                if let Some(PromptState::Rename { error: slot, .. }) = &mut self.state.prompt {
                    *slot = Some(format!("无法重命名：{error}"));
                }
                self.focus_after_render = Some("dialog-entry".to_string());
            }
        }
    }

    pub fn open_properties(&mut self) {
        if self.state.mode == Mode::Trash {
            let Some(entry) = self
                .state
                .trash_entries
                .iter()
                .find(|entry| self.state.trash_selected.contains(&entry.name))
                .cloned()
            else {
                return;
            };
            self.open_properties_for_trash(&entry);
            return;
        }
        let Some(entry) = self.selected_single_entry().cloned() else {
            self.set_message("属性", "请选择一个项目以查看属性", MessageSeverity::Warning);
            return;
        };
        if !self.entry_still_matches(&entry) {
            self.report_stale_target();
            return;
        }
        self.open_properties_for(&entry);
    }

    fn open_properties_for_trash(&mut self, entry: &TrashEntry) {
        let rows = vec![
            PropertyRow {
                label: "名称",
                value: FieldValue::Available(entry.name.clone()),
            },
            PropertyRow {
                label: "所在位置",
                value: FieldValue::Available("回收站".to_string()),
            },
            PropertyRow {
                label: "类型",
                value: FieldValue::Available("回收站项目".to_string()),
            },
            PropertyRow {
                label: "原位置",
                value: FieldValue::Available(entry.original_path.display().to_string()),
            },
            PropertyRow {
                label: "删除时间",
                value: FieldValue::Available(entry.deletion_date.clone()),
            },
        ];
        self.state.properties = Some(Ok(PropertySnapshot { rows }));
        self.state.property_target = Some(entry.trash_path.clone());
        self.state.show_properties = true;
        if self.state.narrow {
            self.state.show_sidebar = false;
        }
    }

    fn open_properties_for(&mut self, entry: &Entry) {
        let location_display = match self.current_location() {
            Location::Network(network) => network.uri.raw.clone(),
            _ => self.current_location().display_path(Some(&self.state.home)),
        };
        let snapshot = if matches!(self.current_location(), Location::Network(_))
            || entry.path.starts_with("smb://")
            || entry.path.starts_with("sftp://")
        {
            Ok(PropertySnapshot {
                rows: vec![
                    PropertyRow {
                        label: "名称",
                        value: FieldValue::Available(entry.name.clone()),
                    },
                    PropertyRow {
                        label: "所在位置",
                        value: FieldValue::Available(location_display.clone()),
                    },
                    PropertyRow {
                        label: "类型",
                        value: FieldValue::Available(entry.type_label()),
                    },
                    PropertyRow {
                        label: "修改时间",
                        value: FieldValue::Unavailable("网络位置未提供".to_string()),
                    },
                    PropertyRow {
                        label: "大小",
                        value: match entry.size {
                            Some(size) => FieldValue::Available(format_size_optional(Some(size))),
                            None => FieldValue::Unavailable("大小不可读取".to_string()),
                        },
                    },
                ],
            })
        } else {
            read_properties(&entry.path, &location_display, &RealMetadataSource)
                .map_err(|error| error.reason())
        };
        self.state.properties = Some(snapshot);
        self.state.property_target = Some(entry.path.clone());
        self.state.show_properties = true;
        if self.state.narrow {
            self.state.show_sidebar = false;
        }
        self.refresh_properties_if_open();
    }

    fn refresh_properties_if_open(&mut self) {
        let Some(target) = self.state.property_target.clone() else {
            return;
        };
        if self.state.mode == Mode::Trash || self.state.properties.is_none() {
            return;
        }
        if self.current_local_dir().is_none() || !target.is_absolute() {
            return;
        }
        let location_display = self.current_location().display_path(Some(&self.state.home));
        let snapshot = read_properties(&target, &location_display, &RealMetadataSource)
            .map_err(|error| error.reason());
        self.state.properties = Some(snapshot);
    }

    pub fn close_properties(&mut self) {
        self.state.properties = None;
        self.state.property_target = None;
        self.state.show_properties = false;
    }

    pub fn request_open_terminal_for_target(&mut self) {
        let target = if let Some(entry) = self.selected_single_entry() {
            if entry.is_directory() {
                Some(entry.path.clone())
            } else {
                self.current_local_dir()
            }
        } else {
            self.current_local_dir()
        };
        let Some(dir) = target else {
            self.set_message(
                "无法在此会话打开",
                "当前没有可核实的本地目录",
                MessageSeverity::Error,
            );
            return;
        };
        self.request_open_terminal_in_dir(dir);
    }

    fn request_open_terminal_in_dir(&mut self, dir: PathBuf) {
        let location = Location::Local(LocalLocation::new(dir));
        self.request_open_terminal(&location);
    }

    pub fn request_open_terminal(&mut self, location: &Location) {
        let Some(context) = self.state.handoff_context.clone() else {
            self.set_message(
                "无法在此会话打开",
                "未核实当前登录与窗口，未打开终端",
                MessageSeverity::Error,
            );
            return;
        };
        let request_id = RequestId(format!("req-{}", self.state.request_counter + 1));
        let display = Some(location.display_name(Some(&self.state.home)));
        match build_handoff_request(&context, request_id, location, display, &RealHandoffFs) {
            Ok(request) => {
                if self.state.handoff.active_matches(&request) {
                    self.state
                        .handoff
                        .refresh(self.state.handoff_session.as_ref());
                    self.state.handoff_visible = true;
                    return;
                }
                self.state.request_counter += 1;
                let stage = self
                    .state
                    .handoff
                    .begin(request, self.state.handoff_session.as_ref());
                self.state.handoff_visible = true;
                if let HandoffStage::Failed(reason) = stage {
                    self.set_message(
                        reason.label(),
                        "未打开终端，也不会改用主目录",
                        MessageSeverity::Error,
                    );
                }
            }
            Err(rejection) => {
                self.set_message(
                    rejection.label(),
                    "未打开终端，也不会改用主目录",
                    MessageSeverity::Error,
                );
            }
        }
    }

    pub fn handoff_cancel(&mut self) {
        self.state
            .handoff
            .cancel(self.state.handoff_session.as_ref());
    }

    pub fn handoff_refresh(&mut self) {
        self.state
            .handoff
            .refresh(self.state.handoff_session.as_ref());
    }

    pub fn handoff_dismiss(&mut self) {
        self.state.handoff.dismiss_feedback();
        self.state.handoff_visible = false;
    }

    pub fn submit_job(&mut self, kind: JobKind, sources: Vec<PathBuf>, target_dir: PathBuf) {
        let id = self.state.next_job_id;
        self.state.next_job_id += 1;
        let job = preflight(
            id,
            JobRequest {
                kind,
                sources,
                target_dir,
            },
            &RealJobFs,
        );
        let index = self.state.jobs.len();
        self.state.jobs.push(job.clone());
        match job.phase {
            JobPhase::Rejected => {
                self.set_message(
                    "作业未开始",
                    job.error.unwrap_or_else(|| "目标无效".to_string()),
                    MessageSeverity::Error,
                );
            }
            JobPhase::AwaitingConflict => {
                self.state.prompt = Some(PromptState::Conflict { job_index: index });
            }
            JobPhase::Running => {
                self.start_job(index);
            }
            JobPhase::Finished => {
                if job.failed_count() > 0 {
                    self.set_message("作业未执行", job.summary(), MessageSeverity::Error);
                }
            }
            JobPhase::Cancelled => {}
        }
    }

    fn start_job(&mut self, index: usize) {
        if self.state.active_jobs.contains_job(index) {
            return;
        }
        let Some(job) = self.state.jobs.get(index).cloned() else {
            return;
        };
        let cancel = CancelToken::new();
        let cancel_thread = cancel.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut current = job;
            run_job(&mut current, &RealJobFs, &cancel_thread, &mut |snapshot| {
                let _ = sender.send(snapshot.clone());
            });
            let _ = sender.send(current);
        });
        self.state.active_jobs.push(ActiveJobRun {
            job_index: index,
            cancel,
            receiver,
        });
        self.state.show_jobs = true;
    }

    pub fn resolve_conflict(&mut self, choice: ConflictChoice) {
        let Some(PromptState::Conflict { job_index }) = self.state.prompt.clone() else {
            return;
        };
        let Some(job) = self.state.jobs.get_mut(job_index) else {
            self.state.prompt = None;
            return;
        };
        if let Err(error) = resolve_all(job, choice, &RealJobFs) {
            self.set_message("冲突处理失败", error, MessageSeverity::Error);
            self.state.prompt = None;
            return;
        }
        self.state.prompt = None;
        if choice == ConflictChoice::Cancel {
            self.set_message("已取消", "未改动任何文件", MessageSeverity::Info);
        } else {
            self.start_job(job_index);
        }
    }

    pub fn cancel_job(&mut self, index: usize) {
        self.state.active_jobs.cancel_job(index);
    }

    pub fn begin_window_close(&mut self) -> bool {
        if self.state.active_jobs.is_empty() {
            return true;
        }
        self.state.active_jobs.cancel_all();
        self.state.closing = true;
        false
    }

    pub fn undo_job(&mut self, index: usize) {
        let Some(job) = self.state.jobs.get(index) else {
            return;
        };
        let results = undo_job(job, &RealJobFs);
        let undone = results
            .iter()
            .filter(|result| matches!(result, UndoResult::Undone { .. }))
            .count();
        let refusals: Vec<String> = results
            .iter()
            .filter_map(|result| match result {
                UndoResult::Refused { reason, .. } => Some(reason.clone()),
                _ => None,
            })
            .collect();
        if refusals.is_empty() {
            self.set_message(
                "已撤销",
                format!("已撤销 {undone} 项"),
                MessageSeverity::Success,
            );
        } else {
            self.set_message(
                "部分撤销未执行",
                format!("已撤销 {undone} 项；{}", refusals.join("；")),
                MessageSeverity::Warning,
            );
        }
        self.refresh();
    }

    pub fn poll_active_jobs(&mut self) -> bool {
        let result = self.state.active_jobs.poll(&mut self.state.jobs);
        let mut changed = result.changed;
        for index in result.finished_indices {
            if let Some(job) = self.state.jobs.get(index).cloned() {
                let summary = job.summary();
                if job.phase == JobPhase::Cancelled {
                    self.set_message("作业已取消", summary, MessageSeverity::Warning);
                } else if job.is_partial() || job.failed_count() > 0 {
                    self.set_message("作业部分完成", summary, MessageSeverity::Warning);
                } else {
                    self.set_message(
                        &format!("{}完成", job.kind.label()),
                        summary,
                        MessageSeverity::Success,
                    );
                }
            }
            if self
                .state
                .jobs
                .get(index)
                .is_some_and(|job| job.kind == JobKind::Move)
                && self.state.clipboard.as_ref().is_some_and(|clip| clip.cut)
            {
                self.state.clipboard = None;
            }
            self.refresh();
            changed = true;
        }
        changed
    }

    pub fn begin_drop(&mut self, sources: Vec<PathBuf>, target_dir: PathBuf) {
        let target_display = location::display_path(&target_dir, Some(&self.state.home));
        match evaluate_drop(&sources, &target_dir, &target_display, &DisplayDropFs) {
            Ok(model) => {
                let source_bindings: Option<Vec<PathBinding>> = sources
                    .iter()
                    .map(|path| capture_path_binding(path, self.state.volume_provider.as_ref()))
                    .collect();
                let target_binding =
                    capture_path_binding(&target_dir, self.state.volume_provider.as_ref());
                match (source_bindings, target_binding) {
                    (Some(source_bindings), Some(target_binding)) => {
                        self.state.drop_menu = Some(DropMenuState {
                            sources,
                            target_dir,
                            model,
                            source_bindings,
                            target_binding,
                        });
                    }
                    _ => {
                        self.set_message(
                            "无法拖放到此处",
                            "无法核实源或目标对象身份",
                            MessageSeverity::Error,
                        );
                    }
                }
            }
            Err(rejection) => {
                self.set_message("无法拖放到此处", rejection.reason(), MessageSeverity::Error);
            }
        }
    }

    pub fn choose_drop_option(&mut self, option: DropOption) {
        let Some(drop) = self.state.drop_menu.clone() else {
            return;
        };
        self.state.drop_menu = None;
        if option == DropOption::Cancel {
            return;
        }
        if let Err(reason) = verify_drop_binding(&drop, option, self.state.volume_provider.as_ref())
        {
            self.set_message("拖放已失效", reason, MessageSeverity::Error);
            return;
        }
        match option {
            DropOption::CopyHere => self.submit_job(JobKind::Copy, drop.sources, drop.target_dir),
            DropOption::MoveHere => self.submit_job(JobKind::Move, drop.sources, drop.target_dir),
            DropOption::Cancel => {}
        }
    }

    pub fn dismiss_message(&mut self) {
        self.state.message = None;
    }

    pub fn toggle_sidebar(&mut self) {
        self.state.show_sidebar = !self.state.show_sidebar;
        if self.state.narrow && self.state.show_sidebar {
            self.state.show_properties = false;
        }
    }

    pub fn toggle_properties(&mut self) {
        self.state.show_properties = !self.state.show_properties;
        if self.state.narrow && self.state.show_properties {
            self.state.show_sidebar = false;
        }
    }

    pub fn toggle_jobs(&mut self) {
        self.state.show_jobs = !self.state.show_jobs;
    }

    pub fn cancel_prompt_or_drop(&mut self) -> bool {
        if let Some(PromptState::Conflict { .. }) = self.state.prompt {
            self.resolve_conflict(ConflictChoice::Cancel);
            return true;
        }
        if self.state.prompt.take().is_some() {
            self.focus_after_render = Some("directory-title".to_string());
            return true;
        }
        if self.state.drop_menu.take().is_some() {
            self.focus_after_render = Some("directory-title".to_string());
            return true;
        }
        false
    }
}

fn map_network_error(error: NetworkError) -> UnavailableReason {
    let title = error.title();
    match error {
        NetworkError::InvalidAddress(detail) => UnavailableReason::InvalidAddress(detail),
        NetworkError::NotADirectory(detail) => UnavailableReason::NotADirectory(detail),
        NetworkError::NoProvider(detail)
        | NetworkError::AccessDenied(detail)
        | NetworkError::Disconnected(detail) => {
            UnavailableReason::NetworkUnavailable(format!("{title}：{detail}"))
        }
    }
}

fn network_entry_fingerprint(entries: &[Entry]) -> Vec<(String, EntryKind, Option<u64>, bool)> {
    entries
        .iter()
        .map(|entry| (entry.name.clone(), entry.kind, entry.size, entry.symlink))
        .collect()
}

fn target_entries(target: &Option<MenuTarget>) -> Vec<Entry> {
    match target {
        Some(MenuTarget::Entries { entries, .. }) => entries.clone(),
        _ => Vec::new(),
    }
}

fn capture_path_binding(path: &Path, provider: &dyn VolumeProvider) -> Option<PathBinding> {
    let identity = LocalFs::symlink_identity(path).ok()?;
    let volume = provider.volume_instance(path)?;
    Some(PathBinding {
        path: path.to_path_buf(),
        identity,
        volume,
    })
}

fn verify_path_binding(binding: &PathBinding, provider: &dyn VolumeProvider) -> bool {
    let identity = LocalFs::symlink_identity(&binding.path).ok();
    let volume = provider.volume_instance(&binding.path);
    identity == Some(binding.identity) && volume == Some(binding.volume.clone())
}

fn verify_drop_binding(
    drop: &DropMenuState,
    option: DropOption,
    provider: &dyn VolumeProvider,
) -> Result<(), String> {
    if let Some(state) = drop
        .model
        .options
        .iter()
        .find(|state| state.option == option)
    {
        if !state.enabled {
            return Err(state
                .reason
                .clone()
                .unwrap_or_else(|| "该动作不可用".to_string()));
        }
    }
    if !LocalFs::is_directory(&drop.target_dir)
        || !verify_path_binding(&drop.target_binding, provider)
    {
        return Err("目标目录已变化，未提交作业".to_string());
    }
    if !LocalFs::can_write_dir(&drop.target_dir) {
        return Err("目标目录不可写".to_string());
    }
    for source in &drop.source_bindings {
        if !verify_path_binding(source, provider) {
            return Err(format!(
                "源对象 {} 已变化，未提交作业",
                source.path.display()
            ));
        }
        let readable = if LocalFs::is_directory(&source.path) {
            LocalFs::can_read_dir(&source.path)
        } else {
            LocalFs::can_read_file(&source.path)
        };
        if !readable {
            return Err(format!("源对象 {} 不可读", source.path.display()));
        }
        if option == DropOption::MoveHere && !LocalFs::can_remove_entry(&source.path) {
            return Err(format!("不能移除源对象 {}", source.path.display()));
        }
    }
    Ok(())
}

pub fn view_action(view: ViewMode) -> &'static str {
    match view {
        ViewMode::List => "list",
        ViewMode::Grid => "grid",
    }
}

pub fn entry_from_trash(entry: &TrashEntry) -> Entry {
    Entry {
        id: EntryId::Synthetic(format!("trash:{}", entry.name)),
        name: entry.name.clone(),
        path: entry.trash_path.clone(),
        kind: EntryKind::File,
        size: None,
        modified: None,
        hidden: false,
        symlink: false,
    }
}

pub fn build_app(options: &UiOptions, application: Option<&Application>) -> SharedApp {
    theme::install_css();
    let state = AppState::new(options);
    let window = ApplicationWindow::builder()
        .title("文件")
        .default_width(options.width)
        .default_height(options.height)
        .build();
    if let Some(application) = application {
        window.set_application(Some(application));
    }
    window.add_css_class("files-window");

    let titlebar = HeaderBar::new();
    titlebar.add_css_class("files-titlebar");
    titlebar.set_show_title_buttons(true);
    titlebar.set_decoration_layout(Some(":minimize,maximize,close"));
    let titlebar_heading = GtkBox::new(Orientation::Horizontal, 0);
    titlebar_heading.set_focusable(true);
    titlebar_heading.set_widget_name("titlebar-title");
    titlebar_heading.add_css_class("files-titlebar-heading");
    titlebar_heading.set_accessible_role(gtk4::AccessibleRole::Heading);
    let titlebar_start = GtkBox::new(Orientation::Horizontal, 8);
    let titlebar_icon = Image::from_icon_name("folder-symbolic");
    titlebar_icon.set_pixel_size(18);
    titlebar_icon.add_css_class("files-titlebar-icon");
    titlebar_start.append(&titlebar_icon);
    let titlebar_title = Label::new(Some("文件"));
    titlebar_title.add_css_class("files-titlebar-title");
    titlebar_title.set_xalign(0.0);
    titlebar_heading.append(&titlebar_title);
    titlebar_start.append(&titlebar_heading);
    titlebar.pack_start(&titlebar_start);
    titlebar.set_title_widget(Some(&GtkBox::new(Orientation::Horizontal, 0)));
    window.set_titlebar(Some(&titlebar));

    let root = GtkBox::new(Orientation::Vertical, 0);
    root.add_css_class("files-content");
    if state.narrow {
        root.add_css_class("files-narrow");
    }
    let title = GtkBox::new(Orientation::Vertical, 2);
    title.add_css_class("files-header");
    title.set_visible(false);
    let nav_row = GtkBox::new(Orientation::Horizontal, 8);
    nav_row.add_css_class("files-navrow");
    let path_bar = GtkBox::new(Orientation::Horizontal, 4);
    path_bar.add_css_class("files-pathbar");
    let search_bar = GtkBox::new(Orientation::Horizontal, 8);
    search_bar.add_css_class("files-searchbar");
    nav_row.append(&path_bar);
    nav_row.append(&search_bar);
    let command_bar = GtkBox::new(Orientation::Horizontal, 6);
    command_bar.add_css_class("files-commandbar");
    let body = GtkBox::new(Orientation::Horizontal, 0);
    body.set_vexpand(true);
    let sidebar = GtkBox::new(Orientation::Vertical, 4);
    sidebar.add_css_class("files-sidebar");
    let center = GtkBox::new(Orientation::Vertical, 4);
    center.add_css_class("files-center");
    center.set_hexpand(true);
    center.set_vexpand(true);
    let properties = GtkBox::new(Orientation::Vertical, 6);
    properties.add_css_class("files-properties");
    let feedback = GtkBox::new(Orientation::Horizontal, 6);
    let handoff_bar = GtkBox::new(Orientation::Horizontal, 6);
    output_status_padding(&handoff_bar);
    let status_bar = GtkBox::new(Orientation::Horizontal, 12);
    status_bar.add_css_class("files-statusbar");

    root.append(&title);
    root.append(&nav_row);
    root.append(&command_bar);
    root.append(&body);
    root.append(&feedback);
    root.append(&handoff_bar);
    root.append(&status_bar);
    window.set_child(Some(&root));

    let ui = WindowUi {
        root,
        titlebar_heading,
        titlebar_title,
        title,
        nav_row,
        path_bar,
        search_bar,
        command_bar,
        body,
        sidebar,
        center,
        properties,
        feedback,
        handoff_bar,
        status_bar,
    };
    let app = Rc::new(RefCell::new(App {
        state,
        window: window.clone(),
        ui,
        bindings: HashMap::new(),
        bar_views: Vec::new(),
        body_views: Vec::new(),
        dialog_views: Vec::new(),
        dialog_window: None,
        dialog_kind: None,
        jobs_window: None,
        context_popover: None,
        auxiliary_popover: None,
        menu_generation: 0,
        focus_after_render: None,
        exit_after_ms: options.exit_after_ms,
    }));

    install_timers(&app);
    install_key_controller(&app);
    install_window_handlers(&app);

    {
        let initial = options
            .initial_path
            .clone()
            .unwrap_or_else(|| app.borrow().state.home.clone());
        let mut guard = app.borrow_mut();
        guard.navigate(Location::Local(LocalLocation::new(initial)), true);
        if let Some(demo) = &options.demo {
            render::apply_demo(&mut guard, demo);
        }
    }
    render::render_all(&app);
    app
}

fn output_status_padding(bar: &GtkBox) {
    bar.set_margin_start(12);
    bar.set_margin_end(12);
    bar.set_margin_top(4);
    bar.set_margin_bottom(4);
}

fn install_window_handlers(shared: &SharedApp) {
    let weak = Rc::downgrade(shared);
    shared.borrow().window.connect_close_request(move |_| {
        let Some(shared) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let proceed = shared.borrow_mut().begin_window_close();
        if proceed {
            glib::Propagation::Proceed
        } else {
            glib::Propagation::Stop
        }
    });
    if let Some(ms) = shared.borrow().exit_after_ms {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(shared) = weak.upgrade() {
                let window = shared.borrow().window.clone();
                window.close();
            }
        });
    }
}

fn install_timers(shared: &SharedApp) {
    // SDK control event pump: SDK views stay alive in bar/body/dialog vectors.
    {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local(Duration::from_millis(30), move || {
            let Some(shared) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let events: Vec<(String, UserEventKind)> = {
                let app = shared.borrow();
                let mut events = Vec::new();
                for view in app
                    .bar_views
                    .iter()
                    .chain(app.body_views.iter())
                    .chain(app.dialog_views.iter())
                {
                    while let Ok(event) = view.user_events().try_recv() {
                        events.push((event.action_id.as_str().to_string(), event.kind));
                    }
                }
                events
            };
            if events.is_empty() {
                return glib::ControlFlow::Continue;
            }
            let mut search_only = true;
            for (action_id, kind) in events {
                let binding = {
                    let app = shared.borrow();
                    app.bindings.get(&action_id).cloned()
                };
                if action_id != "search.submit" {
                    search_only = false;
                }
                if let Some(binding) = binding {
                    let mut app = shared.borrow_mut();
                    match (binding, kind) {
                        (ViewBinding::Activated(f), UserEventKind::Activated) => f(&mut app),
                        (ViewBinding::Switch(f), UserEventKind::SwitchRequested { desired }) => {
                            f(&mut app, desired)
                        }
                        (ViewBinding::Field(f), UserEventKind::FieldEditRequested { value }) => {
                            f(&mut app, value)
                        }
                        (
                            ViewBinding::Selection(f),
                            UserEventKind::SelectionRequested { value },
                        ) => f(&mut app, value),
                        _ => {}
                    }
                }
            }
            if search_only {
                render::render_dynamic(&shared);
            } else {
                render::render_all(&shared);
            }
            glib::ControlFlow::Continue
        });
    }
    // Job progress pump.
    {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(shared) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let (changed, should_close) = {
                let mut app = shared.borrow_mut();
                let changed = app.poll_active_jobs();
                let should_close = app.state.closing && app.state.active_jobs.is_empty();
                (changed, should_close)
            };
            if changed {
                render::render_dynamic(&shared);
            }
            if should_close {
                let window = shared.borrow().window.clone();
                window.close();
            }
            glib::ControlFlow::Continue
        });
    }
    // Directory watcher: re-read after change or continuity gap.
    {
        let weak = Rc::downgrade(shared);
        glib::timeout_add_local(Duration::from_millis(1500), move || {
            let Some(shared) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let changed = {
                let mut app = shared.borrow_mut();
                let jobs_active = !app.state.active_jobs.is_empty();
                app.tick_watch(jobs_active)
            };
            if changed {
                render::render_all(&shared);
            }
            glib::ControlFlow::Continue
        });
    }
}

fn install_key_controller(shared: &SharedApp) {
    let weak = Rc::downgrade(shared);
    let controller = gtk4::EventControllerKey::new();
    controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    controller.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(shared) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        handle_key_pressed(&shared, key, modifiers)
    });
    shared.borrow().window.add_controller(controller);
}

fn handle_key_pressed(
    shared: &SharedApp,
    key: gtk4::gdk::Key,
    modifiers: gtk4::gdk::ModifierType,
) -> glib::Propagation {
    let ctrl = modifiers.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
    if ctrl && key == gtk4::gdk::Key::l {
        let mut app = shared.borrow_mut();
        app.start_edit_address();
        drop(app);
        render::render_all(shared);
        return glib::Propagation::Stop;
    }
    if ctrl && key == gtk4::gdk::Key::f {
        let mut app = shared.borrow_mut();
        app.focus_after_render = Some("search-entry".to_string());
        drop(app);
        render::render_dynamic(shared);
        return glib::Propagation::Stop;
    }
    if key == gtk4::gdk::Key::Escape {
        let mut changed = false;
        {
            let mut app = shared.borrow_mut();
            if app.cancel_prompt_or_drop() {
                changed = true;
            } else if app.state.context_menu.is_some()
                || app.state.sort_popover_open
                || app.state.more_paths_open
            {
                app.close_menu();
                changed = true;
            } else if app.state.editing_address.is_some() {
                app.cancel_edit_address();
                changed = true;
            }
        }
        if changed {
            render::render_all(shared);
            return glib::Propagation::Stop;
        }
    }
    glib::Propagation::Proceed
}

pub fn run(options: UiOptions) {
    let application = Application::builder()
        .application_id("org.luwe.Files")
        .build();
    let options_for_activate = options.clone();
    let keepalive: Rc<RefCell<Option<SharedApp>>> = Rc::new(RefCell::new(None));
    let keepalive_for_activate = Rc::clone(&keepalive);
    application.connect_activate(move |application| {
        let options = options_for_activate.clone();
        let app = build_app(&options, Some(application));
        *keepalive_for_activate.borrow_mut() = Some(Rc::clone(&app));
        app.borrow().window.present();
        let weak = Rc::downgrade(&app);
        if options.self_check {
            run_self_check(&weak);
        }
    });
    let code = application.run_with_args(&["luwe-files"]);
    drop(keepalive);
    std::process::exit(code.into());
}

fn run_self_check(weak: &Weak<RefCell<App>>) {
    let weak = weak.clone();
    glib::timeout_add_local_once(Duration::from_millis(250), move || {
        if let Some(shared) = weak.upgrade() {
            let mut app = shared.borrow_mut();
            let checks = render::self_check(&mut app);
            drop(app);
            let interactive_errors = render::interactive_self_check(&shared);
            let key_errors = key_self_check(&shared);
            let window = shared.borrow().window.clone();
            window.close();
            let mut errors = match checks {
                Ok(()) => Vec::new(),
                Err(errors) => errors,
            };
            errors.extend(interactive_errors);
            errors.extend(key_errors);
            if !errors.is_empty() {
                eprintln!("self-check failed: {}", errors.join("; "));
                std::process::exit(1);
            }
            println!("luwe-files self-check ok");
            std::process::exit(0);
        }
    });
}

fn key_self_check(shared: &SharedApp) -> Vec<String> {
    let mut errors = Vec::new();
    let (before_location, before_index, before_len) = {
        let app = shared.borrow();
        (
            app.state.browse.location().clone(),
            app.state.browse.history_index(),
            app.state.browse.history().len(),
        )
    };
    let _ = handle_key_pressed(
        shared,
        gtk4::gdk::Key::l,
        gtk4::gdk::ModifierType::CONTROL_MASK,
    );
    if shared.borrow().state.editing_address.is_none() {
        errors.push("Ctrl+L should start editing the address without panicking".to_string());
    }
    if render::find_widget_by_name(&shared.borrow().window, "address-entry").is_none() {
        errors.push("Ctrl+L should render an address entry".to_string());
    }
    let _ = handle_key_pressed(
        shared,
        gtk4::gdk::Key::Escape,
        gtk4::gdk::ModifierType::empty(),
    );
    let app = shared.borrow();
    if app.state.editing_address.is_some() {
        errors.push("Esc should close address editing".to_string());
    }
    if render::find_widget_by_name(&app.window, "address-entry").is_some() {
        errors.push("Esc should remove the address entry".to_string());
    }
    if app.state.browse.location() != &before_location
        || app.state.browse.history_index() != before_index
        || app.state.browse.history().len() != before_len
    {
        errors.push("cancelling address editing must not change navigation".to_string());
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: u64) -> Job {
        Job {
            id,
            kind: JobKind::Copy,
            target_dir: PathBuf::from("/tmp"),
            items: Vec::new(),
            phase: JobPhase::Running,
            error: None,
        }
    }

    #[test]
    fn active_jobs_poll_each_job_and_cancel_only_the_selected_job() {
        let mut jobs = vec![job(1), job(2)];
        let (first_sender, first_receiver) = std::sync::mpsc::channel();
        let (second_sender, second_receiver) = std::sync::mpsc::channel();
        let first_cancel = CancelToken::new();
        let second_cancel = CancelToken::new();
        let mut active = ActiveJobs::default();
        active.push(ActiveJobRun {
            job_index: 0,
            cancel: first_cancel.clone(),
            receiver: first_receiver,
        });
        active.push(ActiveJobRun {
            job_index: 1,
            cancel: second_cancel.clone(),
            receiver: second_receiver,
        });

        active.cancel_job(0);
        assert!(first_cancel.is_cancelled());
        assert!(!second_cancel.is_cancelled());
        assert!(active.contains_job(0) && active.contains_job(1));

        let mut finished_first = job(1);
        finished_first.phase = JobPhase::Finished;
        finished_first.error = Some("first finished".into());
        first_sender.send(finished_first).unwrap();
        drop(first_sender);
        let result = active.poll(&mut jobs);
        assert_eq!(result.finished_indices, vec![0]);
        assert_eq!(jobs[0].error.as_deref(), Some("first finished"));
        assert_eq!(jobs[1].phase, JobPhase::Running);
        assert!(!active.contains_job(0));
        assert!(active.contains_job(1));

        let mut finished_second = job(2);
        finished_second.phase = JobPhase::Finished;
        second_sender.send(finished_second).unwrap();
        drop(second_sender);
        let result = active.poll(&mut jobs);
        assert_eq!(result.finished_indices, vec![1]);
        assert!(active.is_empty());
    }

    #[test]
    fn active_jobs_ignores_duplicate_index_registration() {
        let (first_sender, first_receiver) = std::sync::mpsc::channel();
        let (second_sender, second_receiver) = std::sync::mpsc::channel();
        let mut active = ActiveJobs::default();
        active.push(ActiveJobRun {
            job_index: 0,
            cancel: CancelToken::new(),
            receiver: first_receiver,
        });
        active.push(ActiveJobRun {
            job_index: 0,
            cancel: CancelToken::new(),
            receiver: second_receiver,
        });
        let mut jobs = vec![job(1)];
        let mut snapshot = job(1);
        snapshot.error = Some("original receiver".into());
        first_sender.send(snapshot).unwrap();
        let mut duplicate = job(1);
        duplicate.error = Some("duplicate receiver".into());
        assert!(second_sender.send(duplicate).is_err());
        drop(first_sender);
        drop(second_sender);
        active.poll(&mut jobs);
        assert_eq!(jobs[0].error.as_deref(), Some("original receiver"));
    }
}
