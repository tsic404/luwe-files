use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::filesystem::local::{FileIdentity, LocalFs};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobMetadata {
    pub is_dir: bool,
    pub len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    PermissionDenied(String),
    NotFound(String),
    Changed(String),
    Exists(String),
    Cancelled,
    Io(String),
}

impl JobError {
    pub fn reason(&self) -> String {
        match self {
            JobError::PermissionDenied(reason)
            | JobError::NotFound(reason)
            | JobError::Changed(reason)
            | JobError::Exists(reason)
            | JobError::Io(reason) => reason.clone(),
            JobError::Cancelled => "已取消".to_string(),
        }
    }
}

pub trait JobFs: Send + Sync {
    fn identity(&self, path: &Path) -> Result<FileIdentity, JobError>;
    fn metadata(&self, path: &Path) -> Result<JobMetadata, JobError>;
    fn can_read(&self, path: &Path) -> bool;
    fn can_write_dir(&self, path: &Path) -> bool;
    fn can_remove(&self, path: &Path) -> bool;
    fn exists(&self, path: &Path) -> bool;
    fn same_volume(&self, left: &Path, right: &Path) -> bool;
    fn copy_to_temp(
        &self,
        source: &Path,
        target_dir: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> Result<PathBuf, JobError>;
    fn verify_complete(&self, source: &Path, temp: &Path) -> Result<(), JobError>;
    fn rename_noreplace(&self, source: &Path, target: &Path) -> Result<(), JobError>;
    fn replace_into(&self, temp: &Path, target: &Path) -> Result<(), JobError>;
    fn remove_path(&self, path: &Path) -> Result<(), JobError>;
    fn cleanup_temp(&self, temp: &Path) -> Result<(), JobError>;
}

pub struct RealJobFs;

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

impl RealJobFs {
    fn temp_path(target_dir: &Path, name: &str) -> PathBuf {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        target_dir.join(format!(
            ".luwe-partial-{}-{}-{}",
            std::process::id(),
            counter,
            name
        ))
    }

    fn backup_path(target: &Path) -> PathBuf {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let parent = target.parent().unwrap_or_else(|| Path::new("/"));
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("item");
        parent.join(format!(
            ".luwe-replace-{}-{}-{}",
            std::process::id(),
            counter,
            name
        ))
    }

    fn copy_file(
        source: &Path,
        target: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> Result<(), JobError> {
        let total = fs::metadata(source)
            .map_err(|error| JobError::Io(format!("无法读取 {}：{error}", source.display())))?
            .len();
        let mut input = fs::File::open(source).map_err(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => {
                JobError::PermissionDenied(format!("没有读取 {} 的权限", source.display()))
            }
            _ => JobError::Io(format!("无法打开 {}：{error}", source.display())),
        })?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(|error| JobError::Io(format!("无法创建 {}：{error}", target.display())))?;
        let mut buffer = vec![0_u8; 64 * 1024];
        let mut done = 0_u64;
        loop {
            let read = input
                .read(&mut buffer)
                .map_err(|error| JobError::Io(format!("读取失败：{error}")))?;
            if read == 0 {
                break;
            }
            output
                .write_all(&buffer[..read])
                .map_err(|error| JobError::Io(format!("写入失败：{error}")))?;
            done += read as u64;
            if !progress(done.min(total), Some(total)) {
                return Err(JobError::Cancelled);
            }
        }
        output
            .sync_all()
            .map_err(|error| JobError::Io(format!("无法同步目标文件：{error}")))?;
        Ok(())
    }

    fn copy_dir(
        source: &Path,
        target: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> Result<(), JobError> {
        let total = tree_size(source).unwrap_or(0);
        fs::create_dir(target)
            .map_err(|error| JobError::Io(format!("无法创建目录 {}：{error}", target.display())))?;
        let mut done = 0_u64;
        copy_dir_recursive(source, target, &mut done, total, progress)?;
        Ok(())
    }
}

fn copy_dir_recursive(
    source: &Path,
    target: &Path,
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
) -> Result<(), JobError> {
    let mut items: Vec<_> = fs::read_dir(source)
        .map_err(|error| JobError::Io(format!("无法读取 {}：{error}", source.display())))?
        .flatten()
        .collect();
    items.sort_by_key(|item| item.file_name());
    for item in items {
        let child_source = item.path();
        let child_target = target.join(item.file_name());
        let meta = fs::symlink_metadata(&child_source).map_err(|error| {
            JobError::Io(format!("无法读取 {}：{error}", child_source.display()))
        })?;
        if meta.is_dir() {
            fs::create_dir(&child_target).map_err(|error| {
                JobError::Io(format!("无法创建目录 {}：{error}", child_target.display()))
            })?;
            copy_dir_recursive(&child_source, &child_target, done, total, progress)?;
        } else if meta.file_type().is_symlink() {
            let link = fs::read_link(&child_source)
                .map_err(|error| JobError::Io(format!("无法读取链接：{error}")))?;
            std::os::unix::fs::symlink(link, &child_target)
                .map_err(|error| JobError::Io(format!("无法创建链接：{error}")))?;
        } else {
            let mut input = fs::File::open(&child_source).map_err(|error| match error.kind() {
                std::io::ErrorKind::PermissionDenied => JobError::PermissionDenied(format!(
                    "没有读取 {} 的权限",
                    child_source.display()
                )),
                _ => JobError::Io(format!("无法打开 {}：{error}", child_source.display())),
            })?;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&child_target)
                .map_err(|error| {
                    JobError::Io(format!("无法创建 {}：{error}", child_target.display()))
                })?;
            let mut buffer = vec![0_u8; 64 * 1024];
            loop {
                let read = input
                    .read(&mut buffer)
                    .map_err(|error| JobError::Io(format!("读取失败：{error}")))?;
                if read == 0 {
                    break;
                }
                output
                    .write_all(&buffer[..read])
                    .map_err(|error| JobError::Io(format!("写入失败：{error}")))?;
                *done += read as u64;
                if !progress(*done, Some(total)) {
                    return Err(JobError::Cancelled);
                }
            }
            output
                .sync_all()
                .map_err(|error| JobError::Io(format!("无法同步目标文件：{error}")))?;
        }
    }
    Ok(())
}

fn tree_size(path: &Path) -> std::io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        let mut total = 0;
        for item in fs::read_dir(path)? {
            total += tree_size(&item?.path())?;
        }
        Ok(total)
    } else if meta.file_type().is_symlink() {
        Ok(0)
    } else {
        Ok(meta.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TreeEntry {
    Directory,
    Symlink(PathBuf),
    File { len: u64, hash: u64 },
    Other,
}

fn tree_signature(path: &Path) -> Result<BTreeMap<PathBuf, TreeEntry>, JobError> {
    let mut map = BTreeMap::new();
    collect_tree(path, Path::new(""), &mut map)?;
    Ok(map)
}

fn collect_tree(
    root: &Path,
    relative: &Path,
    map: &mut BTreeMap<PathBuf, TreeEntry>,
) -> Result<(), JobError> {
    let current = if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    };
    let meta = fs::symlink_metadata(&current)
        .map_err(|error| JobError::Io(format!("无法读取 {}：{error}", current.display())))?;
    if meta.is_dir() {
        map.insert(relative.to_path_buf(), TreeEntry::Directory);
        for item in fs::read_dir(&current)
            .map_err(|error| JobError::Io(format!("无法读取目录：{error}")))?
        {
            let item = item.map_err(|error| JobError::Io(format!("无法读取目录项：{error}")))?;
            collect_tree(root, &relative.join(item.file_name()), map)?;
        }
    } else if meta.file_type().is_symlink() {
        let target = fs::read_link(&current)
            .map_err(|error| JobError::Io(format!("无法读取链接：{error}")))?;
        map.insert(relative.to_path_buf(), TreeEntry::Symlink(target));
    } else if meta.is_file() {
        let hash = fnv_file(&current)?;
        map.insert(
            relative.to_path_buf(),
            TreeEntry::File {
                len: meta.len(),
                hash,
            },
        );
    } else {
        map.insert(relative.to_path_buf(), TreeEntry::Other);
    }
    Ok(())
}

fn fnv_file(path: &Path) -> Result<u64, JobError> {
    let mut file = fs::File::open(path)
        .map_err(|error| JobError::Io(format!("无法读取 {}：{error}", path.display())))?;
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut hash: u64 = 0xcbf29ce484222325;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| JobError::Io(format!("读取失败：{error}")))?;
        if read == 0 {
            break;
        }
        for byte in &buffer[..read] {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    Ok(hash)
}

impl JobFs for RealJobFs {
    fn identity(&self, path: &Path) -> Result<FileIdentity, JobError> {
        LocalFs::symlink_identity(path).map_err(JobError::NotFound)
    }

    fn metadata(&self, path: &Path) -> Result<JobMetadata, JobError> {
        let meta = fs::symlink_metadata(path)
            .map_err(|error| JobError::NotFound(format!("无法读取 {}：{error}", path.display())))?;
        Ok(JobMetadata {
            is_dir: meta.is_dir(),
            len: meta.len(),
        })
    }

    fn can_read(&self, path: &Path) -> bool {
        if LocalFs::is_directory(path) {
            LocalFs::can_read_dir(path)
        } else {
            LocalFs::can_read_file(path)
        }
    }

    fn can_write_dir(&self, path: &Path) -> bool {
        LocalFs::can_write_dir(path)
    }

    fn can_remove(&self, path: &Path) -> bool {
        LocalFs::can_remove_entry(path)
    }

    fn exists(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok()
    }

    fn same_volume(&self, left: &Path, right: &Path) -> bool {
        LocalFs::same_volume(left, right)
    }

    fn copy_to_temp(
        &self,
        source: &Path,
        target_dir: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> Result<PathBuf, JobError> {
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("item");
        let temp = Self::temp_path(target_dir, name);
        let meta = fs::symlink_metadata(source)
            .map_err(|error| JobError::NotFound(format!("无法读取源：{error}")))?;
        let result = if meta.is_dir() {
            Self::copy_dir(source, &temp, progress)
        } else if meta.file_type().is_symlink() {
            let link = fs::read_link(source)
                .map_err(|error| JobError::Io(format!("无法读取链接：{error}")))?;
            std::os::unix::fs::symlink(link, &temp)
                .map_err(|error| JobError::Io(format!("无法创建链接：{error}")))
        } else {
            Self::copy_file(source, &temp, progress)
        };
        match result {
            Ok(()) => {
                if progress(0, Some(0)) {
                    Ok(temp)
                } else {
                    Err(combine_cleanup_failure(
                        JobError::Cancelled,
                        self.cleanup_temp(&temp),
                    ))
                }
            }
            Err(error) => Err(combine_cleanup_failure(error, self.cleanup_temp(&temp))),
        }
    }

    fn verify_complete(&self, source: &Path, temp: &Path) -> Result<(), JobError> {
        let source_tree = tree_signature(source)?;
        let temp_tree = tree_signature(temp)?;
        if source_tree != temp_tree {
            return Err(JobError::Io("目标内容与源不一致".to_string()));
        }
        Ok(())
    }

    fn rename_noreplace(&self, source: &Path, target: &Path) -> Result<(), JobError> {
        let source_c = CString::new(source.as_os_str().as_encoded_bytes())
            .map_err(|_| JobError::Io("源路径包含非法字符".to_string()))?;
        let target_c = CString::new(target.as_os_str().as_encoded_bytes())
            .map_err(|_| JobError::Io("目标路径包含非法字符".to_string()))?;
        // SAFETY: both pointers are valid NUL-terminated strings; renameat2
        // only reads them and performs the atomic rename.
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source_c.as_ptr(),
                libc::AT_FDCWD,
                target_c.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EEXIST) => Err(JobError::Exists(format!(
                "目标已存在：{}",
                target.display()
            ))),
            Some(libc::EXDEV) => Err(JobError::Io("跨卷重命名".to_string())),
            Some(libc::EACCES) | Some(libc::EPERM) => Err(JobError::PermissionDenied(format!(
                "没有权限移动 {}",
                target.display()
            ))),
            _ => Err(JobError::Io(format!("无法移动目标：{error}"))),
        }
    }

    fn replace_into(&self, temp: &Path, target: &Path) -> Result<(), JobError> {
        if !self.exists(target) {
            return self.rename_noreplace(temp, target);
        }
        if same_object(temp, target) {
            return Err(JobError::Changed("不能将对象替换为自身".to_string()));
        }
        let backup = Self::backup_path(target);
        fs::rename(target, &backup)
            .map_err(|error| JobError::Io(format!("无法暂存被替换目标：{error}")))?;
        match self.rename_noreplace(temp, target) {
            Ok(()) => {
                let _ = remove_path(&backup);
                Ok(())
            }
            Err(error) => {
                if let Err(restore_error) = self.rename_noreplace(&backup, target) {
                    return Err(JobError::Io(format!(
                        "{}；恢复被替换目标失败（备份位于 {}）：{}",
                        error.reason(),
                        backup.display(),
                        restore_error.reason()
                    )));
                }
                Err(error)
            }
        }
    }

    fn remove_path(&self, path: &Path) -> Result<(), JobError> {
        remove_path(path)
            .map_err(|error| JobError::Io(format!("无法移除 {}：{error}", path.display())))
    }

    fn cleanup_temp(&self, temp: &Path) -> Result<(), JobError> {
        remove_path(temp).map_err(|error| JobError::Io(format!("无法清理未完成目标：{error}")))
    }
}

pub(crate) fn combine_cleanup_failure(
    primary: JobError,
    cleanup: Result<(), JobError>,
) -> JobError {
    match cleanup {
        Ok(()) => primary,
        Err(cleanup_error) => match primary {
            JobError::Cancelled => JobError::Io(format!(
                "已取消，但清理未完成目标失败：{}",
                cleanup_error.reason()
            )),
            other => JobError::Io(format!(
                "{}；清理未完成目标失败：{}",
                other.reason(),
                cleanup_error.reason()
            )),
        },
    }
}

fn same_object(left: &Path, right: &Path) -> bool {
    match (fs::symlink_metadata(left), fs::symlink_metadata(right)) {
        (Ok(left_meta), Ok(right_meta)) => {
            left_meta.dev() == right_meta.dev() && left_meta.ino() == right_meta.ino()
        }
        _ => false,
    }
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}
