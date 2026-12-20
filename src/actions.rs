use std::path::{Path, PathBuf};

use crate::filesystem::local::LocalFs;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionState {
    pub enabled: bool,
    pub reason: Option<String>,
}

impl ActionState {
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            reason: None,
        }
    }

    pub fn disabled(reason: impl Into<String>) -> Self {
        Self {
            enabled: false,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAction {
    Copy,
    Cut,
    Rename,
    MoveToTrash,
    Paste,
    NewFolder,
    OpenTerminal,
    PinBookmark,
}

pub trait ActionFs {
    fn is_directory(&self, path: &Path) -> bool;
    fn can_read_dir(&self, path: &Path) -> bool;
    fn can_read_file(&self, path: &Path) -> bool;
    fn can_write_dir(&self, path: &Path) -> bool;
    fn can_remove(&self, path: &Path) -> bool;
}

pub struct RealActionFs;

impl ActionFs for RealActionFs {
    fn is_directory(&self, path: &Path) -> bool {
        LocalFs::is_directory(path)
    }

    fn can_read_dir(&self, path: &Path) -> bool {
        LocalFs::can_read_dir(path)
    }

    fn can_read_file(&self, path: &Path) -> bool {
        LocalFs::can_read_file(path)
    }

    fn can_write_dir(&self, path: &Path) -> bool {
        LocalFs::can_write_dir(path)
    }

    fn can_remove(&self, path: &Path) -> bool {
        LocalFs::can_remove_entry(path)
    }
}

#[derive(Debug, Clone)]
pub struct ActionRequest {
    pub local: bool,
    pub sources: Vec<PathBuf>,
    pub target_dir: Option<PathBuf>,
    pub clipboard_has_items: bool,
    pub trash_available: bool,
    pub trash_unavailable_reason: Option<String>,
    pub has_traversal: bool,
    pub can_open_terminal: bool,
    pub terminal_unavailable_reason: Option<String>,
}

fn source_readable(path: &Path, fs: &dyn ActionFs) -> bool {
    if fs.is_directory(path) {
        fs.can_read_dir(path)
    } else {
        fs.can_read_file(path)
    }
}

pub fn evaluate(action: FileAction, request: &ActionRequest, fs: &dyn ActionFs) -> ActionState {
    match action {
        FileAction::Copy => {
            if !request.local {
                return ActionState::disabled("只读");
            }
            if request.sources.is_empty() {
                return ActionState::disabled("未选择");
            }
            if request
                .sources
                .iter()
                .all(|source| source_readable(source, fs))
            {
                ActionState::enabled()
            } else {
                ActionState::disabled("部分源对象不可读")
            }
        }
        FileAction::Cut => {
            if !request.local {
                return ActionState::disabled("只读");
            }
            if request.sources.is_empty() {
                return ActionState::disabled("未选择");
            }
            if !request
                .sources
                .iter()
                .all(|source| source_readable(source, fs))
            {
                return ActionState::disabled("部分源对象不可读");
            }
            if !request.sources.iter().all(|source| fs.can_remove(source)) {
                return ActionState::disabled("没有移除源对象的权限");
            }
            ActionState::enabled()
        }
        FileAction::Rename => {
            if !request.local {
                return ActionState::disabled("只读");
            }
            match request.sources.as_slice() {
                [] => ActionState::disabled("未选择"),
                [source] => {
                    if fs.can_remove(source) {
                        ActionState::enabled()
                    } else {
                        ActionState::disabled("没有修改所在目录的权限")
                    }
                }
                _ => ActionState::disabled("只能重命名一个项目"),
            }
        }
        FileAction::MoveToTrash => {
            if !request.local {
                return ActionState::disabled("只读");
            }
            if request.sources.is_empty() {
                return ActionState::disabled("未选择");
            }
            if !request.trash_available {
                return ActionState::disabled(
                    request
                        .trash_unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "此卷不支持回收站".to_string()),
                );
            }
            if !request.sources.iter().all(|source| fs.can_remove(source)) {
                return ActionState::disabled("没有移除源对象的权限");
            }
            ActionState::enabled()
        }
        FileAction::Paste => {
            if !request.clipboard_has_items {
                return ActionState::disabled("剪贴板为空");
            }
            if !request.local {
                return ActionState::disabled("只读");
            }
            let Some(target) = &request.target_dir else {
                return ActionState::disabled("目标目录不可写");
            };
            if fs.can_write_dir(target) {
                ActionState::enabled()
            } else {
                ActionState::disabled("目标目录不可写")
            }
        }
        FileAction::NewFolder => {
            if !request.local {
                return ActionState::disabled("只读");
            }
            let Some(target) = &request.target_dir else {
                return ActionState::disabled("目标目录不可写");
            };
            if fs.can_write_dir(target) {
                ActionState::enabled()
            } else {
                ActionState::disabled("目标目录不可写")
            }
        }
        FileAction::OpenTerminal => {
            if request.can_open_terminal {
                ActionState::enabled()
            } else {
                ActionState::disabled(
                    request
                        .terminal_unavailable_reason
                        .clone()
                        .unwrap_or_else(|| "位置类型不支持".to_string()),
                )
            }
        }
        FileAction::PinBookmark => {
            if request.has_traversal {
                ActionState::enabled()
            } else {
                ActionState::disabled("没有遍历权限")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeFs {
        readable: bool,
        writable: bool,
        removable: bool,
    }

    impl ActionFs for FakeFs {
        fn is_directory(&self, _path: &Path) -> bool {
            false
        }
        fn can_read_dir(&self, _path: &Path) -> bool {
            self.readable
        }
        fn can_read_file(&self, _path: &Path) -> bool {
            self.readable
        }
        fn can_write_dir(&self, _path: &Path) -> bool {
            self.writable
        }
        fn can_remove(&self, _path: &Path) -> bool {
            self.removable
        }
    }

    fn request(source: &str) -> ActionRequest {
        ActionRequest {
            local: true,
            sources: vec![PathBuf::from(source)],
            target_dir: Some(PathBuf::from("/dst")),
            clipboard_has_items: true,
            trash_available: true,
            trash_unavailable_reason: None,
            has_traversal: true,
            can_open_terminal: true,
            terminal_unavailable_reason: None,
        }
    }

    #[test]
    fn readable_source_in_readonly_directory_can_be_copied_but_not_moved_or_renamed() {
        let fs = FakeFs {
            readable: true,
            writable: false,
            removable: false,
        };
        let request = request("/readonly/photo.png");
        assert!(evaluate(FileAction::Copy, &request, &fs).enabled);
        let cut = evaluate(FileAction::Cut, &request, &fs);
        assert!(!cut.enabled);
        assert_eq!(cut.reason.as_deref(), Some("没有移除源对象的权限"));
        let rename = evaluate(FileAction::Rename, &request, &fs);
        assert!(!rename.enabled);
        let trash = evaluate(FileAction::MoveToTrash, &request, &fs);
        assert!(!trash.enabled);
    }

    #[test]
    fn paste_and_new_folder_follow_the_actual_target_directory() {
        let source_fs = FakeFs {
            readable: true,
            writable: false,
            removable: true,
        };
        let request = request("/src/a.txt");
        assert!(!evaluate(FileAction::NewFolder, &request, &source_fs).enabled);
        let target_fs = FakeFs {
            readable: true,
            writable: true,
            removable: false,
        };
        assert!(evaluate(FileAction::NewFolder, &request, &target_fs).enabled);
        assert!(evaluate(FileAction::Paste, &request, &target_fs).enabled);
        let mut no_clipboard = request.clone();
        no_clipboard.clipboard_has_items = false;
        assert_eq!(
            evaluate(FileAction::Paste, &no_clipboard, &target_fs)
                .reason
                .as_deref(),
            Some("剪贴板为空")
        );
    }
}
