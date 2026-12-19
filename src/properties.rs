use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::entry::{format_size, EntryKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatInfo {
    pub kind: Option<EntryKind>,
    pub modified: Option<SystemTime>,
    pub size: Option<u64>,
    pub blocks: Option<u64>,
    pub block_size: Option<u64>,
    pub mode_is_file: Option<bool>,
}

pub trait MetadataSource {
    fn stat(&self, path: &Path) -> Result<StatInfo, String>;
}

pub struct RealMetadataSource;

impl MetadataSource for RealMetadataSource {
    fn stat(&self, path: &Path) -> Result<StatInfo, String> {
        let meta = fs::symlink_metadata(path).map_err(|error| format!("无法读取对象：{error}"))?;
        let file_type = meta.file_type();
        let kind = if file_type.is_dir() {
            Some(EntryKind::Directory)
        } else if file_type.is_symlink() {
            Some(EntryKind::Symlink)
        } else if file_type.is_file() {
            Some(EntryKind::File)
        } else {
            Some(EntryKind::Other)
        };
        let modified = meta.modified().ok();
        let size = if file_type.is_dir() {
            None
        } else {
            Some(meta.len())
        };
        let blocks = if file_type.is_file() {
            Some(meta.blocks())
        } else {
            None
        };
        let block_size = if file_type.is_file() {
            Some(meta.blksize())
        } else {
            None
        };
        Ok(StatInfo {
            kind,
            modified,
            size,
            blocks,
            block_size,
            mode_is_file: Some(file_type.is_file()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Available(String),
    Unavailable(String),
}

impl FieldValue {
    pub fn text(&self) -> String {
        match self {
            FieldValue::Available(value) => value.clone(),
            FieldValue::Unavailable(reason) => format!("不可用（{reason}）"),
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, FieldValue::Available(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyRow {
    pub label: &'static str,
    pub value: FieldValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertySnapshot {
    pub rows: Vec<PropertyRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyError {
    Unreadable(String),
}

impl PropertyError {
    pub fn reason(&self) -> String {
        match self {
            PropertyError::Unreadable(reason) => reason.clone(),
        }
    }
}

pub fn read_properties(
    path: &Path,
    location_display: &str,
    source: &dyn MetadataSource,
) -> Result<PropertySnapshot, PropertyError> {
    let info = source.stat(path).map_err(PropertyError::Unreadable)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_else(|| path.to_str().unwrap_or(""))
        .to_string();
    let mut rows = vec![
        PropertyRow {
            label: "名称",
            value: FieldValue::Available(name),
        },
        PropertyRow {
            label: "所在位置",
            value: FieldValue::Available(location_display.to_string()),
        },
        PropertyRow {
            label: "类型",
            value: match info.kind {
                Some(kind) => FieldValue::Available(crate::entry::type_label_for(
                    path.to_str().unwrap_or(""),
                    kind,
                )),
                None => FieldValue::Unavailable("类型不可读取".to_string()),
            },
        },
        PropertyRow {
            label: "修改时间",
            value: match info.modified {
                Some(time) => FieldValue::Available(crate::locale::format_modified_time(time)),
                None => FieldValue::Unavailable("修改时间不可读取".to_string()),
            },
        },
        PropertyRow {
            label: "大小",
            value: match info.size {
                Some(size) => FieldValue::Available(format_size(size)),
                None => FieldValue::Unavailable("大小不可读取".to_string()),
            },
        },
    ];
    let is_file = info
        .mode_is_file
        .unwrap_or(info.kind == Some(EntryKind::File));
    if is_file {
        rows.push(PropertyRow {
            label: "占用空间",
            value: match info.blocks {
                Some(blocks) => FieldValue::Available(format_size(blocks.saturating_mul(512))),
                None => FieldValue::Unavailable("占用空间不可读取".to_string()),
            },
        });
    }
    Ok(PropertySnapshot { rows })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeUsage {
    pub label: String,
    pub used_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

impl VolumeUsage {
    pub fn status_text(&self) -> String {
        match (self.used_bytes, self.available_bytes) {
            (Some(used), Some(available)) => format!(
                "{} · 已用 {} / 可用 {}",
                self.label,
                format_size(used),
                format_size(available)
            ),
            _ => format!("{} · 空间读数不可用", self.label),
        }
    }
}

pub fn read_volume_usage(path: &Path) -> VolumeUsage {
    let c_path = match std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) {
        Ok(value) => value,
        Err(_) => {
            return VolumeUsage {
                label: "本地卷".to_string(),
                used_bytes: None,
                available_bytes: None,
            }
        }
    };
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: statvfs writes into the zeroed buffer when the path is valid.
    let result = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
    if result != 0 {
        return VolumeUsage {
            label: "本地卷".to_string(),
            used_bytes: None,
            available_bytes: None,
        };
    }
    let fragment = if stats.f_frsize > 0 {
        stats.f_frsize as u64
    } else {
        stats.f_bsize as u64
    };
    let total = (stats.f_blocks as u64).saturating_mul(fragment);
    let free = (stats.f_bfree as u64).saturating_mul(fragment);
    let available = (stats.f_bavail as u64).saturating_mul(fragment);
    let used = total.saturating_sub(free);
    VolumeUsage {
        label: "本地卷".to_string(),
        used_bytes: Some(used),
        available_bytes: Some(available),
    }
}

pub fn system_time_from_unix_seconds(seconds: i64) -> Option<SystemTime> {
    if seconds < 0 {
        None
    } else {
        Some(UNIX_EPOCH + Duration::from_secs(seconds as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeSource {
        info: Result<StatInfo, String>,
    }

    impl MetadataSource for FakeSource {
        fn stat(&self, _path: &Path) -> Result<StatInfo, String> {
            self.info.clone()
        }
    }

    fn sample_info() -> StatInfo {
        StatInfo {
            kind: Some(EntryKind::File),
            modified: system_time_from_unix_seconds(1_700_000_000),
            size: Some(4096),
            blocks: Some(16),
            block_size: Some(4096),
            mode_is_file: Some(true),
        }
    }

    #[test]
    fn regular_file_lists_fields_in_documented_order() {
        let source = FakeSource {
            info: Ok(sample_info()),
        };
        let snapshot =
            read_properties(Path::new("/home/alice/report.pdf"), "~/docs", &source).unwrap();
        let labels: Vec<&str> = snapshot.rows.iter().map(|row| row.label).collect();
        assert_eq!(
            labels,
            vec!["名称", "所在位置", "类型", "修改时间", "大小", "占用空间"]
        );
        assert_eq!(snapshot.rows[0].value.text(), "report.pdf");
        assert_eq!(snapshot.rows[1].value.text(), "~/docs");
        assert_eq!(snapshot.rows[2].value.text(), "PDF 文档");
        assert_eq!(snapshot.rows[5].value.text(), "8.0 KB");
    }

    #[test]
    fn allocated_space_uses_fixed_512_byte_blocks_not_io_block_size() {
        let mut info = sample_info();
        info.blocks = Some(16);
        info.block_size = Some(65_536);
        let source = FakeSource { info: Ok(info) };
        let snapshot =
            read_properties(Path::new("/home/alice/report.pdf"), "~/docs", &source).unwrap();
        let usage = snapshot
            .rows
            .iter()
            .find(|row| row.label == "占用空间")
            .unwrap();
        assert_eq!(usage.value.text(), "8.0 KB");
    }

    #[test]
    fn directory_does_not_report_recursive_size_or_disk_usage() {
        let source = FakeSource {
            info: Ok(StatInfo {
                kind: Some(EntryKind::Directory),
                modified: system_time_from_unix_seconds(1_700_000_000),
                size: None,
                blocks: None,
                block_size: None,
                mode_is_file: Some(false),
            }),
        };
        let snapshot = read_properties(Path::new("/home/alice/projects"), "~", &source).unwrap();
        let labels: Vec<&str> = snapshot.rows.iter().map(|row| row.label).collect();
        assert_eq!(labels, vec!["名称", "所在位置", "类型", "修改时间", "大小"]);
        assert_eq!(snapshot.rows[2].value.text(), "文件夹");
        assert!(!snapshot.rows[4].value.is_available());
    }

    #[test]
    fn unreadable_fields_are_marked_unavailable_instead_of_zero() {
        let mut info = sample_info();
        info.blocks = None;
        info.modified = None;
        let source = FakeSource { info: Ok(info) };
        let snapshot = read_properties(Path::new("/home/alice/data.bin"), "~", &source).unwrap();
        let modified = snapshot
            .rows
            .iter()
            .find(|row| row.label == "修改时间")
            .unwrap();
        let usage = snapshot
            .rows
            .iter()
            .find(|row| row.label == "占用空间")
            .unwrap();
        assert!(!modified.value.is_available());
        assert!(!usage.value.is_available());
        assert!(usage.value.text().contains("不可用"));
    }

    #[test]
    fn invalid_object_reports_only_reason() {
        let source = FakeSource {
            info: Err("对象已失效".to_string()),
        };
        let error = read_properties(Path::new("/home/alice/gone.txt"), "~", &source).unwrap_err();
        assert_eq!(error.reason(), "对象已失效");
    }
}
