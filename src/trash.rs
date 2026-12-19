use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::entry::format_local_timestamp;
use crate::filesystem::local::{FileIdentity, LocalFs, VolumeInstance};

const INFO_HEADER: &str = "[Trash Info]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashError {
    Unsupported(String),
    PermissionDenied(String),
    InvalidEntry(String),
    NotRestorable(String),
    Io(String),
}

impl TrashError {
    pub fn reason(&self) -> String {
        match self {
            TrashError::Unsupported(reason)
            | TrashError::PermissionDenied(reason)
            | TrashError::InvalidEntry(reason)
            | TrashError::NotRestorable(reason)
            | TrashError::Io(reason) => reason.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    pub name: String,
    pub trash_path: PathBuf,
    pub info_path: PathBuf,
    pub original_path: PathBuf,
    pub deletion_date: String,
    pub identity: Option<FileIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashItemResult {
    Restored {
        name: String,
        original_path: PathBuf,
    },
    Removed {
        name: String,
    },
    Failed {
        name: String,
        reason: String,
    },
}

pub struct TrashService {
    home_trash: PathBuf,
    uid: u32,
    home_volume_id: String,
}

impl TrashService {
    pub fn for_current_user() -> Self {
        let home_trash = default_home_trash();
        let home_volume_id = std::env::var("HOME")
            .ok()
            .and_then(|home| LocalFs::volume_instance(Path::new(&home)))
            .map(|volume| volume.id)
            .unwrap_or_default();
        Self {
            home_trash,
            uid: current_uid(),
            home_volume_id,
        }
    }

    pub fn for_home(home: &Path) -> Self {
        let env_home = std::env::var_os("HOME").map(PathBuf::from);
        let home_trash = if env_home.as_deref() == Some(home) {
            default_home_trash()
        } else {
            home.join(".local").join("share").join("Trash")
        };
        let home_volume_id = LocalFs::volume_instance(home)
            .map(|volume| volume.id)
            .unwrap_or_default();
        Self {
            home_trash,
            uid: current_uid(),
            home_volume_id,
        }
    }

    pub fn new(
        home_trash: impl Into<PathBuf>,
        uid: u32,
        home_volume_id: impl Into<String>,
    ) -> Self {
        Self {
            home_trash: home_trash.into(),
            uid,
            home_volume_id: home_volume_id.into(),
        }
    }

    pub fn home_trash(&self) -> &Path {
        &self.home_trash
    }

    pub fn is_available_for(&self, volume: &VolumeInstance) -> Result<PathBuf, TrashError> {
        if !self.home_volume_id.is_empty() && volume.id == self.home_volume_id {
            let dir = self.home_trash.clone();
            ensure_trash_dirs(&dir)?;
            return Ok(dir);
        }
        if !LocalFs::can_write_dir(&volume.mount_point) {
            return Err(TrashError::Unsupported(format!(
                "卷 {} 不支持回收站（无法在该卷创建回收目录）",
                volume.mount_point.display()
            )));
        }
        let dir = volume.mount_point.join(format!(".Trash-{}", self.uid));
        ensure_trash_dirs(&dir)?;
        Ok(dir)
    }

    pub fn list_for_volume(&self, volume: &VolumeInstance) -> Result<Vec<TrashEntry>, TrashError> {
        let dir = self.is_available_for(volume)?;
        self.list(&dir)
    }

    pub fn move_to_trash(
        &self,
        path: &Path,
        volume: &VolumeInstance,
    ) -> Result<TrashEntry, TrashError> {
        if !path.exists() {
            return Err(TrashError::InvalidEntry(format!(
                "{} 已不存在",
                path.display()
            )));
        }
        let trash_dir = self.is_available_for(volume)?;
        let identity = LocalFs::symlink_identity(path).ok();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| TrashError::InvalidEntry("对象名称无效".to_string()))?
            .to_string();
        let files_dir = trash_dir.join("files");
        let info_dir = trash_dir.join("info");
        let (final_name, info_path, info_file) = reserve_unique(&files_dir, &info_dir, &name)?;
        let original = absolute_path(path);
        let deletion_date = format_local_timestamp(SystemTime::now());
        let info_body = format!(
            "{INFO_HEADER}\nPath={}\nDeletionDate={}\n{}",
            percent_encode_path(&original),
            deletion_date,
            identity
                .map(|identity| format!("X-Luwe-Identity={}:{}\n", identity.device, identity.inode))
                .unwrap_or_default()
        );
        if let Err(error) = write_info(info_file, &info_body) {
            let _ = fs::remove_file(&info_path);
            return Err(TrashError::Io(format!("无法写入回收站信息：{error}")));
        }
        let target = files_dir.join(&final_name);
        if let Err(error) = move_path(path, &target) {
            let _ = fs::remove_file(&info_path);
            let _ = fs::remove_file(&target);
            return Err(TrashError::Io(format!("移入回收站失败：{error}")));
        }
        Ok(TrashEntry {
            name: final_name,
            trash_path: target,
            info_path,
            original_path: original,
            deletion_date,
            identity,
        })
    }

    pub fn list(&self, trash_dir: &Path) -> Result<Vec<TrashEntry>, TrashError> {
        let info_dir = trash_dir.join("info");
        let files_dir = trash_dir.join("files");
        let read_dir = match fs::read_dir(&info_dir) {
            Ok(iter) => iter,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(TrashError::Io(format!("无法读取回收站：{error}"))),
        };
        let mut entries = Vec::new();
        for item in read_dir.flatten() {
            let info_path = item.path();
            if info_path.extension().and_then(|ext| ext.to_str()) != Some("trashinfo") {
                continue;
            }
            let Some(name) = info_path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(|stem| stem.to_string())
            else {
                continue;
            };
            let trash_path = files_dir.join(&name);
            if !trash_path.exists() {
                continue;
            }
            let Ok(text) = fs::read_to_string(&info_path) else {
                continue;
            };
            if let Some(entry) = parse_info(&name, &trash_path, &info_path, &text) {
                entries.push(entry);
            }
        }
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(entries)
    }

    pub fn list_home_trash(&self) -> Result<Vec<TrashEntry>, TrashError> {
        self.list(&self.home_trash)
    }

    pub fn restore(&self, entry: &TrashEntry) -> Result<TrashItemResult, TrashError> {
        if !entry.trash_path.exists() {
            return Ok(TrashItemResult::Failed {
                name: entry.name.clone(),
                reason: "回收站中的对象已不存在".to_string(),
            });
        }
        let current_identity = LocalFs::symlink_identity(&entry.trash_path).ok();
        if let (Some(expected), Some(actual)) = (entry.identity, current_identity) {
            if !expected.matches(&actual) {
                return Ok(TrashItemResult::Failed {
                    name: entry.name.clone(),
                    reason: "回收站中的对象身份已变化".to_string(),
                });
            }
        }
        let Some(parent) = entry.original_path.parent() else {
            return Ok(TrashItemResult::Failed {
                name: entry.name.clone(),
                reason: "原位置无效".to_string(),
            });
        };
        if !parent.exists() || !LocalFs::can_write_dir(parent) {
            return Ok(TrashItemResult::Failed {
                name: entry.name.clone(),
                reason: "原位置不存在或不可写".to_string(),
            });
        }
        if entry.original_path.exists() {
            return Ok(TrashItemResult::Failed {
                name: entry.name.clone(),
                reason: "原位置已有同名对象，未覆盖".to_string(),
            });
        }
        if let Err(error) = move_path(&entry.trash_path, &entry.original_path) {
            return Ok(TrashItemResult::Failed {
                name: entry.name.clone(),
                reason: format!("恢复失败：{error}"),
            });
        }
        let _ = fs::remove_file(&entry.info_path);
        Ok(TrashItemResult::Restored {
            name: entry.name.clone(),
            original_path: entry.original_path.clone(),
        })
    }

    pub fn empty(&self, entries: &[TrashEntry]) -> Vec<TrashItemResult> {
        let mut results = Vec::new();
        for entry in entries {
            if !entry.trash_path.exists() {
                let _ = fs::remove_file(&entry.info_path);
                results.push(TrashItemResult::Failed {
                    name: entry.name.clone(),
                    reason: "对象已不存在".to_string(),
                });
                continue;
            }
            let current_identity = LocalFs::symlink_identity(&entry.trash_path).ok();
            if let (Some(expected), Some(actual)) = (entry.identity, current_identity) {
                if !expected.matches(&actual) {
                    results.push(TrashItemResult::Failed {
                        name: entry.name.clone(),
                        reason: "对象身份已变化，未删除".to_string(),
                    });
                    continue;
                }
            }
            match remove_path(&entry.trash_path) {
                Ok(()) => {
                    if let Err(error) = fs::remove_file(&entry.info_path) {
                        results.push(TrashItemResult::Failed {
                            name: entry.name.clone(),
                            reason: format!("对象已移除，但信息删除失败：{error}"),
                        });
                    } else {
                        results.push(TrashItemResult::Removed {
                            name: entry.name.clone(),
                        });
                    }
                }
                Err(error) => {
                    results.push(TrashItemResult::Failed {
                        name: entry.name.clone(),
                        reason: format!("无法删除：{error}"),
                    });
                }
            }
        }
        results
    }

    /// Empties only entries that live inside `scope_dir`. Entries from another
    /// volume's trash are reported as out of scope and never touched.
    pub fn empty_in_scope(&self, entries: &[TrashEntry], scope_dir: &Path) -> Vec<TrashItemResult> {
        let mut results = Vec::new();
        let mut allowed = Vec::new();
        for entry in entries {
            if entry_in_scope(entry, scope_dir) {
                allowed.push(entry.clone());
            } else {
                results.push(TrashItemResult::Failed {
                    name: entry.name.clone(),
                    reason: "不在当前回收站范围内，未删除".to_string(),
                });
            }
        }
        results.extend(self.empty(&allowed));
        results
    }
}

fn entry_in_scope(entry: &TrashEntry, scope_dir: &Path) -> bool {
    path_in_scope(&entry.trash_path, scope_dir) && path_in_scope(&entry.info_path, scope_dir)
}

fn path_in_scope(path: &Path, scope_dir: &Path) -> bool {
    let scope = fs::canonicalize(scope_dir).unwrap_or_else(|_| scope_dir.to_path_buf());
    match path.parent() {
        Some(parent) => fs::canonicalize(parent)
            .map(|parent| parent.starts_with(&scope))
            .unwrap_or_else(|_| parent.starts_with(scope_dir)),
        None => false,
    }
}

fn ensure_trash_dirs(dir: &Path) -> Result<(), TrashError> {
    for sub in ["files", "info"] {
        let path = dir.join(sub);
        if let Err(error) = fs::create_dir_all(&path) {
            return Err(TrashError::Unsupported(format!(
                "无法创建回收站目录 {}：{error}",
                path.display()
            )));
        }
    }
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    Ok(())
}

fn reserve_unique(
    files_dir: &Path,
    info_dir: &Path,
    name: &str,
) -> Result<(String, PathBuf, fs::File), TrashError> {
    for index in 0..10_000 {
        let candidate = if index == 0 {
            name.to_string()
        } else {
            format!("{name}.{index}")
        };
        let info_path = info_dir.join(format!("{candidate}.trashinfo"));
        let file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(TrashError::Io(format!("无法创建回收站记录：{error}")));
            }
        };
        let file_path = files_dir.join(&candidate);
        if file_path.exists() {
            let _ = fs::remove_file(&info_path);
            continue;
        }
        return Ok((candidate, info_path, file));
    }
    Err(TrashError::Io("回收站中同名项过多".to_string()))
}

fn write_info(mut file: fs::File, body: &str) -> std::io::Result<()> {
    use std::io::Write;
    file.write_all(body.as_bytes())?;
    file.sync_all()
}

fn parse_info(name: &str, trash_path: &Path, info_path: &Path, text: &str) -> Option<TrashEntry> {
    let mut lines = text.lines();
    if lines.next()? != INFO_HEADER {
        return None;
    }
    let mut original_path = None;
    let mut deletion_date = String::new();
    let mut identity = None;
    for line in lines {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "Path" => original_path = Some(PathBuf::from(percent_decode(value))),
            "DeletionDate" => deletion_date = value.to_string(),
            "X-Luwe-Identity" => {
                if let Some((device, inode)) = value.split_once(':') {
                    if let (Ok(device), Ok(inode)) = (device.parse::<u64>(), inode.parse::<u64>()) {
                        identity = Some(FileIdentity { device, inode });
                    }
                }
            }
            _ => {}
        }
    }
    Some(TrashEntry {
        name: name.to_string(),
        trash_path: trash_path.to_path_buf(),
        info_path: info_path.to_path_buf(),
        original_path: original_path?,
        deletion_date,
        identity,
    })
}

fn default_home_trash() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("Trash");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("Trash");
    }
    std::env::temp_dir().join("luwe-files-trash")
}

fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and does not touch memory.
    unsafe { libc::getuid() }
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn percent_encode_path(path: &Path) -> String {
    let mut output = String::new();
    for byte in path.as_os_str().as_encoded_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '/') {
            output.push(ch);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) {
                output.push(byte);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn move_path(source: &Path, target: &Path) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            copy_tree(source, target)?;
            remove_path(source)
        }
        Err(error) => Err(error),
    }
}

fn copy_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(source)?;
    if meta.is_dir() {
        fs::create_dir(target)?;
        for item in fs::read_dir(source)? {
            let item = item?;
            copy_tree(&item.path(), &target.join(item.file_name()))?;
        }
    } else if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            let link = fs::read_link(source)?;
            std::os::unix::fs::symlink(link, target)?;
        }
    } else {
        fs::copy(source, target)?;
        fs::File::open(target)?.sync_all()?;
    }
    Ok(())
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::local::LocalFs;

    fn setup(name: &str) -> (PathBuf, TrashService) {
        let root =
            std::env::temp_dir().join(format!("luwe-files-trash-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let volume_dir = root.join("volume");
        fs::create_dir_all(&volume_dir).unwrap();
        let volume = LocalFs::volume_instance(&volume_dir).unwrap();
        let service = TrashService::new(root.join("Trash"), current_uid(), volume.id.clone());
        (root, service)
    }

    #[test]
    fn moves_file_to_trash_and_restores_it_without_overwrite() {
        let (root, service) = setup("roundtrip");
        let volume = LocalFs::volume_instance(&root.join("volume")).unwrap();
        let file = root.join("volume").join("note with space.txt");
        fs::write(&file, b"content").unwrap();
        let entry = service.move_to_trash(&file, &volume).unwrap();
        assert!(!file.exists());
        assert!(entry.trash_path.exists());
        let listed = service.list_home_trash().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original_path, file);
        let result = service.restore(&listed[0]).unwrap();
        assert!(matches!(result, TrashItemResult::Restored { .. }));
        assert_eq!(fs::read(&file).unwrap(), b"content");
        assert!(service.list_home_trash().unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_refuses_to_overwrite_existing_original() {
        let (root, service) = setup("overwrite");
        let volume = LocalFs::volume_instance(&root.join("volume")).unwrap();
        let file = root.join("volume").join("report.txt");
        fs::write(&file, b"old").unwrap();
        service.move_to_trash(&file, &volume).unwrap();
        fs::write(&file, b"new").unwrap();
        let listed = service.list_home_trash().unwrap();
        let result = service.restore(&listed[0]).unwrap();
        assert!(matches!(result, TrashItemResult::Failed { .. }));
        assert_eq!(fs::read(&file).unwrap(), b"new");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unsupported_volume_reports_reason_and_keeps_file() {
        let (root, service) = setup("unsupported");
        let missing_mount = root.join("unmounted");
        let volume = VolumeInstance {
            id: "dev:999999".to_string(),
            mount_point: missing_mount,
            device: 999_999,
            mount_id: 0,
        };
        let file = root.join("volume").join("keep.txt");
        fs::write(&file, b"still here").unwrap();
        let error = service.move_to_trash(&file, &volume).unwrap_err();
        assert!(matches!(error, TrashError::Unsupported(_)));
        assert_eq!(fs::read(&file).unwrap(), b"still here");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_reports_partial_failures_per_item() {
        let (root, service) = setup("empty");
        let volume = LocalFs::volume_instance(&root.join("volume")).unwrap();
        let first = root.join("volume").join("one.txt");
        let second = root.join("volume").join("two.txt");
        fs::write(&first, b"1").unwrap();
        fs::write(&second, b"2").unwrap();
        service.move_to_trash(&first, &volume).unwrap();
        let first_entry = service.list_home_trash().unwrap().remove(0);
        let second_entry = service.move_to_trash(&second, &volume).unwrap();
        // Remove the backing file behind the entry to simulate an unprocessable item.
        fs::remove_file(&second_entry.trash_path).unwrap();
        let results = service.empty(&[first_entry, second_entry]);
        assert_eq!(results.len(), 2);
        assert!(results.iter().any(
            |result| matches!(result, TrashItemResult::Failed { name, .. } if name == "two.txt")
        ));
        assert!(service.list_home_trash().unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn external_volume_uses_trash_directory_on_that_volume() {
        let (root, service) = setup("external");
        let mount = root.join("volume");
        let volume = VolumeInstance {
            id: "dev:external".to_string(),
            mount_point: mount.clone(),
            device: 424_242,
            mount_id: 4242,
        };
        let file = mount.join("external.txt");
        fs::write(&file, b"data").unwrap();
        let entry = service.move_to_trash(&file, &volume).unwrap();
        assert!(entry.trash_path.starts_with(
            mount
                .join(format!(".Trash-{}", current_uid()))
                .join("files")
        ));
        assert!(!file.exists());
        let listed = service.list_for_volume(&volume).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].trash_path, entry.trash_path);
        let restored = service.restore(&listed[0]).unwrap();
        assert!(matches!(restored, TrashItemResult::Restored { .. }));
        assert_eq!(fs::read(&file).unwrap(), b"data");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn emptying_one_scope_never_touches_another_volume_trash() {
        let (root, service) = setup("scope");
        let first_mount = root.join("volume-a");
        let second_mount = root.join("volume-b");
        fs::create_dir_all(&first_mount).unwrap();
        fs::create_dir_all(&second_mount).unwrap();
        let first_volume = VolumeInstance {
            id: "dev:external-a".to_string(),
            mount_point: first_mount.clone(),
            device: 111_111,
            mount_id: 1111,
        };
        let second_volume = VolumeInstance {
            id: "dev:external-b".to_string(),
            mount_point: second_mount.clone(),
            device: 222_222,
            mount_id: 2222,
        };
        let first_file = first_mount.join("a.txt");
        let second_file = second_mount.join("b.txt");
        fs::write(&first_file, b"a").unwrap();
        fs::write(&second_file, b"b").unwrap();
        let first_entry = service.move_to_trash(&first_file, &first_volume).unwrap();
        let second_entry = service.move_to_trash(&second_file, &second_volume).unwrap();
        let first_scope = service.is_available_for(&first_volume).unwrap();
        let second_scope = service.is_available_for(&second_volume).unwrap();
        assert_ne!(first_scope, second_scope);
        let results =
            service.empty_in_scope(&[first_entry.clone(), second_entry.clone()], &first_scope);
        assert_eq!(results.len(), 2);
        assert!(results
            .iter()
            .any(|result| matches!(result, TrashItemResult::Removed { name } if name == "a.txt")));
        assert!(results.iter().any(
            |result| matches!(result, TrashItemResult::Failed { name, .. } if name == "b.txt")
        ));
        assert!(!first_entry.trash_path.exists());
        assert!(second_entry.trash_path.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn for_home_keeps_fixture_trash_under_the_given_home() {
        let root =
            std::env::temp_dir().join(format!("luwe-files-trash-home-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let service = TrashService::for_home(&home);
        assert!(service.home_trash().starts_with(&home));
        let volume = LocalFs::volume_instance(&home).unwrap();
        let file = home.join("note.txt");
        fs::write(&file, b"data").unwrap();
        let entry = service.move_to_trash(&file, &volume).unwrap();
        assert!(entry.trash_path.starts_with(&home));
        assert_eq!(service.list_home_trash().unwrap().len(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}
