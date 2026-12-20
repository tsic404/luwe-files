use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Location {
    Local(LocalLocation),
    Network(NetworkLocation),
    DocumentGrant(DocumentLocation),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LocalLocation {
    pub path: PathBuf,
}

impl LocalLocation {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NetworkLocation {
    pub uri: NetworkUri,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NetworkUri {
    pub scheme: NetworkScheme,
    pub host: String,
    pub path: String,
    pub raw: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NetworkScheme {
    Smb,
    Sftp,
}

impl NetworkScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            NetworkScheme::Smb => "smb",
            NetworkScheme::Sftp => "sftp",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocumentLocation {
    pub id: String,
    pub display: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationKind {
    Local,
    Network,
    DocumentGrant,
}

impl Location {
    pub fn kind(&self) -> LocationKind {
        match self {
            Location::Local(_) => LocationKind::Local,
            Location::Network(_) => LocationKind::Network,
            Location::DocumentGrant(_) => LocationKind::DocumentGrant,
        }
    }

    pub fn local_path(&self) -> Option<&Path> {
        match self {
            Location::Local(local) => Some(local.path.as_path()),
            _ => None,
        }
    }

    pub fn display_name(&self, home: Option<&Path>) -> String {
        match self {
            Location::Local(local) => {
                if let Some(name) = local.path.file_name().and_then(|name| name.to_str()) {
                    if local.path == Path::new("/") {
                        return "根目录".to_string();
                    }
                    return name.to_string();
                }
                if home.is_some_and(|home| local.path == home) {
                    return "主目录".to_string();
                }
                local.path.display().to_string()
            }
            Location::Network(network) => network.uri.raw.clone(),
            Location::DocumentGrant(document) => document.display.clone(),
        }
    }

    pub fn display_path(&self, home: Option<&Path>) -> String {
        match self {
            Location::Local(local) => display_path(&local.path, home),
            Location::Network(network) => network.uri.raw.clone(),
            Location::DocumentGrant(document) => document.display.clone(),
        }
    }
}

pub fn display_path(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home {
        if path == home {
            return "~".to_string();
        }
        if let Ok(rest) = path.strip_prefix(home) {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressTarget {
    Local(PathBuf),
    Network(NetworkUri),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    Empty,
    InvalidAddress(String),
    UnsupportedScheme(String),
    NotAbsolute(String),
}

impl AddressError {
    pub fn reason(&self) -> String {
        match self {
            AddressError::Empty => "请输入目录地址或网络地址".to_string(),
            AddressError::InvalidAddress(detail) => format!("地址无效：{detail}"),
            AddressError::UnsupportedScheme(scheme) => {
                format!("不支持的网络地址类型：{scheme}://")
            }
            AddressError::NotAbsolute(value) => format!("请输入绝对目录路径：{value}"),
        }
    }
}

pub fn parse_address(input: &str) -> Result<AddressTarget, AddressError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AddressError::Empty);
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        let network_scheme = match lower.as_str() {
            "smb" => NetworkScheme::Smb,
            "sftp" => NetworkScheme::Sftp,
            _ => return Err(AddressError::UnsupportedScheme(lower)),
        };
        let uri = parse_network_parts(network_scheme, rest, trimmed)?;
        return Ok(AddressTarget::Network(uri));
    }
    if trimmed.starts_with('/') {
        return Ok(AddressTarget::Local(PathBuf::from(trimmed)));
    }
    Err(AddressError::NotAbsolute(trimmed.to_string()))
}

pub fn parse_network_address(input: &str) -> Result<NetworkUri, AddressError> {
    match parse_address(input)? {
        AddressTarget::Network(uri) => Ok(uri),
        AddressTarget::Local(_) => Err(AddressError::InvalidAddress(
            "网络位置需要 smb:// 或 sftp:// 地址".to_string(),
        )),
    }
}

fn parse_network_parts(
    scheme: NetworkScheme,
    rest: &str,
    raw: &str,
) -> Result<NetworkUri, AddressError> {
    let rest = rest.trim_end_matches('/');
    let (host, path) = match rest.split_once('/') {
        Some((host, path)) => (host, path.to_string()),
        None => (rest, String::new()),
    };
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(AddressError::InvalidAddress(
            "网络地址缺少主机名".to_string(),
        ));
    }
    if scheme == NetworkScheme::Smb && path.is_empty() {
        return Err(AddressError::InvalidAddress(
            "smb 地址需要共享名".to_string(),
        ));
    }
    Ok(NetworkUri {
        scheme,
        host: host.to_string(),
        path,
        raw: raw.to_string(),
    })
}

pub fn parse_network_uri(raw: &str) -> Option<NetworkUri> {
    parse_network_address(raw).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub label: String,
    pub location: Location,
}

pub fn breadcrumbs(location: &Location, home: Option<&Path>) -> Vec<Crumb> {
    match location {
        Location::Local(local) => {
            let mut crumbs = Vec::new();
            let path = local.path.as_path();
            if let Some(home) = home {
                if path == home {
                    crumbs.push(Crumb {
                        label: "主目录".to_string(),
                        location: Location::Local(LocalLocation::new(home)),
                    });
                    return crumbs;
                }
                if let Ok(rest) = path.strip_prefix(home) {
                    crumbs.push(Crumb {
                        label: "主目录".to_string(),
                        location: Location::Local(LocalLocation::new(home)),
                    });
                    let mut current = home.to_path_buf();
                    for component in rest.components() {
                        current.push(component);
                        crumbs.push(Crumb {
                            label: component.as_os_str().to_string_lossy().to_string(),
                            location: Location::Local(LocalLocation::new(current.clone())),
                        });
                    }
                    return crumbs;
                }
            }
            crumbs.push(Crumb {
                label: "根目录".to_string(),
                location: Location::Local(LocalLocation::new("/")),
            });
            let mut current = PathBuf::from("/");
            for component in path.components() {
                if component == std::path::Component::RootDir {
                    continue;
                }
                current.push(component);
                crumbs.push(Crumb {
                    label: component.as_os_str().to_string_lossy().to_string(),
                    location: Location::Local(LocalLocation::new(current.clone())),
                });
            }
            crumbs
        }
        Location::Network(network) => {
            let mut crumbs = vec![Crumb {
                label: "网络位置".to_string(),
                location: Location::Network(NetworkLocation {
                    uri: NetworkUri {
                        scheme: network.uri.scheme,
                        host: String::new(),
                        path: String::new(),
                        raw: format!("{}://", network.uri.scheme.as_str()),
                    },
                }),
            }];
            crumbs.push(Crumb {
                label: network.uri.host.clone(),
                location: Location::Network(NetworkLocation {
                    uri: NetworkUri {
                        scheme: network.uri.scheme,
                        host: network.uri.host.clone(),
                        path: String::new(),
                        raw: format!("{}://{}", network.uri.scheme.as_str(), network.uri.host),
                    },
                }),
            });
            let mut current = network.uri.host.clone();
            for segment in network.uri.path.split('/').filter(|s| !s.is_empty()) {
                current.push('/');
                current.push_str(segment);
                crumbs.push(Crumb {
                    label: segment.to_string(),
                    location: Location::Network(NetworkLocation {
                        uri: NetworkUri {
                            scheme: network.uri.scheme,
                            host: network.uri.host.clone(),
                            path: current
                                .strip_prefix(&format!("{}/", network.uri.host))
                                .unwrap_or("")
                                .to_string(),
                            raw: format!("{}://{}", network.uri.scheme.as_str(), current),
                        },
                    }),
                });
            }
            crumbs
        }
        Location::DocumentGrant(document) => vec![Crumb {
            label: document.display.clone(),
            location: location.clone(),
        }],
    }
}

pub fn collapse_breadcrumbs(crumbs: &[Crumb], max_visible: usize) -> (Vec<Crumb>, Vec<Crumb>) {
    if max_visible == 0 || crumbs.len() <= max_visible {
        return (Vec::new(), crumbs.to_vec());
    }
    let keep = max_visible.max(1);
    let split = crumbs.len() - keep;
    (crumbs[..split].to_vec(), crumbs[split..].to_vec())
}

pub fn parent_location(location: &Location) -> Option<Location> {
    match location {
        Location::Local(local) => local
            .path
            .parent()
            .map(|parent| Location::Local(LocalLocation::new(parent))),
        Location::Network(network) => {
            let mut uri = network.uri.clone();
            if let Some((_, parent)) = uri.path.rsplit_once('/') {
                uri.path = parent.to_string();
                uri.raw = format!("{}://{}/{}", uri.scheme.as_str(), uri.host, uri.path);
                Some(Location::Network(NetworkLocation { uri }))
            } else if !uri.path.is_empty() {
                uri.path.clear();
                uri.raw = format!("{}://{}", uri.scheme.as_str(), uri.host);
                Some(Location::Network(NetworkLocation { uri }))
            } else {
                None
            }
        }
        Location::DocumentGrant(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_absolute_paths_with_spaces() {
        let parsed = parse_address("/home/user/芦苇 资料").unwrap();
        assert_eq!(
            parsed,
            AddressTarget::Local(PathBuf::from("/home/user/芦苇 资料"))
        );
    }

    #[test]
    fn parses_supported_network_addresses_and_rejects_others() {
        let smb = parse_address("smb://nas/share/docs").unwrap();
        match smb {
            AddressTarget::Network(uri) => {
                assert_eq!(uri.scheme, NetworkScheme::Smb);
                assert_eq!(uri.host, "nas");
                assert_eq!(uri.path, "share/docs");
            }
            _ => panic!("expected network address"),
        }
        let sftp = parse_address("sftp://host/var/data").unwrap();
        assert!(matches!(sftp, AddressTarget::Network(_)));
        assert_eq!(
            parse_address("ftp://host/data").unwrap_err(),
            AddressError::UnsupportedScheme("ftp".to_string())
        );
        assert!(matches!(
            parse_address("smb://nas"),
            Err(AddressError::InvalidAddress(_))
        ));
        assert!(matches!(
            parse_address("relative/path"),
            Err(AddressError::NotAbsolute(_))
        ));
        assert_eq!(parse_address("   ").unwrap_err(), AddressError::Empty);
    }

    #[test]
    fn builds_breadcrumbs_for_home_and_root_paths() {
        let home = Path::new("/home/tsic");
        let location = Location::Local(LocalLocation::new("/home/tsic/项目/光谱 素材"));
        let crumbs = breadcrumbs(&location, Some(home));
        let labels: Vec<&str> = crumbs.iter().map(|crumb| crumb.label.as_str()).collect();
        assert_eq!(labels, vec!["主目录", "项目", "光谱 素材"]);
        assert_eq!(
            crumbs[2].location,
            Location::Local(LocalLocation::new("/home/tsic/项目/光谱 素材"))
        );
        let (overflow, visible) = collapse_breadcrumbs(&crumbs, 2);
        assert_eq!(overflow.len(), 1);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[1].label, "光谱 素材");
    }
}
