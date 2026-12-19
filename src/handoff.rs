use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::filesystem::local::{FileIdentity, LocalFs, VolumeInstance};
use crate::location::Location;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginContext {
    pub login_id: String,
    pub user_id: String,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffContext {
    login: LoginContext,
    caller_window: String,
}

impl HandoffContext {
    pub fn verified(
        login: LoginContext,
        caller_window: impl Into<String>,
    ) -> Result<Self, HandoffRejection> {
        let caller_window = caller_window.into();
        let valid = verified_token(&login.login_id)
            && verified_token(&login.user_id)
            && verified_token(&login.session_id)
            && verified_token(&caller_window);
        if !valid {
            return Err(HandoffRejection::CannotOpenInSession);
        }
        Ok(Self {
            login,
            caller_window,
        })
    }

    pub fn login(&self) -> &LoginContext {
        &self.login
    }

    pub fn caller_window(&self) -> &str {
        &self.caller_window
    }
}

fn verified_token(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed,
            "current" | "login-current" | "session-current" | "files-window" | "unverified"
        )
        && !trimmed.starts_with("unverified-")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationOrigin {
    VerifiedLocal,
    NetworkMapped,
    DocumentGrantExport,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestId(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalDirectoryBinding {
    pub path: PathBuf,
    pub identity: FileIdentity,
    pub volume: VolumeInstance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationType {
    Local,
    Network,
    DocumentGrant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRequest {
    pub login: LoginContext,
    pub request_id: RequestId,
    pub caller_window: String,
    pub location_type: LocationType,
    pub binding: LocalDirectoryBinding,
    pub display_value: Option<String>,
    pub target: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffRejection {
    LocationTypeUnsupported,
    PermissionDenied,
    DirectoryChanged,
    VolumeUnmounted,
    CannotOpenInSession,
}

impl HandoffRejection {
    pub fn label(&self) -> &'static str {
        match self {
            HandoffRejection::LocationTypeUnsupported => "位置类型不支持",
            HandoffRejection::PermissionDenied => "权限不足",
            HandoffRejection::DirectoryChanged => "目录已变",
            HandoffRejection::VolumeUnmounted => "卷已卸载",
            HandoffRejection::CannotOpenInSession => "无法在此会话打开",
        }
    }
}

pub trait HandoffFs {
    fn is_directory(&self, path: &Path) -> bool;
    fn has_traversal(&self, path: &Path) -> bool;
    fn identity(&self, path: &Path) -> Result<FileIdentity, String>;
    fn volume_instance(&self, path: &Path) -> Result<VolumeInstance, String>;
    fn location_origin(&self, path: &Path) -> Result<LocationOrigin, String>;
}

pub struct RealHandoffFs;

impl HandoffFs for RealHandoffFs {
    fn is_directory(&self, path: &Path) -> bool {
        LocalFs::is_directory(path)
    }

    fn has_traversal(&self, path: &Path) -> bool {
        LocalFs::has_traversal(path)
    }

    fn identity(&self, path: &Path) -> Result<FileIdentity, String> {
        LocalFs::identity(path)
    }

    fn volume_instance(&self, path: &Path) -> Result<VolumeInstance, String> {
        LocalFs::volume_instance(path).ok_or_else(|| "无法核实卷实例".to_string())
    }

    fn location_origin(&self, path: &Path) -> Result<LocationOrigin, String> {
        Ok(mount_origin(path))
    }
}

fn mount_origin(path: &Path) -> LocationOrigin {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return LocationOrigin::Unknown;
    };
    let Ok(mountinfo) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return LocationOrigin::Unknown;
    };
    let mut best: Option<(usize, String)> = None;
    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = left.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        let mount_point = PathBuf::from(decode_octal_mount_escape(fields[4]));
        if !canonical.starts_with(&mount_point) {
            continue;
        }
        let fstype = right
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let length = mount_point.as_os_str().len();
        if best.as_ref().is_none_or(|(current, _)| length > *current) {
            best = Some((length, fstype));
        }
    }
    match best.map(|(_, fstype)| fstype) {
        Some(fstype) if fstype.starts_with("fuse.portal") || fstype.contains("document-portal") => {
            LocationOrigin::DocumentGrantExport
        }
        Some(fstype)
            if fstype.starts_with("fuse.")
                || matches!(
                    fstype.as_str(),
                    "nfs"
                        | "nfs4"
                        | "cifs"
                        | "smb3"
                        | "smbfs"
                        | "9p"
                        | "virtiofs"
                        | "ceph"
                        | "afs"
                        | "davfs"
                        | "davfs2"
                ) =>
        {
            LocationOrigin::NetworkMapped
        }
        Some(fstype)
            if matches!(
                fstype.as_str(),
                "ext2"
                    | "ext3"
                    | "ext4"
                    | "xfs"
                    | "btrfs"
                    | "f2fs"
                    | "jfs"
                    | "reiserfs"
                    | "vfat"
                    | "exfat"
                    | "ntfs"
                    | "ntfs3"
                    | "hfsplus"
                    | "zfs"
                    | "tmpfs"
                    | "ramfs"
                    | "overlay"
                    | "devtmpfs"
            ) =>
        {
            LocationOrigin::VerifiedLocal
        }
        _ => LocationOrigin::Unknown,
    }
}

fn decode_octal_mount_escape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 4], 8) {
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

/// Captures the semantic fields required by C-129. Only a verified local
/// directory with traversal permission is accepted; the display value is
/// carried for feedback only and never used to verify or execute.
pub fn build_handoff_request(
    context: &HandoffContext,
    request_id: RequestId,
    location: &Location,
    display_value: Option<String>,
    fs: &dyn HandoffFs,
) -> Result<HandoffRequest, HandoffRejection> {
    let path = match location {
        Location::Local(local) => local.path.clone(),
        Location::Network(_) | Location::DocumentGrant(_) => {
            return Err(HandoffRejection::LocationTypeUnsupported)
        }
    };
    if !path.is_absolute() {
        return Err(HandoffRejection::LocationTypeUnsupported);
    }
    match fs.location_origin(&path) {
        Ok(LocationOrigin::VerifiedLocal) => {}
        Ok(LocationOrigin::NetworkMapped) | Ok(LocationOrigin::DocumentGrantExport) => {
            return Err(HandoffRejection::LocationTypeUnsupported)
        }
        Ok(LocationOrigin::Unknown) | Err(_) => return Err(HandoffRejection::CannotOpenInSession),
    }
    if !fs.is_directory(&path) {
        // A missing directory can mean the volume is gone or the directory
        // was replaced; both are checked before rejecting as "changed".
        return Err(match fs.volume_instance(&path) {
            Ok(_) => HandoffRejection::DirectoryChanged,
            Err(_) => HandoffRejection::VolumeUnmounted,
        });
    }
    if !fs.has_traversal(&path) {
        return Err(HandoffRejection::PermissionDenied);
    }
    let identity = fs
        .identity(&path)
        .map_err(|_| HandoffRejection::DirectoryChanged)?;
    let volume = fs
        .volume_instance(&path)
        .map_err(|_| HandoffRejection::VolumeUnmounted)?;
    if !volume.is_verifiable() || identity.device != volume.device {
        return Err(HandoffRejection::CannotOpenInSession);
    }
    Ok(HandoffRequest {
        login: context.login().clone(),
        request_id,
        caller_window: context.caller_window().to_string(),
        location_type: LocationType::Local,
        binding: LocalDirectoryBinding {
            path,
            identity,
            volume,
        },
        display_value,
        target: "luwe-terminal",
    })
}

pub fn verify_handoff_binding(
    request: &HandoffRequest,
    fs: &dyn HandoffFs,
) -> Result<(), HandoffRejection> {
    let binding = &request.binding;
    match fs.location_origin(&binding.path) {
        Ok(LocationOrigin::VerifiedLocal) => {}
        Ok(LocationOrigin::NetworkMapped) | Ok(LocationOrigin::DocumentGrantExport) => {
            return Err(HandoffRejection::LocationTypeUnsupported)
        }
        Ok(LocationOrigin::Unknown) | Err(_) => return Err(HandoffRejection::CannotOpenInSession),
    }
    if !fs.is_directory(&binding.path) {
        return Err(match fs.volume_instance(&binding.path) {
            Ok(_) => HandoffRejection::DirectoryChanged,
            Err(_) => HandoffRejection::VolumeUnmounted,
        });
    }
    if !fs.has_traversal(&binding.path) {
        return Err(HandoffRejection::PermissionDenied);
    }
    let identity = fs
        .identity(&binding.path)
        .map_err(|_| HandoffRejection::DirectoryChanged)?;
    if !identity.matches(&binding.identity) {
        return Err(HandoffRejection::DirectoryChanged);
    }
    let volume = fs
        .volume_instance(&binding.path)
        .map_err(|_| HandoffRejection::VolumeUnmounted)?;
    if !volume.is_verifiable() {
        return Err(HandoffRejection::CannotOpenInSession);
    }
    if volume != binding.volume {
        return Err(HandoffRejection::VolumeUnmounted);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    DirectoryChanged,
    VolumeUnmounted,
    PermissionDenied,
    LocationTypeUnsupported,
    CannotOpenInSession,
    TerminalLaunchFailed,
}

impl FailureReason {
    pub fn label(self) -> &'static str {
        match self {
            FailureReason::DirectoryChanged => "目录已变",
            FailureReason::VolumeUnmounted => "卷已卸载",
            FailureReason::PermissionDenied => "权限不足",
            FailureReason::LocationTypeUnsupported => "位置类型不支持",
            FailureReason::CannotOpenInSession => "无法在此会话打开",
            FailureReason::TerminalLaunchFailed => "终端启动失败",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchReceipt {
    Queued { operation_id: String },
    Dispatched { operation_id: String },
    AlreadyKnown { operation_id: String },
    // The dispatch call returned without a verifiable receipt. The operation
    // may or may not have started, so the caller must not treat it as either.
    NoReceipt,
    Failed(FailureReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReceipt {
    CancelledBeforeDispatch,
    DispatchAlreadyStarted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryReceipt {
    Pending,
    Dispatched,
    Entered { display_path: Option<String> },
    Cancelled,
    Failed(FailureReason),
    NoReceipt,
}

/// Replaceable adapter for the Session dispatch contract (C-2/C-130). The
/// concrete Session IPC is pending integration; tests use `ScriptedSession`.
pub trait SessionDispatch {
    fn dispatch(&self, request: &HandoffRequest) -> DispatchReceipt;
    fn cancel(&self, request_id: &RequestId) -> CancelReceipt;
    fn query(&self, request_id: &RequestId) -> QueryReceipt;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffStage {
    Pending { operation_id: Option<String> },
    Dispatched { operation_id: Option<String> },
    Entered { display_path: Option<String> },
    Cancelled,
    Unknown,
    Failed(FailureReason),
}

impl HandoffStage {
    pub fn title(&self) -> String {
        match self {
            HandoffStage::Pending { .. } => "正在请求打开终端".to_string(),
            HandoffStage::Dispatched { .. } => "已提交打开终端".to_string(),
            HandoffStage::Entered { .. } => "终端已进入目录".to_string(),
            HandoffStage::Cancelled => "已取消".to_string(),
            HandoffStage::Unknown => "结果不明".to_string(),
            HandoffStage::Failed(reason) => reason.label().to_string(),
        }
    }

    pub fn can_cancel(&self) -> bool {
        matches!(self, HandoffStage::Pending { .. })
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            HandoffStage::Entered { .. } | HandoffStage::Cancelled | HandoffStage::Failed(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffOperation {
    pub request: HandoffRequest,
    pub stage: HandoffStage,
    pub dispatch_count: u32,
    pub query_count: u32,
}

#[derive(Debug, Default)]
pub struct HandoffController {
    active: Option<HandoffOperation>,
    history: Vec<HandoffOperation>,
}

impl HandoffController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active(&self) -> Option<&HandoffOperation> {
        self.active.as_ref()
    }

    pub fn history(&self) -> &[HandoffOperation] {
        &self.history
    }

    /// True when the active operation targets the same login, caller window and
    /// directory binding, regardless of the request id the caller would mint.
    pub fn active_matches(&self, request: &HandoffRequest) -> bool {
        self.active.as_ref().is_some_and(|active| {
            !active.stage.is_terminal()
                && active.request.login == request.login
                && active.request.caller_window == request.caller_window
                && active.request.binding == request.binding
        })
    }

    /// Starts one request. Repeating the same request id (for example after a
    /// refresh or repeated activation) never dispatches again.
    pub fn begin(
        &mut self,
        request: HandoffRequest,
        session: &dyn SessionDispatch,
    ) -> HandoffStage {
        if let Some(active) = &self.active {
            if active.request.request_id == request.request_id {
                return active.stage.clone();
            }
            if !active.stage.is_terminal()
                && active.request.login == request.login
                && active.request.caller_window == request.caller_window
                && active.request.binding == request.binding
            {
                return active.stage.clone();
            }
            let previous = self.active.take().unwrap();
            self.history.push(previous);
        }
        let receipt = session.dispatch(&request);
        let stage = match receipt {
            DispatchReceipt::Queued { operation_id } => HandoffStage::Pending {
                operation_id: Some(operation_id),
            },
            DispatchReceipt::Dispatched { operation_id } => HandoffStage::Dispatched {
                operation_id: Some(operation_id),
            },
            DispatchReceipt::AlreadyKnown { operation_id } => {
                match session.query(&request.request_id) {
                    QueryReceipt::Dispatched => HandoffStage::Dispatched {
                        operation_id: Some(operation_id),
                    },
                    QueryReceipt::Entered { display_path } => {
                        HandoffStage::Entered { display_path }
                    }
                    QueryReceipt::Cancelled => HandoffStage::Cancelled,
                    QueryReceipt::Failed(reason) => HandoffStage::Failed(reason),
                    QueryReceipt::Pending | QueryReceipt::NoReceipt => HandoffStage::Pending {
                        operation_id: Some(operation_id),
                    },
                }
            }
            DispatchReceipt::NoReceipt => HandoffStage::Unknown,
            DispatchReceipt::Failed(reason) => HandoffStage::Failed(reason),
        };
        self.active = Some(HandoffOperation {
            request,
            stage: stage.clone(),
            dispatch_count: 1,
            query_count: 0,
        });
        stage
    }

    /// Cancels only while dispatch has not been confirmed. If dispatch already
    /// started, the operation stays dispatched and closing the prompt never
    /// terminates it.
    pub fn cancel(&mut self, session: &dyn SessionDispatch) -> Option<HandoffStage> {
        let active = self.active.as_mut()?;
        if !active.stage.can_cancel() {
            return Some(active.stage.clone());
        }
        match session.cancel(&active.request.request_id) {
            CancelReceipt::CancelledBeforeDispatch => {
                active.stage = HandoffStage::Cancelled;
            }
            CancelReceipt::DispatchAlreadyStarted => {
                active.stage = HandoffStage::Dispatched { operation_id: None };
            }
            CancelReceipt::Unknown => {
                let receipt = session.query(&active.request.request_id);
                active.query_count += 1;
                active.stage = stage_from_query(receipt);
            }
        }
        Some(active.stage.clone())
    }

    /// Queries the original request id only; never re-dispatches.
    pub fn refresh(&mut self, session: &dyn SessionDispatch) -> Option<HandoffStage> {
        let active = self.active.as_mut()?;
        if active.stage.is_terminal() {
            return Some(active.stage.clone());
        }
        active.query_count += 1;
        let receipt = session.query(&active.request.request_id);
        active.stage = stage_from_query(receipt);
        Some(active.stage.clone())
    }

    /// Applies a late receipt only to the operation it names. Receipts for an
    /// old request never change a newer active operation.
    pub fn apply_receipt(&mut self, request_id: &RequestId, receipt: QueryReceipt) -> bool {
        if let Some(active) = self.active.as_mut() {
            if &active.request.request_id == request_id {
                active.stage = stage_from_query(receipt);
                return true;
            }
        }
        if let Some(historical) = self
            .history
            .iter_mut()
            .find(|operation| &operation.request.request_id == request_id)
        {
            historical.stage = stage_from_query(receipt);
            return true;
        }
        false
    }

    /// Closing a result prompt only dismisses the feedback; it never cancels
    /// or terminates an operation that has already been dispatched.
    pub fn dismiss_feedback(&mut self) {
        // The operation stays in history/active so it can still be queried.
    }
}

fn stage_from_query(receipt: QueryReceipt) -> HandoffStage {
    match receipt {
        QueryReceipt::Pending => HandoffStage::Pending { operation_id: None },
        QueryReceipt::Dispatched => HandoffStage::Dispatched { operation_id: None },
        QueryReceipt::Entered { display_path } => HandoffStage::Entered { display_path },
        QueryReceipt::Cancelled => HandoffStage::Cancelled,
        QueryReceipt::Failed(reason) => HandoffStage::Failed(reason),
        QueryReceipt::NoReceipt => HandoffStage::Unknown,
    }
}

/// Deterministic fixture for the pending Session contract. It records every
/// call and plays back configured receipts in order.
pub struct ScriptedSession {
    state: Mutex<ScriptedState>,
}

#[derive(Default)]
struct ScriptedState {
    dispatch_receipts: VecDeque<DispatchReceipt>,
    cancel_receipts: VecDeque<CancelReceipt>,
    query_receipts: VecDeque<QueryReceipt>,
    dispatch_calls: Vec<RequestId>,
    cancel_calls: Vec<RequestId>,
    query_calls: Vec<RequestId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCounts {
    pub dispatch: usize,
    pub cancel: usize,
    pub query: usize,
}

impl ScriptedSession {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ScriptedState::default()),
        }
    }

    pub fn push_dispatch(&self, receipt: DispatchReceipt) {
        self.state
            .lock()
            .unwrap()
            .dispatch_receipts
            .push_back(receipt);
    }

    pub fn push_cancel(&self, receipt: CancelReceipt) {
        self.state
            .lock()
            .unwrap()
            .cancel_receipts
            .push_back(receipt);
    }

    pub fn push_query(&self, receipt: QueryReceipt) {
        self.state.lock().unwrap().query_receipts.push_back(receipt);
    }

    pub fn counts(&self) -> SessionCounts {
        let state = self.state.lock().unwrap();
        SessionCounts {
            dispatch: state.dispatch_calls.len(),
            cancel: state.cancel_calls.len(),
            query: state.query_calls.len(),
        }
    }

    pub fn dispatch_calls(&self) -> Vec<RequestId> {
        self.state.lock().unwrap().dispatch_calls.clone()
    }
}

impl Default for ScriptedSession {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionDispatch for ScriptedSession {
    fn dispatch(&self, request: &HandoffRequest) -> DispatchReceipt {
        let mut state = self.state.lock().unwrap();
        state.dispatch_calls.push(request.request_id.clone());
        state
            .dispatch_receipts
            .pop_front()
            .unwrap_or(DispatchReceipt::Queued {
                operation_id: "op-default".to_string(),
            })
    }

    fn cancel(&self, request_id: &RequestId) -> CancelReceipt {
        let mut state = self.state.lock().unwrap();
        state.cancel_calls.push(request_id.clone());
        state
            .cancel_receipts
            .pop_front()
            .unwrap_or(CancelReceipt::CancelledBeforeDispatch)
    }

    fn query(&self, request_id: &RequestId) -> QueryReceipt {
        let mut state = self.state.lock().unwrap();
        state.query_calls.push(request_id.clone());
        state
            .query_receipts
            .pop_front()
            .unwrap_or(QueryReceipt::NoReceipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::LocalLocation;
    use std::fs;

    struct FixtureFs {
        dir: PathBuf,
        traversal: bool,
        volume_available: bool,
        volume: VolumeInstance,
        origin: LocationOrigin,
        identity: FileIdentity,
    }

    impl HandoffFs for FixtureFs {
        fn is_directory(&self, path: &Path) -> bool {
            self.volume_available && path == self.dir && path.is_dir()
        }
        fn has_traversal(&self, _path: &Path) -> bool {
            self.traversal
        }
        fn identity(&self, _path: &Path) -> Result<FileIdentity, String> {
            Ok(self.identity)
        }
        fn volume_instance(&self, _path: &Path) -> Result<VolumeInstance, String> {
            if self.volume_available {
                Ok(self.volume.clone())
            } else {
                Err("卷已卸载".to_string())
            }
        }
        fn location_origin(&self, _path: &Path) -> Result<LocationOrigin, String> {
            Ok(self.origin)
        }
    }

    fn login() -> LoginContext {
        LoginContext {
            login_id: "login-a".into(),
            user_id: "alice".into(),
            session_id: "session-1".into(),
        }
    }

    fn context(window: &str) -> HandoffContext {
        HandoffContext::verified(login(), window).unwrap()
    }

    fn setup(name: &str) -> (PathBuf, FixtureFs) {
        let root =
            std::env::temp_dir().join(format!("luwe-files-handoff-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("芦苇 资料");
        fs::create_dir_all(&dir).unwrap();
        let fs = FixtureFs {
            dir: dir.clone(),
            traversal: true,
            volume_available: true,
            volume: VolumeInstance {
                id: "dev:11".into(),
                mount_point: root.clone(),
                device: 11,
                mount_id: 11,
            },
            origin: LocationOrigin::VerifiedLocal,
            identity: FileIdentity {
                device: 11,
                inode: 22,
            },
        };
        (dir, fs)
    }

    #[test]
    fn captures_semantic_fields_for_local_directory_with_spaces() {
        let (dir, fs) = setup("fields");
        let location = Location::Local(LocalLocation::new(&dir));
        let request = build_handoff_request(
            &context("window-1"),
            RequestId("req-1".into()),
            &location,
            Some("芦苇 资料".into()),
            &fs,
        )
        .unwrap();
        assert_eq!(request.login.login_id, "login-a");
        assert_eq!(request.request_id.0, "req-1");
        assert_eq!(request.location_type, LocationType::Local);
        assert_eq!(request.binding.path, dir);
        assert_eq!(request.binding.identity.device, 11);
        assert_eq!(request.binding.volume.id, "dev:11");
        assert_eq!(request.display_value.as_deref(), Some("芦苇 资料"));
        assert_eq!(request.target, "luwe-terminal");
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn rejects_remote_document_grant_no_permission_and_stale_locations() {
        let (dir, mut fs) = setup("reject");
        let network = Location::Network(crate::location::NetworkLocation {
            uri: crate::location::parse_network_address("sftp://nas/data").unwrap(),
        });
        assert_eq!(
            build_handoff_request(&context("w"), RequestId("r".into()), &network, None, &fs)
                .unwrap_err(),
            HandoffRejection::LocationTypeUnsupported
        );
        let document = Location::DocumentGrant(crate::location::DocumentLocation {
            id: "doc-1".into(),
            display: "报告.pdf".into(),
        });
        assert_eq!(
            build_handoff_request(&context("w"), RequestId("r".into()), &document, None, &fs)
                .unwrap_err(),
            HandoffRejection::LocationTypeUnsupported
        );
        let local = Location::Local(LocalLocation::new(&dir));
        fs.traversal = false;
        assert_eq!(
            build_handoff_request(&context("w"), RequestId("r".into()), &local, None, &fs)
                .unwrap_err(),
            HandoffRejection::PermissionDenied
        );
        fs.traversal = true;
        fs.volume_available = false;
        assert_eq!(
            build_handoff_request(&context("w"), RequestId("r".into()), &local, None, &fs)
                .unwrap_err(),
            HandoffRejection::VolumeUnmounted
        );
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn cancel_before_dispatch_wins_and_refresh_never_redispatches() {
        let (dir, fs) = setup("cancelwins");
        let location = Location::Local(LocalLocation::new(&dir));
        let request = build_handoff_request(
            &context("w"),
            RequestId("req-1".into()),
            &location,
            None,
            &fs,
        )
        .unwrap();
        let session = ScriptedSession::new();
        session.push_dispatch(DispatchReceipt::Queued {
            operation_id: "op-1".into(),
        });
        session.push_cancel(CancelReceipt::CancelledBeforeDispatch);
        let mut controller = HandoffController::new();
        assert_eq!(
            controller.begin(request.clone(), &session),
            HandoffStage::Pending {
                operation_id: Some("op-1".into())
            }
        );
        assert_eq!(controller.cancel(&session), Some(HandoffStage::Cancelled));
        controller.refresh(&session);
        controller.refresh(&session);
        let counts = session.counts();
        assert_eq!(counts.dispatch, 1);
        assert_eq!(counts.cancel, 1);
        assert_eq!(counts.query, 0);
        // Repeating the same request id never dispatches again.
        controller.begin(request, &session);
        assert_eq!(session.counts().dispatch, 1);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn dispatch_first_keeps_operation_running_after_cancel_attempt() {
        let (dir, fs) = setup("dispatchwins");
        let location = Location::Local(LocalLocation::new(&dir));
        let request = build_handoff_request(
            &context("w"),
            RequestId("req-1".into()),
            &location,
            None,
            &fs,
        )
        .unwrap();
        let session = ScriptedSession::new();
        session.push_dispatch(DispatchReceipt::Dispatched {
            operation_id: "op-1".into(),
        });
        session.push_cancel(CancelReceipt::DispatchAlreadyStarted);
        let mut controller = HandoffController::new();
        controller.begin(request, &session);
        assert_eq!(
            controller.cancel(&session),
            Some(HandoffStage::Dispatched {
                operation_id: Some("op-1".into())
            })
        );
        let active = controller.active().unwrap();
        assert!(!active.stage.can_cancel());
        controller.dismiss_feedback();
        assert_eq!(session.counts().dispatch, 1);
        assert_eq!(session.counts().cancel, 0);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn missing_receipt_reports_unknown_without_redispatch() {
        let (dir, fs) = setup("unknown");
        let location = Location::Local(LocalLocation::new(&dir));
        let request = build_handoff_request(
            &context("w"),
            RequestId("req-1".into()),
            &location,
            None,
            &fs,
        )
        .unwrap();
        let session = ScriptedSession::new();
        session.push_dispatch(DispatchReceipt::Dispatched {
            operation_id: "op-1".into(),
        });
        session.push_query(QueryReceipt::NoReceipt);
        session.push_query(QueryReceipt::NoReceipt);
        let mut controller = HandoffController::new();
        controller.begin(request, &session);
        assert_eq!(controller.refresh(&session), Some(HandoffStage::Unknown));
        assert_eq!(controller.refresh(&session), Some(HandoffStage::Unknown));
        let counts = session.counts();
        assert_eq!(counts.dispatch, 1);
        assert_eq!(counts.query, 2);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn late_receipt_only_applies_to_original_request() {
        let (dir, fs) = setup("late");
        let (other_dir, other_fs) = setup("late-other");
        let location = Location::Local(LocalLocation::new(&dir));
        let other_location = Location::Local(LocalLocation::new(&other_dir));
        let first = build_handoff_request(
            &context("w"),
            RequestId("req-1".into()),
            &location,
            None,
            &fs,
        )
        .unwrap();
        let second = build_handoff_request(
            &context("w"),
            RequestId("req-2".into()),
            &other_location,
            None,
            &other_fs,
        )
        .unwrap();
        let session = ScriptedSession::new();
        session.push_dispatch(DispatchReceipt::Dispatched {
            operation_id: "op-1".into(),
        });
        session.push_query(QueryReceipt::NoReceipt);
        session.push_dispatch(DispatchReceipt::Dispatched {
            operation_id: "op-2".into(),
        });
        let mut controller = HandoffController::new();
        controller.begin(first, &session);
        assert_eq!(controller.refresh(&session), Some(HandoffStage::Unknown));
        controller.begin(second, &session);
        assert_eq!(
            controller.active().unwrap().stage,
            HandoffStage::Dispatched {
                operation_id: Some("op-2".into())
            }
        );
        // Late receipt for the old request updates history only.
        assert!(controller.apply_receipt(
            &RequestId("req-1".into()),
            QueryReceipt::Entered {
                display_path: Some("/old".into())
            }
        ));
        assert_eq!(
            controller.active().unwrap().stage,
            HandoffStage::Dispatched {
                operation_id: Some("op-2".into())
            }
        );
        assert_eq!(
            controller.history()[0].stage,
            HandoffStage::Entered {
                display_path: Some("/old".into())
            }
        );
        assert!(
            !controller.apply_receipt(&RequestId("req-unknown".into()), QueryReceipt::Cancelled)
        );
        let _ = fs::remove_dir_all(dir.parent().unwrap());
        let _ = fs::remove_dir_all(other_dir.parent().unwrap());
    }

    #[test]
    fn failure_reasons_are_reported_verbatim() {
        let (dir, fs) = setup("reasons");
        let location = Location::Local(LocalLocation::new(&dir));
        for reason in [
            FailureReason::DirectoryChanged,
            FailureReason::VolumeUnmounted,
            FailureReason::PermissionDenied,
            FailureReason::LocationTypeUnsupported,
            FailureReason::CannotOpenInSession,
            FailureReason::TerminalLaunchFailed,
        ] {
            let request = build_handoff_request(
                &context("w"),
                RequestId(format!("req-{}", reason.label())),
                &location,
                None,
                &fs,
            )
            .unwrap();
            let session = ScriptedSession::new();
            session.push_dispatch(DispatchReceipt::Failed(reason));
            let mut controller = HandoffController::new();
            let stage = controller.begin(request, &session);
            assert_eq!(stage, HandoffStage::Failed(reason));
            assert_eq!(stage.title(), reason.label());
        }
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn rejects_unverifiable_login_and_windows() {
        for bad in [
            "",
            "current",
            "login-current",
            "session-current",
            "files-window",
            "unverified",
            "unverified-window",
        ] {
            let mut broken = login();
            broken.login_id = bad.to_string();
            assert_eq!(
                HandoffContext::verified(broken, "window-1").unwrap_err(),
                HandoffRejection::CannotOpenInSession
            );
            assert_eq!(
                HandoffContext::verified(login(), bad).unwrap_err(),
                HandoffRejection::CannotOpenInSession
            );
        }
    }

    #[test]
    fn rejects_non_local_origin_even_with_local_looking_path() {
        let (dir, mut fs) = setup("origin");
        let local = Location::Local(LocalLocation::new(&dir));
        for (origin, expected) in [
            (
                LocationOrigin::NetworkMapped,
                HandoffRejection::LocationTypeUnsupported,
            ),
            (
                LocationOrigin::DocumentGrantExport,
                HandoffRejection::LocationTypeUnsupported,
            ),
            (
                LocationOrigin::Unknown,
                HandoffRejection::CannotOpenInSession,
            ),
        ] {
            fs.origin = origin;
            assert_eq!(
                build_handoff_request(&context("w"), RequestId("r".into()), &local, None, &fs)
                    .unwrap_err(),
                expected
            );
        }
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn verify_binding_rejects_volume_generation_and_permission_changes() {
        let (dir, mut fs) = setup("generation");
        let local = Location::Local(LocalLocation::new(&dir));
        let request =
            build_handoff_request(&context("w"), RequestId("req-1".into()), &local, None, &fs)
                .unwrap();
        assert_eq!(verify_handoff_binding(&request, &fs), Ok(()));
        fs.volume.mount_id = 12;
        fs.volume.id = "mount:12:dev:11".into();
        assert_eq!(
            verify_handoff_binding(&request, &fs),
            Err(HandoffRejection::VolumeUnmounted)
        );
        fs.volume.mount_id = 11;
        fs.volume.id = "mount:11:dev:11".into();
        fs.traversal = false;
        assert_eq!(
            verify_handoff_binding(&request, &fs),
            Err(HandoffRejection::PermissionDenied)
        );
        fs.traversal = true;
        fs.identity.inode = 23;
        assert_eq!(
            verify_handoff_binding(&request, &fs),
            Err(HandoffRejection::DirectoryChanged)
        );
        fs.identity.inode = 22;
        fs.volume.mount_id = 0;
        assert_eq!(
            verify_handoff_binding(&request, &fs),
            Err(HandoffRejection::CannotOpenInSession)
        );
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn first_dispatch_without_receipt_is_unknown_and_only_queries_original() {
        let (dir, fs) = setup("first-no-receipt");
        let location = Location::Local(LocalLocation::new(&dir));
        let request = build_handoff_request(
            &context("w"),
            RequestId("req-1".into()),
            &location,
            None,
            &fs,
        )
        .unwrap();
        let session = ScriptedSession::new();
        session.push_dispatch(DispatchReceipt::NoReceipt);
        session.push_query(QueryReceipt::NoReceipt);
        let mut controller = HandoffController::new();
        assert_eq!(controller.begin(request, &session), HandoffStage::Unknown);
        assert_eq!(controller.active().unwrap().stage, HandoffStage::Unknown);
        assert_eq!(controller.refresh(&session), Some(HandoffStage::Unknown));
        assert_eq!(session.counts().dispatch, 1);
        assert_eq!(session.counts().query, 1);
        assert_eq!(session.dispatch_calls(), vec![RequestId("req-1".into())]);
        assert!(controller.apply_receipt(
            &RequestId("req-1".into()),
            QueryReceipt::Entered {
                display_path: Some("/after".into())
            }
        ));
        assert_eq!(
            controller.active().unwrap().stage,
            HandoffStage::Entered {
                display_path: Some("/after".into())
            }
        );
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn repeated_activation_reuses_original_request_without_redispatch() {
        let (dir, fs) = setup("repeat");
        let location = Location::Local(LocalLocation::new(&dir));
        let first = build_handoff_request(
            &context("w"),
            RequestId("req-1".into()),
            &location,
            None,
            &fs,
        )
        .unwrap();
        let duplicate = build_handoff_request(
            &context("w"),
            RequestId("req-2".into()),
            &location,
            None,
            &fs,
        )
        .unwrap();
        let session = ScriptedSession::new();
        session.push_dispatch(DispatchReceipt::Queued {
            operation_id: "op-1".into(),
        });
        session.push_query(QueryReceipt::Pending);
        let mut controller = HandoffController::new();
        controller.begin(first, &session);
        assert!(controller.active_matches(&duplicate));
        assert_eq!(
            controller.begin(duplicate, &session),
            HandoffStage::Pending {
                operation_id: Some("op-1".into())
            }
        );
        controller.refresh(&session);
        assert_eq!(session.counts().dispatch, 1);
        assert_eq!(session.dispatch_calls(), vec![RequestId("req-1".into())]);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
    }
}
