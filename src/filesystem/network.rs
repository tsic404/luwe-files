use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use crate::entry::{Entry, EntryId, EntryKind};
use crate::location::{NetworkLocation, NetworkScheme, NetworkUri};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkError {
    InvalidAddress(String),
    NoProvider(String),
    AccessDenied(String),
    Disconnected(String),
    NotADirectory(String),
}

impl NetworkError {
    pub fn title(&self) -> &'static str {
        match self {
            NetworkError::InvalidAddress(_) => "地址无效",
            NetworkError::NoProvider(_) => "缺少可用的网络提供方",
            NetworkError::AccessDenied(_) => "拒绝访问",
            NetworkError::Disconnected(_) => "连接已中断",
            NetworkError::NotADirectory(_) => "不是目录",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            NetworkError::InvalidAddress(detail)
            | NetworkError::NoProvider(detail)
            | NetworkError::AccessDenied(detail)
            | NetworkError::Disconnected(detail)
            | NetworkError::NotADirectory(detail) => detail,
        }
    }
}

pub trait NetworkProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn schemes(&self) -> &[NetworkScheme];
    fn open(&self, uri: &NetworkUri) -> Result<Vec<RemoteEntry>, NetworkError>;
}

impl<T: NetworkProvider + ?Sized> NetworkProvider for Arc<T> {
    fn provider_id(&self) -> &str {
        (**self).provider_id()
    }

    fn schemes(&self) -> &[NetworkScheme] {
        (**self).schemes()
    }

    fn open(&self, uri: &NetworkUri) -> Result<Vec<RemoteEntry>, NetworkError> {
        (**self).open(uri)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    pub kind: EntryKind,
    pub size: Option<u64>,
}

pub struct NetworkRegistry {
    providers: Vec<Box<dyn NetworkProvider>>,
}

impl Default for NetworkRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkRegistry {
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
        }
    }

    pub fn register(&mut self, provider: Box<dyn NetworkProvider>) {
        self.providers.push(provider);
    }

    pub fn provider_for(&self, uri: &NetworkUri) -> Option<&dyn NetworkProvider> {
        self.providers
            .iter()
            .find(|provider| provider.schemes().contains(&uri.scheme))
            .map(|provider| provider.as_ref())
    }

    pub fn open(&self, uri: &NetworkUri) -> Result<Vec<Entry>, NetworkError> {
        let provider = self.provider_for(uri).ok_or_else(|| {
            NetworkError::NoProvider(format!("没有可用于 {}:// 的提供方", uri.scheme.as_str()))
        })?;
        let entries = provider.open(uri)?;
        Ok(entries
            .into_iter()
            .map(|remote| Entry {
                id: EntryId::Network {
                    uri: format!("{}/{}", uri.raw.trim_end_matches('/'), remote.name),
                },
                path: format!("{}/{}", uri.raw.trim_end_matches('/'), remote.name).into(),
                hidden: remote.name.starts_with('.'),
                name: remote.name,
                kind: remote.kind,
                size: remote.size,
                modified: None,
                symlink: false,
            })
            .collect())
    }
}

/// Deterministic in-memory provider used by tests and offline fixtures. It
/// never mounts, discovers, or writes to remote locations.
pub struct MemoryNetworkProvider {
    id: String,
    schemes: Vec<NetworkScheme>,
    directories: Mutex<HashMap<String, Vec<RemoteEntry>>>,
    failure: Mutex<Option<NetworkError>>,
}

impl MemoryNetworkProvider {
    pub fn new(id: &str, schemes: Vec<NetworkScheme>) -> Self {
        Self {
            id: id.to_string(),
            schemes,
            directories: Mutex::new(HashMap::new()),
            failure: Mutex::new(None),
        }
    }

    pub fn with_directory(self, uri: &str, entries: Vec<RemoteEntry>) -> Self {
        self.directories
            .lock()
            .unwrap()
            .insert(uri.trim_end_matches('/').to_string(), entries);
        self
    }

    pub fn set_failure(&self, failure: Option<NetworkError>) {
        *self.failure.lock().unwrap() = failure;
    }

    pub fn set_directory(&self, uri: &str, entries: Vec<RemoteEntry>) {
        self.directories
            .lock()
            .unwrap()
            .insert(uri.trim_end_matches('/').to_string(), entries);
    }
}

impl NetworkProvider for MemoryNetworkProvider {
    fn provider_id(&self) -> &str {
        &self.id
    }

    fn schemes(&self) -> &[NetworkScheme] {
        &self.schemes
    }

    fn open(&self, uri: &NetworkUri) -> Result<Vec<RemoteEntry>, NetworkError> {
        if let Some(failure) = self.failure.lock().unwrap().clone() {
            return Err(failure);
        }
        let key = uri.raw.trim_end_matches('/').to_string();
        match self.directories.lock().unwrap().get(&key) {
            Some(entries) => Ok(entries.clone()),
            None => Err(NetworkError::AccessDenied(format!(
                "当前登录无权访问 {key}"
            ))),
        }
    }
}

pub fn network_location(uri: NetworkUri) -> NetworkLocation {
    NetworkLocation { uri }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::parse_network_address;

    fn provider() -> MemoryNetworkProvider {
        MemoryNetworkProvider::new("fixture", vec![NetworkScheme::Smb, NetworkScheme::Sftp])
            .with_directory(
                "smb://nas/share",
                vec![
                    RemoteEntry {
                        name: "docs".into(),
                        kind: EntryKind::Directory,
                        size: None,
                    },
                    RemoteEntry {
                        name: "readme.txt".into(),
                        kind: EntryKind::File,
                        size: Some(12),
                    },
                ],
            )
            .with_directory("sftp://nas/empty", Vec::new())
    }

    #[test]
    fn opens_authorized_directory_and_reports_empty_as_empty() {
        let mut registry = NetworkRegistry::new();
        registry.register(Box::new(provider()));
        let uri = parse_network_address("smb://nas/share").unwrap();
        let entries = registry.open(&uri).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(matches!(entries[0].id, EntryId::Network { .. }));
        let empty = registry
            .open(&parse_network_address("sftp://nas/empty").unwrap())
            .unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn distinguishes_missing_provider_and_access_denied() {
        let mut registry = NetworkRegistry::new();
        let no_provider = registry
            .open(&parse_network_address("smb://nas/share").unwrap())
            .unwrap_err();
        assert!(matches!(no_provider, NetworkError::NoProvider(_)));
        registry.register(Box::new(provider()));
        let denied = registry
            .open(&parse_network_address("smb://nas/private").unwrap())
            .unwrap_err();
        assert!(matches!(denied, NetworkError::AccessDenied(_)));
    }

    #[test]
    fn provider_failure_reports_disconnect_without_cached_entries() {
        let mut registry = NetworkRegistry::new();
        let memory = provider();
        memory.set_failure(Some(NetworkError::Disconnected("连接已中断".into())));
        registry.register(Box::new(memory));
        let error = registry
            .open(&parse_network_address("smb://nas/share").unwrap())
            .unwrap_err();
        assert!(matches!(error, NetworkError::Disconnected(_)));
    }
}
