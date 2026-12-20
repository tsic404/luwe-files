use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EntryId {
    Local { device: u64, inode: u64 },
    Network { uri: String },
    Synthetic(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: EntryId,
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub hidden: bool,
    pub symlink: bool,
}

impl Entry {
    pub fn is_directory(&self) -> bool {
        self.kind == EntryKind::Directory
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden || self.name.starts_with('.')
    }

    pub fn type_label(&self) -> String {
        type_label_for(&self.name, self.kind)
    }
}

pub fn type_label_for(name: &str, kind: EntryKind) -> String {
    match kind {
        EntryKind::Directory => "文件夹".to_string(),
        EntryKind::Symlink => "符号链接".to_string(),
        EntryKind::Other => "其他".to_string(),
        EntryKind::File => {
            let ext = name
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase())
                .unwrap_or_default();
            match ext.as_str() {
                "png" => "PNG 图像",
                "jpg" | "jpeg" => "JPEG 图像",
                "webp" => "WebP 图像",
                "gif" => "GIF 图像",
                "svg" => "SVG 图像",
                "md" => "Markdown",
                "txt" => "文本",
                "pdf" => "PDF 文档",
                "json" => "JSON 文档",
                "toml" => "TOML 文档",
                "rs" => "Rust 源文件",
                "zip" => "ZIP 归档",
                _ => "文件",
            }
            .to_string()
        }
    }
}

pub fn is_image_name(name: &str) -> bool {
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif")
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else if value >= 100.0 {
        format!("{:.0} {}", value, UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

pub fn format_size_optional(bytes: Option<u64>) -> String {
    match bytes {
        Some(value) => format_size(value),
        None => "—".to_string(),
    }
}

pub fn format_modified(time: Option<SystemTime>) -> String {
    match time {
        Some(time) => crate::locale::format_modified_time(time),
        None => "—".to_string(),
    }
}

pub fn format_local_datetime(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let raw = secs as libc::time_t;
    // SAFETY: localtime_r writes into the caller-owned tm buffer.
    let ok = unsafe { !libc::localtime_r(&raw, &mut tm).is_null() };
    if !ok {
        return "—".to_string();
    }
    format!(
        "{:02}/{:02} {:02}:{:02}",
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

pub fn format_local_timestamp(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let raw = secs as libc::time_t;
    // SAFETY: localtime_r writes into the caller-owned tm buffer.
    let ok = unsafe { !libc::localtime_r(&raw, &mut tm).is_null() };
    if !ok {
        return "1970-01-01T00:00:00".to_string();
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}
