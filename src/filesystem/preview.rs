use std::fs;
use std::path::Path;

use crate::entry::is_image_name;

pub trait PreviewAccess: Send + Sync {
    fn index_ready(&self) -> bool;
    fn can_read(&self, path: &Path) -> bool;
    fn read(&self, path: &Path) -> Result<std::vec::Vec<u8>, String>;
}

pub struct LocalPreviewAccess {
    pub index_ready: bool,
    pub max_bytes: u64,
}

impl Default for LocalPreviewAccess {
    fn default() -> Self {
        Self {
            index_ready: false,
            max_bytes: 32 * 1024 * 1024,
        }
    }
}

impl PreviewAccess for LocalPreviewAccess {
    fn index_ready(&self) -> bool {
        self.index_ready
    }

    fn can_read(&self, path: &Path) -> bool {
        crate::filesystem::local::LocalFs::can_read_file(path)
    }

    fn read(&self, path: &Path) -> Result<std::vec::Vec<u8>, String> {
        let meta = fs::metadata(path).map_err(|error| format!("无法读取图片：{error}"))?;
        if meta.len() > self.max_bytes {
            return Err("图片过大，不生成缩略图".to_string());
        }
        fs::read(path).map_err(|error| format!("无法读取图片：{error}"))
    }
}

/// Returns thumbnail bytes only when the index is ready, the item is a
/// supported image, and the current login can still read it. Any failure
/// falls back to the type icon.
pub fn thumbnail_for(path: &Path, access: &dyn PreviewAccess) -> Option<Vec<u8>> {
    if !access.index_ready() {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if !is_image_name(name) {
        return None;
    }
    if !access.can_read(path) {
        return None;
    }
    access.read(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FakeAccess {
        index_ready: AtomicBool,
        readable: AtomicBool,
        fail_read: AtomicBool,
    }

    impl PreviewAccess for FakeAccess {
        fn index_ready(&self) -> bool {
            self.index_ready.load(Ordering::SeqCst)
        }

        fn can_read(&self, _path: &Path) -> bool {
            self.readable.load(Ordering::SeqCst)
        }

        fn read(&self, _path: &Path) -> Result<std::vec::Vec<u8>, String> {
            if self.fail_read.load(Ordering::SeqCst) {
                Err("读取失败".to_string())
            } else {
                Ok(vec![1, 2, 3])
            }
        }
    }

    fn access() -> FakeAccess {
        FakeAccess {
            index_ready: AtomicBool::new(true),
            readable: AtomicBool::new(true),
            fail_read: AtomicBool::new(false),
        }
    }

    #[test]
    fn returns_thumbnail_for_readable_image_when_index_ready() {
        let access = access();
        let path = PathBuf::from("/tmp/photo.png");
        assert_eq!(thumbnail_for(&path, &access), Some(vec![1, 2, 3]));
    }

    #[test]
    fn falls_back_to_icon_when_index_not_ready_or_not_image() {
        let access = access();
        access.index_ready.store(false, Ordering::SeqCst);
        assert_eq!(thumbnail_for(Path::new("/tmp/photo.png"), &access), None);
        access.index_ready.store(true, Ordering::SeqCst);
        assert_eq!(thumbnail_for(Path::new("/tmp/notes.txt"), &access), None);
    }

    #[test]
    fn removes_preview_when_read_permission_is_revoked() {
        let access = access();
        let path = PathBuf::from("/tmp/photo.png");
        assert!(thumbnail_for(&path, &access).is_some());
        access.readable.store(false, Ordering::SeqCst);
        assert_eq!(thumbnail_for(&path, &access), None);
    }

    #[test]
    fn read_failure_only_affects_that_item() {
        let access = access();
        access.fail_read.store(true, Ordering::SeqCst);
        assert_eq!(thumbnail_for(Path::new("/tmp/a.png"), &access), None);
        access.fail_read.store(false, Ordering::SeqCst);
        assert!(thumbnail_for(Path::new("/tmp/b.png"), &access).is_some());
    }
}
