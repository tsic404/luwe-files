use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::sort::{SortDirection, SortField, SortOrder};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    List,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    pub view: ViewMode,
    pub sort: SortOrder,
    pub show_hidden: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            view: ViewMode::List,
            sort: SortOrder::default(),
            show_hidden: false,
        }
    }
}

impl Preferences {
    pub fn with_view(mut self, view: ViewMode) -> Self {
        self.view = view;
        self
    }

    pub fn with_sort(mut self, sort: SortOrder) -> Self {
        self.sort = sort;
        self
    }

    pub fn with_sort_field(self, field: SortField) -> Self {
        self.with_sort(SortOrder {
            field,
            direction: self.sort.direction,
        })
    }

    pub fn with_direction(self, direction: SortDirection) -> Self {
        self.with_sort(SortOrder {
            direction,
            ..self.sort
        })
    }

    pub fn with_hidden(mut self, show_hidden: bool) -> Self {
        self.show_hidden = show_hidden;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub trait PreferenceStore {
    fn load(&self, user_id: &str) -> Result<Option<Preferences>, StoreError>;
    fn save(&self, user_id: &str, prefs: &Preferences) -> Result<(), StoreError>;
}

pub struct FilePreferenceStore {
    root: PathBuf,
}

impl FilePreferenceStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn for_current_user() -> Self {
        Self::new(default_config_root())
    }

    fn path_for(&self, user_id: &str) -> PathBuf {
        self.root
            .join(format!("preferences-{}.json", sanitize_user(user_id)))
    }
}

impl PreferenceStore for FilePreferenceStore {
    fn load(&self, user_id: &str) -> Result<Option<Preferences>, StoreError> {
        let path = self.path_for(user_id);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|error| StoreError(format!("无法读取偏好设置：{error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(StoreError(format!("无法读取偏好设置：{error}"))),
        }
    }

    fn save(&self, user_id: &str, prefs: &Preferences) -> Result<(), StoreError> {
        let path = self.path_for(user_id);
        let payload = serde_json::to_vec_pretty(prefs)
            .map_err(|error| StoreError(format!("无法序列化偏好设置：{error}")))?;
        write_atomic(&path, &payload)
    }
}

pub fn default_config_root() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("luwe").join("files");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("luwe")
            .join("files");
    }
    PathBuf::from(".config").join("luwe").join("files")
}

pub fn sanitize_user(user_id: &str) -> String {
    user_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub fn write_atomic(path: &Path, payload: &[u8]) -> Result<(), StoreError> {
    let parent = path
        .parent()
        .ok_or_else(|| StoreError("保存路径无效".to_string()))?;
    fs::create_dir_all(parent).map_err(|error| StoreError(format!("无法创建配置目录：{error}")))?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("data"),
        std::process::id()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(payload)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(StoreError(format!("无法写入配置：{error}")));
    }
    Ok(())
}

pub struct PreferencesController<S: PreferenceStore> {
    store: S,
    user_id: String,
    current: Preferences,
    last_saved: Preferences,
    save_error: Option<String>,
    load_error: Option<String>,
}

impl<S: PreferenceStore> PreferencesController<S> {
    pub fn load(store: S, user_id: impl Into<String>) -> Self {
        let user_id = user_id.into();
        let mut controller = Self {
            store,
            user_id,
            current: Preferences::default(),
            last_saved: Preferences::default(),
            save_error: None,
            load_error: None,
        };
        controller.reload();
        controller
    }

    pub fn reload(&mut self) {
        match self.store.load(&self.user_id) {
            Ok(Some(prefs)) => {
                self.current = prefs;
                self.last_saved = prefs;
                self.load_error = None;
            }
            Ok(None) => {
                self.current = Preferences::default();
                self.last_saved = Preferences::default();
                self.load_error = None;
            }
            Err(error) => {
                self.current = self.last_saved;
                self.load_error = Some(format!("读取偏好设置失败：{error}"));
            }
        }
    }

    pub fn preferences(&self) -> Preferences {
        self.current
    }

    pub fn last_saved(&self) -> Preferences {
        self.last_saved
    }

    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn apply(&mut self, next: Preferences) -> bool {
        self.current = next;
        match self.store.save(&self.user_id, &next) {
            Ok(()) => {
                self.last_saved = next;
                self.save_error = None;
                true
            }
            Err(error) => {
                // C-120: the change stays in the current window and the user
                // is told it could not be saved.
                self.save_error = Some(format!("偏好设置保存失败，改动仅在当前窗口生效：{error}"));
                false
            }
        }
    }

    pub fn clear_save_error(&mut self) {
        self.save_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemoryStore {
        data: RefCell<HashMap<String, Preferences>>,
        fail_save: RefCell<bool>,
    }

    impl PreferenceStore for MemoryStore {
        fn load(&self, user_id: &str) -> Result<Option<Preferences>, StoreError> {
            Ok(self.data.borrow().get(user_id).copied())
        }

        fn save(&self, user_id: &str, prefs: &Preferences) -> Result<(), StoreError> {
            if *self.fail_save.borrow() {
                return Err(StoreError("磁盘只读".to_string()));
            }
            self.data.borrow_mut().insert(user_id.to_string(), *prefs);
            Ok(())
        }
    }

    #[test]
    fn defaults_to_name_ascending_list_without_hidden_files() {
        let controller = PreferencesController::load(MemoryStore::default(), "alice");
        let prefs = controller.preferences();
        assert_eq!(prefs.view, ViewMode::List);
        assert_eq!(prefs.sort, SortOrder::default());
        assert!(!prefs.show_hidden);
    }

    #[test]
    fn reports_save_failure_but_keeps_change_in_current_window() {
        let store = MemoryStore::default();
        let mut controller = PreferencesController::load(store, "alice");
        controller.store.fail_save.replace(true);
        let next = Preferences::default()
            .with_view(ViewMode::Grid)
            .with_sort_field(SortField::Size)
            .with_hidden(true);
        assert!(!controller.apply(next));
        assert_eq!(controller.preferences(), next);
        assert_eq!(controller.last_saved(), Preferences::default());
        assert!(controller
            .save_error()
            .is_some_and(|message| message.contains("仅在当前窗口生效")));
    }

    #[test]
    fn reopens_with_last_saved_preferences() {
        let root =
            std::env::temp_dir().join(format!("luwe-files-prefs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = FilePreferenceStore::new(&root);
        let mut controller = PreferencesController::load(store, "alice");
        let next = Preferences::default()
            .with_view(ViewMode::Grid)
            .with_direction(SortDirection::Descending)
            .with_hidden(true);
        assert!(controller.apply(next));
        let reloaded = PreferencesController::load(FilePreferenceStore::new(&root), "alice");
        assert_eq!(reloaded.preferences(), next);
        let other_user = PreferencesController::load(FilePreferenceStore::new(&root), "bob");
        assert_eq!(other_user.preferences(), Preferences::default());
        let _ = fs::remove_dir_all(&root);
    }
}
