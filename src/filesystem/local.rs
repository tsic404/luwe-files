use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::browse::UnavailableReason;
use crate::entry::{Entry, EntryId, EntryKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

impl FileIdentity {
    pub fn matches(&self, other: &FileIdentity) -> bool {
        self.device == other.device && self.inode == other.inode
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInstance {
    pub id: String,
    pub mount_point: PathBuf,
    pub device: u64,
    pub mount_id: u64,
}

impl VolumeInstance {
    pub fn is_verifiable(&self) -> bool {
        self.mount_id != 0 && self.device != 0 && self.mount_point.is_absolute()
    }
}

pub trait VolumeProvider: Send + Sync {
    fn volume_instance(&self, path: &Path) -> Option<VolumeInstance>;
}

pub struct RealVolumeProvider;

impl VolumeProvider for RealVolumeProvider {
    fn volume_instance(&self, path: &Path) -> Option<VolumeInstance> {
        LocalFs::volume_instance(path)
    }
}

pub struct LocalFs;

impl LocalFs {
    pub fn identity(path: &Path) -> Result<FileIdentity, String> {
        let meta = fs::metadata(path).map_err(|error| format!("无法读取对象身份：{error}"))?;
        Ok(FileIdentity {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    pub fn symlink_identity(path: &Path) -> Result<FileIdentity, String> {
        let meta =
            fs::symlink_metadata(path).map_err(|error| format!("无法读取对象身份：{error}"))?;
        Ok(FileIdentity {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    pub fn is_directory(path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|meta| meta.is_dir())
    }

    pub fn has_traversal(path: &Path) -> bool {
        if !Self::is_directory(path) {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: access(2) only reads the provided NUL-terminated path.
        unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
    }

    pub fn can_read_dir(path: &Path) -> bool {
        if !Self::is_directory(path) {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: access(2) only reads the provided NUL-terminated path.
        unsafe { libc::access(c_path.as_ptr(), libc::R_OK | libc::X_OK) == 0 }
    }

    pub fn can_read_file(path: &Path) -> bool {
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: access(2) only reads the provided NUL-terminated path.
        unsafe { libc::access(c_path.as_ptr(), libc::R_OK) == 0 }
    }

    pub fn can_write_dir(path: &Path) -> bool {
        if !Self::is_directory(path) {
            return false;
        }
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: access(2) only reads the provided NUL-terminated path.
        unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    }

    pub fn can_remove_entry(path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return false;
        };
        Self::can_write_dir(parent)
    }

    pub fn entry_from_path(path: &Path) -> Result<Entry, String> {
        let meta = fs::symlink_metadata(path).map_err(|error| format!("无法读取对象：{error}"))?;
        let file_type = meta.file_type();
        let kind = if file_type.is_dir() {
            EntryKind::Directory
        } else if file_type.is_symlink() {
            EntryKind::Symlink
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .to_string();
        Ok(Entry {
            id: EntryId::Local {
                device: meta.dev(),
                inode: meta.ino(),
            },
            hidden: name.starts_with('.'),
            name,
            path: path.to_path_buf(),
            kind,
            size: if kind == EntryKind::Directory {
                None
            } else {
                Some(meta.len())
            },
            modified: meta.modified().ok(),
            symlink: file_type.is_symlink(),
        })
    }

    pub fn list_dir(path: &Path) -> Result<Vec<Entry>, UnavailableReason> {
        if !path.exists() {
            return Err(UnavailableReason::VolumeRemoved(format!(
                "{} 不存在或所在卷已卸载",
                path.display()
            )));
        }
        if !Self::is_directory(path) {
            return Err(UnavailableReason::NotADirectory(format!(
                "{} 不是目录",
                path.display()
            )));
        }
        if !Self::can_read_dir(path) {
            return Err(UnavailableReason::PermissionDenied(format!(
                "没有读取 {} 的权限",
                path.display()
            )));
        }
        let read_dir = fs::read_dir(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => {
                UnavailableReason::PermissionDenied(format!("没有读取 {} 的权限", path.display()))
            }
            std::io::ErrorKind::NotFound => {
                UnavailableReason::VolumeRemoved(format!("{} 已不可用", path.display()))
            }
            _ => UnavailableReason::ReadFailed(format!("无法读取 {}：{error}", path.display())),
        })?;
        let mut entries = Vec::new();
        for item in read_dir {
            let item = match item {
                Ok(item) => item,
                Err(_) => continue,
            };
            if let Ok(entry) = Self::entry_from_path(&item.path()) {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    pub fn volume_instance(path: &Path) -> Option<VolumeInstance> {
        let meta = fs::metadata(path).ok()?;
        let device = meta.dev();
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let (mount_id, mount_point) =
            find_mount_info(&canonical, device).unwrap_or_else(|| (0, PathBuf::from("/")));
        Some(VolumeInstance {
            id: format!("mount:{mount_id}:dev:{device}"),
            mount_point,
            device,
            mount_id,
        })
    }

    pub fn same_volume(left: &Path, right: &Path) -> bool {
        match (fs::metadata(left), fs::metadata(right)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev(),
            _ => false,
        }
    }

    pub fn same_directory(left: &Path, right: &Path) -> bool {
        match (fs::metadata(left), fs::metadata(right)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
}

fn device_major_minor(device: u64) -> (u64, u64) {
    let major = ((device >> 8) & 0xfff) | ((device >> 32) & !0xfff);
    let minor = (device & 0xff) | ((device >> 12) & !0xff);
    (major, minor)
}

fn find_mount_info(path: &Path, device: u64) -> Option<(u64, PathBuf)> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let (path_major, path_minor) = device_major_minor(device);
    let mut best: Option<(u64, PathBuf, bool)> = None;
    for line in mountinfo.lines() {
        let Some((left, _right)) = line.split_once(" - ") else {
            continue;
        };
        let mut fields = left.split_whitespace();
        let Some(mount_id) = fields.next().and_then(|value| value.parse::<u64>().ok()) else {
            continue;
        };
        let _parent = fields.next();
        let Some(device_field) = fields.next() else {
            continue;
        };
        let Some((major, minor)) = device_field.split_once(':') else {
            continue;
        };
        let (Ok(major), Ok(minor)) = (major.parse::<u64>(), minor.parse::<u64>()) else {
            continue;
        };
        let _root = fields.next();
        let Some(mount_point) = fields.next() else {
            continue;
        };
        let candidate = PathBuf::from(decode_mount_escape(mount_point));
        if !path.starts_with(&candidate) {
            continue;
        }
        let same_device = major == path_major && minor == path_minor;
        let better = match &best {
            None => true,
            Some((_, current, current_same_device)) => {
                (same_device && !current_same_device)
                    || (same_device == *current_same_device
                        && candidate.as_os_str().len() > current.as_os_str().len())
            }
        };
        if better {
            best = Some((mount_id, candidate, same_device));
        }
    }
    best.map(|(mount_id, mount_point, _)| (mount_id, mount_point))
}

fn decode_mount_escape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &value[index + 1..index + 4];
            if let Ok(byte) = u8::from_str_radix(digits, 8) {
                output.push(byte);
                index += 4;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("luwe-files-local-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lists_entries_with_stable_identity_and_hidden_flag() {
        let dir = temp_dir("list");
        fs::write(dir.join("visible.txt"), b"hello").unwrap();
        fs::write(dir.join(".hidden"), b"x").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        let entries = LocalFs::list_dir(&dir).unwrap();
        assert_eq!(entries.len(), 3);
        let hidden = entries.iter().find(|e| e.name == ".hidden").unwrap();
        assert!(hidden.hidden);
        let sub = entries.iter().find(|e| e.name == "sub").unwrap();
        assert_eq!(sub.kind, EntryKind::Directory);
        assert_eq!(sub.size, None);
        let identity = LocalFs::identity(&dir.join("visible.txt")).unwrap();
        assert_eq!(
            identity,
            LocalFs::identity(&dir.join("visible.txt")).unwrap()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_directory_reports_unavailable_instead_of_empty() {
        let missing = std::env::temp_dir().join("luwe-files-missing-volume-dir");
        let _ = fs::remove_dir_all(&missing);
        let error = LocalFs::list_dir(&missing).unwrap_err();
        assert!(matches!(error, UnavailableReason::VolumeRemoved(_)));
    }

    #[test]
    fn file_path_is_rejected_as_directory() {
        let dir = temp_dir("notdir");
        let file = dir.join("plain.txt");
        fs::write(&file, b"x").unwrap();
        let error = LocalFs::list_dir(&file).unwrap_err();
        assert!(matches!(error, UnavailableReason::NotADirectory(_)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_metadata_reports_modification_and_size() {
        let dir = temp_dir("meta");
        let file = dir.join("data.txt");
        fs::write(&file, b"123456").unwrap();
        let entry = LocalFs::entry_from_path(&file).unwrap();
        assert_eq!(entry.size, Some(6));
        assert!(entry.modified.is_some());
        assert!(entry.modified.unwrap() > UNIX_EPOCH + std::time::Duration::from_secs(1));
        let _ = fs::remove_dir_all(&dir);
    }
}
