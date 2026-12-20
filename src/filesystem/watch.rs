use std::path::Path;
use std::time::SystemTime;

use crate::filesystem::local::LocalFs;

type DirectorySignature = Vec<(String, u64, u64, Option<SystemTime>)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Unchanged,
    Changed,
    /// Continuity was lost; the caller must perform a fresh read.
    Gap,
}

pub struct DirectoryWatch {
    signature: Option<DirectorySignature>,
}

impl Default for DirectoryWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectoryWatch {
    pub fn new() -> Self {
        Self { signature: None }
    }

    pub fn observe(&mut self, path: &Path) -> WatchEvent {
        let current = match directory_signature(path) {
            Ok(signature) => signature,
            Err(_) => {
                self.signature = None;
                return WatchEvent::Gap;
            }
        };
        match &self.signature {
            None => {
                self.signature = Some(current);
                WatchEvent::Changed
            }
            Some(previous) if previous == &current => WatchEvent::Unchanged,
            Some(_) => {
                self.signature = Some(current);
                WatchEvent::Changed
            }
        }
    }

    pub fn force_gap(&mut self) {
        self.signature = None;
    }
}

pub fn directory_signature(path: &Path) -> Result<DirectorySignature, String> {
    let entries = LocalFs::list_dir(path).map_err(|reason| reason.detail().to_string())?;
    let mut signature: DirectorySignature = entries
        .into_iter()
        .filter_map(|entry| match entry.id {
            crate::entry::EntryId::Local { device, inode } => {
                Some((entry.name, device, inode, entry.modified))
            }
            _ => None,
        })
        .collect();
    signature.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(signature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn detects_change_and_rereads_after_forced_gap() {
        let dir = std::env::temp_dir().join(format!("luwe-files-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut watch = DirectoryWatch::new();
        assert_eq!(watch.observe(&dir), WatchEvent::Changed);
        assert_eq!(watch.observe(&dir), WatchEvent::Unchanged);
        fs::write(dir.join("new.txt"), b"x").unwrap();
        assert_eq!(watch.observe(&dir), WatchEvent::Changed);
        watch.force_gap();
        assert_eq!(watch.observe(&dir), WatchEvent::Changed);
        let _ = fs::remove_dir_all(&dir);
    }
}
