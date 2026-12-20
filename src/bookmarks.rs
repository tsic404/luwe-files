use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::location::Location;
use crate::prefs::{default_config_root, sanitize_user, write_atomic, StoreError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub location: Location,
    pub label: String,
}

pub trait BookmarkStore {
    fn load(&self, user_id: &str) -> Result<Option<Vec<Bookmark>>, StoreError>;
    fn save(&self, user_id: &str, bookmarks: &[Bookmark]) -> Result<(), StoreError>;
}

pub struct FileBookmarkStore {
    root: PathBuf,
}

impl FileBookmarkStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn for_current_user() -> Self {
        Self::new(default_config_root())
    }

    fn path_for(&self, user_id: &str) -> PathBuf {
        self.root
            .join(format!("bookmarks-{}.json", sanitize_user(user_id)))
    }
}

impl BookmarkStore for FileBookmarkStore {
    fn load(&self, user_id: &str) -> Result<Option<Vec<Bookmark>>, StoreError> {
        let path = self.path_for(user_id);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|error| StoreError(format!("无法读取书签：{error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(StoreError(format!("无法读取书签：{error}"))),
        }
    }

    fn save(&self, user_id: &str, bookmarks: &[Bookmark]) -> Result<(), StoreError> {
        let path = self.path_for(user_id);
        let payload = serde_json::to_vec_pretty(bookmarks)
            .map_err(|error| StoreError(format!("无法序列化书签：{error}")))?;
        write_atomic(&path, &payload)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookmarkError {
    NoTraversalPermission,
    SaveFailed(String),
}

impl BookmarkError {
    pub fn reason(&self) -> String {
        match self {
            BookmarkError::NoTraversalPermission => {
                "当前位置没有遍历权限，未固定到书签".to_string()
            }
            BookmarkError::SaveFailed(reason) => {
                format!("书签保存失败，已保留上次保存的清单：{reason}")
            }
        }
    }
}

pub struct BookmarkController<S: BookmarkStore> {
    store: S,
    user_id: String,
    saved: Vec<Bookmark>,
    current: Vec<Bookmark>,
    last_error: Option<String>,
}

impl<S: BookmarkStore> BookmarkController<S> {
    pub fn load(store: S, user_id: impl Into<String>) -> Self {
        let user_id = user_id.into();
        let mut controller = Self {
            store,
            user_id,
            saved: Vec::new(),
            current: Vec::new(),
            last_error: None,
        };
        controller.reload();
        controller
    }

    pub fn reload(&mut self) {
        match self.store.load(&self.user_id) {
            Ok(Some(items)) => {
                self.saved = dedupe(items);
                self.current = self.saved.clone();
                self.last_error = None;
            }
            Ok(None) => {
                self.saved.clear();
                self.current.clear();
                self.last_error = None;
            }
            Err(error) => {
                self.current = self.saved.clone();
                self.last_error = Some(format!("读取书签失败：{error}"));
            }
        }
    }

    pub fn bookmarks(&self) -> &[Bookmark] {
        &self.current
    }

    pub fn last_saved(&self) -> &[Bookmark] {
        &self.saved
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn clear_error(&mut self) {
        self.last_error = None;
    }

    pub fn pin(
        &mut self,
        location: Location,
        label: String,
        has_traversal: bool,
    ) -> Result<(), BookmarkError> {
        if !has_traversal {
            return Err(BookmarkError::NoTraversalPermission);
        }
        if self
            .current
            .iter()
            .any(|bookmark| bookmark.location == location)
        {
            return Ok(());
        }
        let mut next = self.current.clone();
        next.push(Bookmark { location, label });
        self.commit(next)
    }

    pub fn remove(&mut self, index: usize) -> Result<(), BookmarkError> {
        if index >= self.current.len() {
            return Ok(());
        }
        let mut next = self.current.clone();
        next.remove(index);
        self.commit(next)
    }

    fn commit(&mut self, next: Vec<Bookmark>) -> Result<(), BookmarkError> {
        match self.store.save(&self.user_id, &next) {
            Ok(()) => {
                self.saved = next.clone();
                self.current = next;
                self.last_error = None;
                Ok(())
            }
            Err(error) => {
                // C-122: keep the last saved list and explain the reason.
                self.current = self.saved.clone();
                let message = format!("书签保存失败，已保留上次保存的清单：{error}");
                self.last_error = Some(message.clone());
                Err(BookmarkError::SaveFailed(error.0))
            }
        }
    }
}

fn dedupe(items: Vec<Bookmark>) -> Vec<Bookmark> {
    let mut result: Vec<Bookmark> = Vec::new();
    for item in items {
        if !result
            .iter()
            .any(|existing| existing.location == item.location)
        {
            result.push(item);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::LocalLocation;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MemoryBookmarkStore {
        data: RefCell<HashMap<String, Vec<Bookmark>>>,
        fail_save: RefCell<bool>,
    }

    impl BookmarkStore for MemoryBookmarkStore {
        fn load(&self, user_id: &str) -> Result<Option<Vec<Bookmark>>, StoreError> {
            Ok(self.data.borrow().get(user_id).cloned())
        }

        fn save(&self, user_id: &str, bookmarks: &[Bookmark]) -> Result<(), StoreError> {
            if *self.fail_save.borrow() {
                return Err(StoreError("磁盘只读".to_string()));
            }
            self.data
                .borrow_mut()
                .insert(user_id.to_string(), bookmarks.to_vec());
            Ok(())
        }
    }

    fn location(path: &str) -> Location {
        Location::Local(LocalLocation::new(path))
    }

    #[test]
    fn pinning_same_location_keeps_one_entry() {
        let mut controller = BookmarkController::load(MemoryBookmarkStore::default(), "alice");
        controller
            .pin(location("/home/alice/docs"), "docs".to_string(), true)
            .unwrap();
        controller
            .pin(location("/home/alice/docs"), "docs".to_string(), true)
            .unwrap();
        assert_eq!(controller.bookmarks().len(), 1);
    }

    #[test]
    fn save_failure_keeps_last_saved_list_and_reports_reason() {
        let mut controller = BookmarkController::load(MemoryBookmarkStore::default(), "alice");
        controller
            .pin(location("/home/alice/docs"), "docs".to_string(), true)
            .unwrap();
        controller.store.fail_save.replace(true);
        let error = controller
            .pin(location("/home/alice/music"), "music".to_string(), true)
            .unwrap_err();
        assert!(matches!(error, BookmarkError::SaveFailed(_)));
        assert_eq!(controller.bookmarks().len(), 1);
        assert_eq!(controller.bookmarks()[0].label, "docs");
        assert!(controller
            .last_error()
            .is_some_and(|message| message.contains("保留上次保存的清单")));
    }

    #[test]
    fn bookmark_without_traversal_permission_is_rejected() {
        let mut controller = BookmarkController::load(MemoryBookmarkStore::default(), "alice");
        let error = controller
            .pin(location("/root/private"), "private".to_string(), false)
            .unwrap_err();
        assert_eq!(error, BookmarkError::NoTraversalPermission);
        assert!(controller.bookmarks().is_empty());
    }

    #[test]
    fn bookmarks_are_isolated_per_user_and_keep_location_type() {
        let root =
            std::env::temp_dir().join(format!("luwe-files-bookmarks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut alice = BookmarkController::load(FileBookmarkStore::new(&root), "alice");
        let network = crate::location::parse_network_address("sftp://nas/data").unwrap();
        alice
            .pin(
                Location::Network(crate::location::NetworkLocation { uri: network }),
                "nas".to_string(),
                true,
            )
            .unwrap();
        let reloaded = BookmarkController::load(FileBookmarkStore::new(&root), "alice");
        assert!(matches!(
            reloaded.bookmarks()[0].location,
            Location::Network(_)
        ));
        let bob = BookmarkController::load(FileBookmarkStore::new(&root), "bob");
        assert!(bob.bookmarks().is_empty());
        let _ = fs::remove_dir_all(&root);
    }
}
