pub mod fs;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::filesystem::local::FileIdentity;
use crate::jobs::fs::{combine_cleanup_failure, JobError, JobFs};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
}

impl JobKind {
    pub fn label(self) -> &'static str {
        match self {
            JobKind::Copy => "复制",
            JobKind::Move => "移动",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRequest {
    pub kind: JobKind,
    pub sources: Vec<PathBuf>,
    pub target_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    KeepBoth,
    Skip,
    Replace,
    Cancel,
}

impl ConflictChoice {
    pub fn label(self) -> &'static str {
        match self {
            ConflictChoice::KeepBoth => "保留两份",
            ConflictChoice::Skip => "跳过",
            ConflictChoice::Replace => "替换目标",
            ConflictChoice::Cancel => "取消",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetExpectation {
    Absent,
    Present(FileIdentity),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemState {
    Pending,
    InProgress { done: u64, total: Option<u64> },
    Committed { target: PathBuf },
    Skipped { reason: String },
    Cancelled,
    Failed { reason: String },
}

impl ItemState {
    pub fn label(&self) -> String {
        match self {
            ItemState::Pending => "待处理".to_string(),
            ItemState::InProgress { done, total } => match total {
                Some(total) if *total > 0 => {
                    format!("进行中 {}%", (done * 100 / total).min(100))
                }
                _ => "进行中".to_string(),
            },
            ItemState::Committed { .. } => "已提交".to_string(),
            ItemState::Skipped { reason } => format!("已跳过：{reason}"),
            ItemState::Cancelled => "已取消".to_string(),
            ItemState::Failed { reason } => format!("失败：{reason}"),
        }
    }

    pub fn is_committed(&self) -> bool {
        matches!(self, ItemState::Committed { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobItem {
    pub source: PathBuf,
    pub target: PathBuf,
    pub state: ItemState,
    pub conflict: bool,
    pub choice: Option<ConflictChoice>,
    pub source_identity: Option<FileIdentity>,
    pub expected_target: TargetExpectation,
    pub target_identity: Option<FileIdentity>,
    pub committed_target: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobPhase {
    Rejected,
    AwaitingConflict,
    Running,
    Finished,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub kind: JobKind,
    pub target_dir: PathBuf,
    pub items: Vec<JobItem>,
    pub phase: JobPhase,
    pub error: Option<String>,
}

impl Job {
    pub fn is_partial(&self) -> bool {
        self.items.iter().any(|item| item.state.is_committed())
            && self
                .items
                .iter()
                .any(|item| matches!(item.state, ItemState::Failed { .. }))
    }

    pub fn committed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.state.is_committed())
            .count()
    }

    pub fn failed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| matches!(item.state, ItemState::Failed { .. }))
            .count()
    }

    pub fn cancelled_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| matches!(item.state, ItemState::Cancelled))
            .count()
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.committed_count() > 0 {
            parts.push(format!("已提交 {} 项", self.committed_count()));
        }
        if self.failed_count() > 0 {
            parts.push(format!("失败 {} 项", self.failed_count()));
        }
        if self.cancelled_count() > 0 {
            parts.push(format!("已取消 {} 项", self.cancelled_count()));
        }
        let skipped = self
            .items
            .iter()
            .filter(|item| matches!(item.state, ItemState::Skipped { .. }))
            .count();
        if skipped > 0 {
            parts.push(format!("已跳过 {skipped} 项"));
        }
        if parts.is_empty() {
            "未处理".to_string()
        } else {
            parts.join("，")
        }
    }

    pub fn conflicts(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.conflict && item.choice.is_none())
            .map(|(index, _)| index)
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Stable identity for state snapshots that must notice a replaced token
    /// even while both tokens are still uncancelled.
    pub fn identity(&self) -> usize {
        Arc::as_ptr(&self.cancelled) as usize
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

pub fn preflight(id: u64, request: JobRequest, fs: &dyn JobFs) -> Job {
    let mut job = Job {
        id,
        kind: request.kind,
        target_dir: request.target_dir.clone(),
        items: request
            .sources
            .iter()
            .map(|source| JobItem {
                source: source.clone(),
                target: request
                    .target_dir
                    .join(source.file_name().unwrap_or_default()),
                state: ItemState::Pending,
                conflict: false,
                choice: None,
                source_identity: None,
                expected_target: TargetExpectation::Absent,
                target_identity: None,
                committed_target: None,
            })
            .collect(),
        phase: JobPhase::AwaitingConflict,
        error: None,
    };
    if request.sources.is_empty() {
        job.phase = JobPhase::Rejected;
        job.error = Some("没有选择要处理的项目".to_string());
        return job;
    }
    if !fs.exists(&request.target_dir) || !fs.can_write_dir(&request.target_dir) {
        job.phase = JobPhase::Rejected;
        job.error = Some("目标目录不可写或不是目录".to_string());
        return job;
    }
    let mut any_conflict = false;
    let mut actionable = false;
    for item in &mut job.items {
        let source = item.source.clone();
        match fs.metadata(&source) {
            Ok(meta) => {
                if meta.is_dir {
                    let normalized_target = path_or_self(&job.target_dir);
                    let normalized_source = path_or_self(&source);
                    if normalized_target == normalized_source
                        || normalized_target.starts_with(&normalized_source)
                    {
                        item.state = ItemState::Failed {
                            reason: "不能将目录移动到自身或其后代".to_string(),
                        };
                        continue;
                    }
                }
                if !fs.can_read(&source) {
                    item.state = ItemState::Failed {
                        reason: "没有读取源对象的权限".to_string(),
                    };
                    continue;
                }
                if job.kind == JobKind::Move && !fs.can_remove(&source) {
                    item.state = ItemState::Failed {
                        reason: "没有移除源对象的权限".to_string(),
                    };
                    continue;
                }
                match fs.identity(&source) {
                    Ok(identity) => item.source_identity = Some(identity),
                    Err(error) => {
                        item.state = ItemState::Failed {
                            reason: error.reason(),
                        };
                        continue;
                    }
                }
                if fs.exists(&item.target) {
                    match fs.identity(&item.target) {
                        Ok(identity) => {
                            item.conflict = true;
                            item.expected_target = TargetExpectation::Present(identity);
                            any_conflict = true;
                        }
                        Err(error) => {
                            item.state = ItemState::Failed {
                                reason: format!("目标已变化：{}", error.reason()),
                            };
                            continue;
                        }
                    }
                }
                actionable = true;
            }
            Err(error) => {
                item.state = ItemState::Failed {
                    reason: error.reason(),
                };
            }
        }
    }
    if !actionable {
        job.phase = JobPhase::Finished;
        return job;
    }
    job.phase = if any_conflict {
        JobPhase::AwaitingConflict
    } else {
        JobPhase::Running
    };
    job
}

fn path_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn verify_source_identity(
    fs: &dyn JobFs,
    source: &Path,
    expected: Option<FileIdentity>,
) -> Result<(), JobError> {
    let Some(expected) = expected else {
        return Err(JobError::Changed(
            "缺少已核实的源对象身份，未继续".to_string(),
        ));
    };
    match fs.identity(source) {
        Ok(current) if expected.matches(&current) => Ok(()),
        Ok(_) => Err(JobError::Changed("源对象身份已变化".to_string())),
        Err(_) => Err(JobError::Changed("无法核实源对象身份".to_string())),
    }
}

fn verify_replace_target(
    fs: &dyn JobFs,
    expected: TargetExpectation,
    target: &Path,
) -> Result<(), JobError> {
    let TargetExpectation::Present(expected_identity) = expected else {
        return Err(JobError::Changed(
            "目标已变化：预检时目标不存在".to_string(),
        ));
    };
    if !fs.exists(target) {
        return Err(JobError::Changed("目标已变化：原目标已不存在".to_string()));
    }
    match fs.identity(target) {
        Ok(current) if current.matches(&expected_identity) => Ok(()),
        Ok(_) => Err(JobError::Changed(
            "目标已变化：目标对象已被替换".to_string(),
        )),
        Err(_) => Err(JobError::Changed(
            "目标已变化：无法核实目标对象身份".to_string(),
        )),
    }
}

fn same_source_and_target(
    fs: &dyn JobFs,
    source: &Path,
    target: &Path,
    expected_source: Option<FileIdentity>,
) -> bool {
    if path_or_self(source) == path_or_self(target) {
        return true;
    }
    match (expected_source, fs.identity(target).ok()) {
        (Some(source_identity), Some(target_identity)) => source_identity.matches(&target_identity),
        _ => false,
    }
}

pub fn resolve_conflicts(
    job: &mut Job,
    choices: &[ConflictChoice],
    fs: &dyn JobFs,
) -> Result<(), String> {
    let conflict_indexes = job.conflicts();
    if conflict_indexes.len() != choices.len() {
        return Err("冲突决策数量与冲突项不匹配".to_string());
    }
    if choices.contains(&ConflictChoice::Cancel) {
        for item in &mut job.items {
            if item.state == ItemState::Pending {
                item.state = ItemState::Cancelled;
            }
        }
        job.phase = JobPhase::Cancelled;
        return Ok(());
    }
    for (index, choice) in conflict_indexes.into_iter().zip(choices.iter().copied()) {
        let item = &mut job.items[index];
        item.choice = Some(choice);
        match choice {
            ConflictChoice::KeepBoth => {
                item.target = unique_target(&item.target, fs);
            }
            ConflictChoice::Skip => {
                item.state = ItemState::Skipped {
                    reason: "目标已存在，已跳过".to_string(),
                };
            }
            ConflictChoice::Replace => {
                // Explicit choice only; never selected by default.
            }
            ConflictChoice::Cancel => unreachable!(),
        }
    }
    job.phase = JobPhase::Running;
    Ok(())
}

pub fn resolve_all(job: &mut Job, choice: ConflictChoice, fs: &dyn JobFs) -> Result<(), String> {
    let count = job.conflicts().len();
    resolve_conflicts(job, &vec![choice; count], fs)
}

pub fn unique_target(target: &Path, fs: &dyn JobFs) -> PathBuf {
    let parent = target.parent().unwrap_or_else(|| Path::new(""));
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("item");
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (name, None),
    };
    for index in 1..10_000 {
        let candidate_name = match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = parent.join(candidate_name);
        if !fs.exists(&candidate) {
            return candidate;
        }
    }
    target.to_path_buf()
}

struct Execution {
    state: ItemState,
    committed_target: Option<PathBuf>,
    target_identity: Option<FileIdentity>,
}

/// Runs a preflighted job to completion or cancellation. The callback receives
/// an updated snapshot after every state change so a UI can show progress.
pub fn run_job(
    job: &mut Job,
    fs: &dyn JobFs,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&Job),
) {
    if !matches!(job.phase, JobPhase::Running) {
        return;
    }
    let mut cancelled = false;
    for index in 0..job.items.len() {
        if job.items[index].state != ItemState::Pending {
            continue;
        }
        if cancel.is_cancelled() {
            job.items[index].state = ItemState::Cancelled;
            cancelled = true;
            progress(job);
            continue;
        }
        let source = job.items[index].source.clone();
        let expected_identity = job.items[index].source_identity;
        let choice = job.items[index].choice;
        let mut target = job.items[index].target.clone();
        let kind = job.kind;
        // Re-check permission and object identity right before execution.
        if let Err(error) = verify_source_identity(fs, &source, expected_identity) {
            job.items[index].state = ItemState::Failed {
                reason: error.reason(),
            };
            progress(job);
            continue;
        }
        if !fs.can_read(&source) {
            job.items[index].state = ItemState::Failed {
                reason: "没有读取源对象的权限".to_string(),
            };
            progress(job);
            continue;
        }
        if !fs.can_write_dir(&job.target_dir) {
            job.items[index].state = ItemState::Failed {
                reason: "目标目录不可写".to_string(),
            };
            progress(job);
            continue;
        }
        if kind == JobKind::Move && !fs.can_remove(&source) {
            job.items[index].state = ItemState::Failed {
                reason: "没有移除源对象的权限".to_string(),
            };
            progress(job);
            continue;
        }
        if choice == Some(ConflictChoice::KeepBoth) && fs.exists(&target) {
            target = unique_target(&target, fs);
        }
        if kind == JobKind::Move
            && choice == Some(ConflictChoice::Replace)
            && same_source_and_target(fs, &source, &target, expected_identity)
        {
            job.items[index].state = ItemState::Failed {
                reason: "不能将对象替换为自身".to_string(),
            };
            progress(job);
            continue;
        }
        if choice == Some(ConflictChoice::Replace) {
            if let Err(error) = verify_replace_target(fs, job.items[index].expected_target, &target)
            {
                job.items[index].state = ItemState::Failed {
                    reason: error.reason(),
                };
                progress(job);
                continue;
            }
        }
        if fs.exists(&target)
            && !matches!(
                choice,
                Some(ConflictChoice::Replace) | Some(ConflictChoice::KeepBoth)
            )
        {
            job.items[index].state = ItemState::Failed {
                reason: "目标已出现同名项，未覆盖".to_string(),
            };
            progress(job);
            continue;
        }
        job.items[index].state = ItemState::InProgress {
            done: 0,
            total: None,
        };
        progress(job);
        let same_volume = fs.same_volume(&source, &job.target_dir);
        let outcome = execute_item(
            job,
            index,
            kind,
            &source,
            &target,
            same_volume,
            choice,
            expected_identity,
            cancel,
            fs,
            progress,
        );
        match outcome {
            Ok(execution) => {
                job.items[index].state = execution.state;
                if let Some(committed) = execution.committed_target {
                    job.items[index].target = committed.clone();
                    job.items[index].committed_target = Some(committed);
                }
                job.items[index].target_identity = execution.target_identity;
            }
            Err(JobError::Cancelled) => {
                job.items[index].state = ItemState::Cancelled;
                cancelled = true;
            }
            Err(error) => {
                job.items[index].state = ItemState::Failed {
                    reason: error.reason(),
                };
            }
        }
        progress(job);
    }
    if cancel.is_cancelled() {
        cancelled = true;
    }
    job.phase = if cancelled {
        JobPhase::Cancelled
    } else {
        JobPhase::Finished
    };
    progress(job);
}

#[allow(clippy::too_many_arguments)]
fn execute_item(
    job: &Job,
    index: usize,
    kind: JobKind,
    source: &Path,
    target: &Path,
    same_volume: bool,
    choice: Option<ConflictChoice>,
    expected_identity: Option<FileIdentity>,
    cancel: &CancelToken,
    fs: &dyn JobFs,
    progress: &mut dyn FnMut(&Job),
) -> Result<Execution, JobError> {
    let replace = choice == Some(ConflictChoice::Replace);
    let expected_target = job.items[index].expected_target;
    let mut update_progress = |done: u64, total: Option<u64>| -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        let mut snapshot = job.clone();
        snapshot.items[index].state = ItemState::InProgress { done, total };
        progress(&snapshot);
        true
    };
    if kind == JobKind::Move && same_volume {
        if replace {
            verify_replace_target(fs, expected_target, target)?;
            fs.replace_into(source, target)?;
        } else {
            match fs.rename_noreplace(source, target) {
                Ok(()) => {}
                Err(JobError::Io(reason)) if reason == "跨卷重命名" => {
                    return cross_volume_move(
                        job,
                        source,
                        target,
                        replace,
                        expected_target,
                        expected_identity,
                        cancel,
                        fs,
                        &mut update_progress,
                    );
                }
                Err(error) => return Err(error),
            }
        }
        let target_identity = fs.identity(target).ok();
        return Ok(Execution {
            state: ItemState::Committed {
                target: target.to_path_buf(),
            },
            committed_target: Some(target.to_path_buf()),
            target_identity,
        });
    }
    // Copy, or a cross-volume move, always goes through a temporary target so
    // cancellation and failures never leave an incomplete final target.
    let temp = fs.copy_to_temp(source, &job.target_dir, &mut |done, total| {
        update_progress(done, total)
    })?;
    if kind == JobKind::Move {
        if let Err(error) = verify_source_identity(fs, source, expected_identity) {
            return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
        }
        if let Err(error) = fs.verify_complete(source, &temp) {
            return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
        }
    }
    if cancel.is_cancelled() {
        return Err(combine_cleanup_failure(
            JobError::Cancelled,
            fs.cleanup_temp(&temp),
        ));
    }
    if replace {
        if let Err(error) = verify_replace_target(fs, expected_target, target) {
            return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
        }
    }
    let final_result = if replace {
        fs.replace_into(&temp, target)
    } else {
        fs.rename_noreplace(&temp, target)
    };
    if let Err(error) = final_result {
        return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
    }
    let target_identity = fs.identity(target).ok();
    if kind == JobKind::Move {
        // Only after the target is complete and committed do we remove the
        // source. A failure here keeps the source and reports the outcome.
        if let Err(error) = verify_source_identity(fs, source, expected_identity) {
            return Ok(Execution {
                state: ItemState::Failed {
                    reason: format!("目标已完整提交，但{}，未删除源", error.reason()),
                },
                committed_target: Some(target.to_path_buf()),
                target_identity,
            });
        }
        if let Err(error) = fs.remove_path(source) {
            return Ok(Execution {
                state: ItemState::Failed {
                    reason: format!("目标已完整提交，但无法移除源：{}", error.reason()),
                },
                committed_target: Some(target.to_path_buf()),
                target_identity,
            });
        }
    }
    Ok(Execution {
        state: ItemState::Committed {
            target: target.to_path_buf(),
        },
        committed_target: Some(target.to_path_buf()),
        target_identity,
    })
}

#[allow(clippy::too_many_arguments)]
fn cross_volume_move(
    job: &Job,
    source: &Path,
    target: &Path,
    replace: bool,
    expected_target: TargetExpectation,
    expected_identity: Option<FileIdentity>,
    cancel: &CancelToken,
    fs: &dyn JobFs,
    update_progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
) -> Result<Execution, JobError> {
    let temp = fs.copy_to_temp(source, &job.target_dir, &mut |done, total| {
        update_progress(done, total)
    })?;
    if let Err(error) = verify_source_identity(fs, source, expected_identity) {
        return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
    }
    if let Err(error) = fs.verify_complete(source, &temp) {
        return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
    }
    if cancel.is_cancelled() {
        return Err(combine_cleanup_failure(
            JobError::Cancelled,
            fs.cleanup_temp(&temp),
        ));
    }
    if replace {
        if let Err(error) = verify_replace_target(fs, expected_target, target) {
            return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
        }
    }
    let result = if replace {
        fs.replace_into(&temp, target)
    } else {
        fs.rename_noreplace(&temp, target)
    };
    if let Err(error) = result {
        return Err(combine_cleanup_failure(error, fs.cleanup_temp(&temp)));
    }
    let target_identity = fs.identity(target).ok();
    if let Err(error) = verify_source_identity(fs, source, expected_identity) {
        return Ok(Execution {
            state: ItemState::Failed {
                reason: format!("目标已完整提交，但{}，未删除源", error.reason()),
            },
            committed_target: Some(target.to_path_buf()),
            target_identity,
        });
    }
    if let Err(error) = fs.remove_path(source) {
        return Ok(Execution {
            state: ItemState::Failed {
                reason: format!("目标已完整提交，但无法移除源：{}", error.reason()),
            },
            committed_target: Some(target.to_path_buf()),
            target_identity,
        });
    }
    Ok(Execution {
        state: ItemState::Committed {
            target: target.to_path_buf(),
        },
        committed_target: Some(target.to_path_buf()),
        target_identity,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoResult {
    Undone { source: PathBuf, target: PathBuf },
    Refused { source: PathBuf, reason: String },
}

/// Limited undo: only offered while the source and target objects still match
/// the identities recorded when the item was committed.
pub fn undo_job(job: &Job, fs: &dyn JobFs) -> Vec<UndoResult> {
    let mut results = Vec::new();
    for item in &job.items {
        let (Some(target), ItemState::Committed { .. }) = (
            item.committed_target.as_ref().or(match &item.state {
                ItemState::Committed { target } => Some(target),
                _ => None,
            }),
            &item.state,
        ) else {
            continue;
        };
        let Some(expected_target_identity) = item.target_identity else {
            results.push(UndoResult::Refused {
                source: item.source.clone(),
                reason: "缺少已提交目标的身份记录".to_string(),
            });
            continue;
        };
        let current_target_identity = fs.identity(target).ok();
        if current_target_identity != Some(expected_target_identity) {
            results.push(UndoResult::Refused {
                source: item.source.clone(),
                reason: "目标已变化，无法撤销".to_string(),
            });
            continue;
        }
        let current_source_identity = fs.identity(&item.source).ok();
        if let Some(expected_source_identity) = item.source_identity {
            if job.kind == JobKind::Copy
                && current_source_identity != Some(expected_source_identity)
            {
                results.push(UndoResult::Refused {
                    source: item.source.clone(),
                    reason: "源对象已变化，无法撤销".to_string(),
                });
                continue;
            }
        }
        if job.kind == JobKind::Copy {
            match fs.remove_path(target) {
                Ok(()) => results.push(UndoResult::Undone {
                    source: item.source.clone(),
                    target: target.clone(),
                }),
                Err(error) => results.push(UndoResult::Refused {
                    source: item.source.clone(),
                    reason: error.reason(),
                }),
            }
        } else {
            if fs.exists(&item.source) {
                results.push(UndoResult::Refused {
                    source: item.source.clone(),
                    reason: "原位置已有同名对象，未覆盖".to_string(),
                });
                continue;
            }
            let same_volume = fs.same_volume(target, &item.source);
            if same_volume {
                match fs.rename_noreplace(target, &item.source) {
                    Ok(()) => results.push(UndoResult::Undone {
                        source: item.source.clone(),
                        target: target.clone(),
                    }),
                    Err(error) => results.push(UndoResult::Refused {
                        source: item.source.clone(),
                        reason: error.reason(),
                    }),
                }
            } else {
                match fs.copy_to_temp(
                    target,
                    item.source.parent().unwrap_or_else(|| Path::new("/")),
                    &mut |_, _| true,
                ) {
                    Ok(temp) => {
                        let verified = fs.verify_complete(target, &temp);
                        let renamed =
                            verified.and_then(|_| fs.rename_noreplace(&temp, &item.source));
                        match renamed {
                            Ok(()) => {
                                let _ = fs.remove_path(target);
                                results.push(UndoResult::Undone {
                                    source: item.source.clone(),
                                    target: target.clone(),
                                });
                            }
                            Err(error) => {
                                let reason = match fs.cleanup_temp(&temp) {
                                    Ok(()) => error.reason(),
                                    Err(cleanup) => format!(
                                        "{}；清理未完成目标失败：{}",
                                        error.reason(),
                                        cleanup.reason()
                                    ),
                                };
                                results.push(UndoResult::Refused {
                                    source: item.source.clone(),
                                    reason,
                                });
                            }
                        }
                    }
                    Err(error) => results.push(UndoResult::Refused {
                        source: item.source.clone(),
                        reason: error.reason(),
                    }),
                }
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    use crate::jobs::fs::{JobMetadata, RealJobFs};

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("luwe-files-jobs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn conflicting_target_is_never_overwritten_by_default() {
        let root = temp_root("conflict");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("report.txt");
        let target = target_dir.join("report.txt");
        fs::write(&source, b"new report").unwrap();
        fs::write(&target, b"old target").unwrap();
        let source_identity = RealJobFs.identity(&source).unwrap();
        let target_identity = RealJobFs.identity(&target).unwrap();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        assert_eq!(job.phase, JobPhase::AwaitingConflict);
        assert_eq!(job.conflicts(), vec![0]);
        let mut progress_calls = 0;
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {
            progress_calls += 1;
        });
        assert_eq!(progress_calls, 0);
        assert_eq!(job.phase, JobPhase::AwaitingConflict);
        assert_eq!(job.items[0].state, ItemState::Pending);
        assert_eq!(fs::read(&source).unwrap(), b"new report");
        assert_eq!(fs::read(&target).unwrap(), b"old target");
        assert_eq!(RealJobFs.identity(&source).unwrap(), source_identity);
        assert_eq!(RealJobFs.identity(&target).unwrap(), target_identity);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skip_keeps_target_and_keep_both_creates_second_copy() {
        let root = temp_root("choices");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("report.txt");
        let target = target_dir.join("report.txt");
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        resolve_all(&mut job, ConflictChoice::Skip, &RealJobFs).unwrap();
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.items[0].state.label(), "已跳过：目标已存在，已跳过");
        assert_eq!(fs::read(&target).unwrap(), b"old");

        let mut job = preflight(
            2,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        resolve_all(&mut job, ConflictChoice::KeepBoth, &RealJobFs).unwrap();
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert_eq!(fs::read(target_dir.join("report (1).txt")).unwrap(), b"new");
        assert_eq!(fs::read(&target).unwrap(), b"old");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn replace_only_overwrites_after_explicit_choice() {
        let root = temp_root("replace");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("report.txt");
        let target = target_dir.join("report.txt");
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        resolve_all(&mut job, ConflictChoice::Replace, &RealJobFs).unwrap();
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert_eq!(fs::read(&target).unwrap(), b"new");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn replace_conflict_fails_when_target_changes_after_choice() {
        for (label, kind) in [("copy", JobKind::Copy), ("move", JobKind::Move)] {
            let root = temp_root(&format!("replace-target-race-{label}"));
            let source_dir = root.join("src");
            let target_dir = root.join("dst");
            fs::create_dir_all(&source_dir).unwrap();
            fs::create_dir_all(&target_dir).unwrap();
            let source = source_dir.join("report.txt");
            let target = target_dir.join("report.txt");
            fs::write(&source, b"source bytes").unwrap();
            fs::write(&target, b"old target").unwrap();
            let mut job = preflight(
                1,
                JobRequest {
                    kind,
                    sources: vec![source.clone()],
                    target_dir: target_dir.clone(),
                },
                &RealJobFs,
            );
            assert_eq!(job.phase, JobPhase::AwaitingConflict);
            resolve_all(&mut job, ConflictChoice::Replace, &RealJobFs).unwrap();

            let held = target_dir.join("held-target.txt");
            fs::rename(&target, &held).unwrap();
            fs::write(&target, b"new target bytes").unwrap();
            let new_identity = RealJobFs.identity(&target).unwrap();

            run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
            assert_eq!(fs::read(&target).unwrap(), b"new target bytes");
            assert_eq!(RealJobFs.identity(&target).unwrap(), new_identity);
            assert_eq!(fs::read(&source).unwrap(), b"source bytes");
            assert_eq!(fs::read(&held).unwrap(), b"old target");
            assert_eq!(fs::read_dir(&target_dir).unwrap().flatten().count(), 2);
            assert_eq!(job.phase, JobPhase::Finished);
            assert!(matches!(
                &job.items[0].state,
                ItemState::Failed { reason } if reason.contains("目标已变化")
            ));
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn replace_conflict_fails_when_target_changes_during_copy() {
        let root = temp_root("replace-target-copy-race");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("report.txt");
        let target = target_dir.join("report.txt");
        fs::write(&source, b"source bytes").unwrap();
        fs::write(&target, b"old target").unwrap();
        let held = target_dir.join("held-target.txt");
        let target_for_hook = target.clone();
        let held_for_hook = held.clone();
        let new_identity = Arc::new(Mutex::new(None));
        let identity_slot = new_identity.clone();
        let fs = HookedFs::new().with_copy_hook(move |_source, _temp| {
            fs::rename(&target_for_hook, &held_for_hook).unwrap();
            fs::write(&target_for_hook, b"during-copy target").unwrap();
            *identity_slot.lock().unwrap() = Some(RealJobFs.identity(&target_for_hook).unwrap());
        });
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &fs,
        );
        assert_eq!(job.phase, JobPhase::AwaitingConflict);
        resolve_all(&mut job, ConflictChoice::Replace, &fs).unwrap();

        run_job(&mut job, &fs, &CancelToken::new(), &mut |_| {});
        assert_eq!(fs::read(&target).unwrap(), b"during-copy target");
        assert_eq!(
            RealJobFs.identity(&target).unwrap(),
            new_identity.lock().unwrap().unwrap()
        );
        assert_eq!(fs::read(&source).unwrap(), b"source bytes");
        assert_eq!(fs::read(&held).unwrap(), b"old target");
        assert_eq!(fs::read_dir(&target_dir).unwrap().flatten().count(), 2);
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason } if reason.contains("目标已变化")
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn conflict_cancel_leaves_both_sides_untouched() {
        let root = temp_root("cancelconflict");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("report.txt");
        let target = target_dir.join("report.txt");
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        resolve_all(&mut job, ConflictChoice::Cancel, &RealJobFs).unwrap();
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Cancelled);
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read(&source).unwrap(), b"new");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelling_mid_copy_cleans_partial_target_and_keeps_source() {
        let root = temp_root("cancelcopy");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("large.bin");
        fs::write(&source, vec![7_u8; 256 * 1024]).unwrap();
        let cancel = CancelToken::new();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        let mut saw_progress = false;
        run_job(&mut job, &RealJobFs, &cancel, &mut |snapshot| {
            if let ItemState::InProgress { done, .. } = &snapshot.items[0].state {
                if *done > 0 {
                    saw_progress = true;
                    cancel.cancel();
                }
            }
        });
        assert!(saw_progress);
        assert_eq!(job.phase, JobPhase::Cancelled);
        assert_eq!(job.items[0].state, ItemState::Cancelled);
        assert!(source.exists());
        let leftovers: Vec<_> = fs::read_dir(&target_dir).unwrap().flatten().collect();
        assert!(leftovers.is_empty(), "partial target must be cleaned");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cross_volume_move_verifies_target_and_source_before_deleting_source() {
        let root = temp_root("crossmove");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("data.bin");
        fs::write(&source, b"cross volume payload").unwrap();
        // Run through the same execution path real cross-volume moves take.
        let target = target_dir.join("data.bin");
        let identity = RealJobFs.identity(&source).unwrap();
        let job = Job {
            id: 1,
            kind: JobKind::Move,
            target_dir: target_dir.clone(),
            items: vec![JobItem {
                source: source.clone(),
                target: target.clone(),
                state: ItemState::Pending,
                conflict: false,
                choice: None,
                source_identity: Some(identity),
                expected_target: TargetExpectation::Absent,
                target_identity: None,
                committed_target: None,
            }],
            phase: JobPhase::Running,
            error: None,
        };
        let mut huge = 0_u64;
        let state = execute_item(
            &job,
            0,
            JobKind::Move,
            &source,
            &target,
            false,
            None,
            Some(identity),
            &CancelToken::new(),
            &RealJobFs,
            &mut |_| {
                huge += 1;
            },
        )
        .unwrap();
        assert!(matches!(state.state, ItemState::Committed { .. }));
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"cross volume payload");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cross_volume_move_keeps_source_when_it_is_replaced_during_copy() {
        struct RaceFs {
            inner: RealJobFs,
            source: PathBuf,
            replaced: Mutex<bool>,
        }
        impl JobFs for RaceFs {
            fn identity(&self, path: &Path) -> Result<FileIdentity, JobError> {
                self.inner.identity(path)
            }
            fn metadata(&self, path: &Path) -> Result<JobMetadata, JobError> {
                self.inner.metadata(path)
            }
            fn can_read(&self, path: &Path) -> bool {
                self.inner.can_read(path)
            }
            fn can_write_dir(&self, path: &Path) -> bool {
                self.inner.can_write_dir(path)
            }
            fn can_remove(&self, path: &Path) -> bool {
                self.inner.can_remove(path)
            }
            fn exists(&self, path: &Path) -> bool {
                self.inner.exists(path)
            }
            fn same_volume(&self, _left: &Path, _right: &Path) -> bool {
                false
            }
            fn copy_to_temp(
                &self,
                source: &Path,
                target_dir: &Path,
                progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
            ) -> Result<PathBuf, JobError> {
                let temp = self.inner.copy_to_temp(source, target_dir, progress)?;
                let mut replaced = self.replaced.lock().unwrap();
                if !*replaced {
                    *replaced = true;
                    let held = self.source.with_file_name("held-original.bin");
                    fs::rename(&self.source, held).unwrap();
                    fs::write(&self.source, b"replacement").unwrap();
                }
                Ok(temp)
            }
            fn verify_complete(&self, source: &Path, temp: &Path) -> Result<(), JobError> {
                self.inner.verify_complete(source, temp)
            }
            fn rename_noreplace(&self, source: &Path, target: &Path) -> Result<(), JobError> {
                self.inner.rename_noreplace(source, target)
            }
            fn replace_into(&self, temp: &Path, target: &Path) -> Result<(), JobError> {
                self.inner.replace_into(temp, target)
            }
            fn remove_path(&self, path: &Path) -> Result<(), JobError> {
                self.inner.remove_path(path)
            }
            fn cleanup_temp(&self, temp: &Path) -> Result<(), JobError> {
                self.inner.cleanup_temp(temp)
            }
        }

        let root = temp_root("racemove");
        let source = root.join("source.bin");
        let target_dir = root.join("dst");
        fs::write(&source, b"original payload").unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let identity = RealJobFs.identity(&source).unwrap();
        let fs = RaceFs {
            inner: RealJobFs,
            source: source.clone(),
            replaced: Mutex::new(false),
        };
        let target = target_dir.join("source.bin");
        let job = Job {
            id: 1,
            kind: JobKind::Move,
            target_dir: target_dir.clone(),
            items: vec![JobItem {
                source: source.clone(),
                target: target.clone(),
                state: ItemState::Pending,
                conflict: false,
                choice: None,
                source_identity: Some(identity),
                expected_target: TargetExpectation::Absent,
                target_identity: None,
                committed_target: None,
            }],
            phase: JobPhase::Running,
            error: None,
        };
        let result = execute_item(
            &job,
            0,
            JobKind::Move,
            &source,
            &target,
            false,
            None,
            Some(identity),
            &CancelToken::new(),
            &fs,
            &mut |_| {},
        );
        assert!(matches!(result, Err(JobError::Changed(_))));
        assert!(source.exists(), "replaced source must not be deleted");
        assert_eq!(fs::read(&source).unwrap(), b"replacement");
        assert!(!target.exists());
        assert!(fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .next()
            .is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn partial_completion_reports_committed_and_failed_items() {
        let root = temp_root("partial");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let first = source_dir.join("first.txt");
        let second = source_dir.join("missing.txt");
        let third = source_dir.join("third.txt");
        fs::write(&first, b"one").unwrap();
        fs::write(&third, b"three").unwrap();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![first, second, third],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(job.is_partial());
        assert_eq!(job.committed_count(), 2);
        assert_eq!(job.failed_count(), 1);
        assert!(matches!(job.items[1].state, ItemState::Failed { .. }));
        assert_eq!(fs::read(target_dir.join("first.txt")).unwrap(), b"one");
        assert_eq!(fs::read(target_dir.join("third.txt")).unwrap(), b"three");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn directory_cannot_be_dropped_into_descendant() {
        let root = temp_root("descendant");
        let source = root.join("folder");
        let inner = source.join("nested");
        fs::create_dir_all(&inner).unwrap();
        let job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: inner,
            },
            &RealJobFs,
        );
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(job.items[0].state, ItemState::Failed { .. }));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn same_volume_move_is_atomic_and_preserves_content() {
        let root = temp_root("move");
        let source_dir = root.join("src");
        let target_dir = root.join("dst");
        fs::create_dir_all(&source_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("move.txt");
        fs::write(&source, b"move me").unwrap();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(!source.exists());
        assert_eq!(fs::read(target_dir.join("move.txt")).unwrap(), b"move me");
        let _ = fs::remove_dir_all(&root);
    }

    type PathHook = Box<dyn Fn(&Path, &Path) + Send + Sync>;

    struct HookedFs {
        inner: RealJobFs,
        same_volume: bool,
        exdev_from_source: bool,
        identity_calls: std::sync::atomic::AtomicUsize,
        identity_fail_from: Option<usize>,
        cleanup_fail: bool,
        after_copy: Option<PathHook>,
        after_commit: Option<PathHook>,
    }

    impl HookedFs {
        fn new() -> Self {
            Self {
                inner: RealJobFs,
                same_volume: false,
                exdev_from_source: false,
                identity_calls: std::sync::atomic::AtomicUsize::new(0),
                identity_fail_from: None,
                cleanup_fail: false,
                after_copy: None,
                after_commit: None,
            }
        }

        fn with_copy_hook(mut self, hook: impl Fn(&Path, &Path) + Send + Sync + 'static) -> Self {
            self.after_copy = Some(Box::new(hook));
            self
        }

        fn with_commit_hook(mut self, hook: impl Fn(&Path, &Path) + Send + Sync + 'static) -> Self {
            self.after_commit = Some(Box::new(hook));
            self
        }
    }

    impl JobFs for HookedFs {
        fn identity(&self, path: &Path) -> Result<FileIdentity, JobError> {
            let call = self
                .identity_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            if self.identity_fail_from.is_some_and(|limit| call >= limit) {
                return Err(JobError::Io("无法读取对象身份".to_string()));
            }
            self.inner.identity(path)
        }

        fn metadata(&self, path: &Path) -> Result<JobMetadata, JobError> {
            self.inner.metadata(path)
        }

        fn can_read(&self, path: &Path) -> bool {
            self.inner.can_read(path)
        }

        fn can_write_dir(&self, path: &Path) -> bool {
            self.inner.can_write_dir(path)
        }

        fn can_remove(&self, path: &Path) -> bool {
            self.inner.can_remove(path)
        }

        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }

        fn same_volume(&self, _left: &Path, _right: &Path) -> bool {
            self.same_volume
        }

        fn copy_to_temp(
            &self,
            source: &Path,
            target_dir: &Path,
            progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
        ) -> Result<PathBuf, JobError> {
            let temp = self.inner.copy_to_temp(source, target_dir, progress)?;
            if let Some(hook) = &self.after_copy {
                hook(source, &temp);
            }
            Ok(temp)
        }

        fn verify_complete(&self, source: &Path, temp: &Path) -> Result<(), JobError> {
            self.inner.verify_complete(source, temp)
        }

        fn rename_noreplace(&self, source: &Path, target: &Path) -> Result<(), JobError> {
            let is_partial = source
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".luwe-partial-"));
            if self.exdev_from_source && !is_partial {
                return Err(JobError::Io("跨卷重命名".to_string()));
            }
            self.inner.rename_noreplace(source, target)?;
            if let Some(hook) = &self.after_commit {
                hook(source, target);
            }
            Ok(())
        }

        fn replace_into(&self, temp: &Path, target: &Path) -> Result<(), JobError> {
            self.inner.replace_into(temp, target)
        }

        fn remove_path(&self, path: &Path) -> Result<(), JobError> {
            self.inner.remove_path(path)
        }

        fn cleanup_temp(&self, temp: &Path) -> Result<(), JobError> {
            if self.cleanup_fail {
                return Err(JobError::Io("模拟清理失败".to_string()));
            }
            self.inner.cleanup_temp(temp)
        }
    }

    #[test]
    fn same_directory_move_replace_is_rejected_without_deleting_source() {
        let root = temp_root("samereplace");
        fs::write(root.join("same.txt"), b"keep me").unwrap();
        let source = root.join("same.txt");
        let identity = RealJobFs.identity(&source).unwrap();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: root.clone(),
            },
            &RealJobFs,
        );
        assert_eq!(job.phase, JobPhase::AwaitingConflict);
        resolve_all(&mut job, ConflictChoice::Replace, &RealJobFs).unwrap();
        run_job(&mut job, &RealJobFs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason } if reason.contains("自身")
        ));
        assert_eq!(fs::read(&source).unwrap(), b"keep me");
        assert_eq!(RealJobFs.identity(&source).unwrap(), identity);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_replace_restores_the_existing_target_and_its_identity() {
        let root = temp_root("replace-restore");
        let target = root.join("target.txt");
        fs::write(&target, b"existing").unwrap();
        let identity = RealJobFs.identity(&target).unwrap();
        let missing_temp = root.join("missing-temp");
        let result = RealJobFs.replace_into(&missing_temp, &target);
        assert!(result.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        assert_eq!(RealJobFs.identity(&target).unwrap(), identity);
        let leftovers: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".luwe-replace-")
            })
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn replace_into_rejects_the_same_object_without_removing_it() {
        let root = temp_root("replace-same-object");
        let target = root.join("target.txt");
        fs::write(&target, b"keep").unwrap();
        let identity = RealJobFs.identity(&target).unwrap();
        let result = RealJobFs.replace_into(&target, &target);
        assert!(matches!(
            result,
            Err(JobError::Changed(reason)) if reason.contains("自身")
        ));
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert_eq!(RealJobFs.identity(&target).unwrap(), identity);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preflight_fails_when_source_identity_cannot_be_read() {
        let root = temp_root("preflight-identity");
        let source = root.join("source.bin");
        let target_dir = root.join("dst");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(&source, b"payload").unwrap();
        let mut fs = HookedFs::new();
        fs.identity_fail_from = Some(1);
        let job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir,
            },
            &fs,
        );
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason } if reason.contains("无法读取对象身份")
        ));
        assert_eq!(fs::read(&source).unwrap(), b"payload");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cross_volume_move_keeps_source_when_equal_bytes_replace_its_identity() {
        let root = temp_root("equal-bytes-race");
        let source = root.join("source.bin");
        let target_dir = root.join("dst");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(&source, b"same bytes").unwrap();
        let held = root.join("held-original.bin");
        let source_for_hook = source.clone();
        let held_for_hook = held.clone();
        let fs = HookedFs::new().with_copy_hook(move |_source, _temp| {
            fs::rename(&source_for_hook, &held_for_hook).unwrap();
            fs::write(&source_for_hook, b"same bytes").unwrap();
        });
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &fs,
        );
        assert_eq!(job.phase, JobPhase::Running);
        run_job(&mut job, &fs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason } if reason.contains("身份已变化")
        ));
        assert_eq!(fs::read(&source).unwrap(), b"same bytes");
        assert!(held.exists());
        assert!(!target_dir.join("source.bin").exists());
        assert!(fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .next()
            .is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cross_volume_move_keeps_source_when_identity_becomes_unknown() {
        let root = temp_root("unknown-identity");
        let source = root.join("source.bin");
        let target_dir = root.join("dst");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(&source, b"payload").unwrap();
        let mut fs = HookedFs::new();
        fs.identity_fail_from = Some(3);
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &fs,
        );
        assert_eq!(job.phase, JobPhase::Running);
        run_job(&mut job, &fs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason } if reason.contains("无法核实源对象身份")
        ));
        assert_eq!(fs::read(&source).unwrap(), b"payload");
        assert!(fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .next()
            .is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn exdev_fallback_keeps_source_when_identity_becomes_unknown() {
        let root = temp_root("exdev-unknown");
        let source = root.join("source.bin");
        let target_dir = root.join("dst");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(&source, b"payload").unwrap();
        let mut fs = HookedFs::new();
        fs.same_volume = true;
        fs.exdev_from_source = true;
        fs.identity_fail_from = Some(3);
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &fs,
        );
        assert_eq!(job.phase, JobPhase::Running);
        run_job(&mut job, &fs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason } if reason.contains("无法核实源对象身份")
        ));
        assert_eq!(fs::read(&source).unwrap(), b"payload");
        assert!(fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .next()
            .is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_keeps_source_when_identity_changes_during_commit() {
        let root = temp_root("commit-race");
        let source = root.join("source.bin");
        let target_dir = root.join("dst");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(&source, b"original payload").unwrap();
        let held = root.join("held-original.bin");
        let source_for_hook = source.clone();
        let held_for_hook = held.clone();
        let fs = HookedFs::new().with_commit_hook(move |_temp, _target| {
            fs::rename(&source_for_hook, &held_for_hook).unwrap();
            fs::write(&source_for_hook, b"replacement").unwrap();
        });
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &fs,
        );
        run_job(&mut job, &fs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason }
                if reason.contains("目标已完整提交") && reason.contains("未删除源")
        ));
        assert_eq!(
            fs::read(target_dir.join("source.bin")).unwrap(),
            b"original payload"
        );
        assert_eq!(fs::read(&source).unwrap(), b"replacement");
        assert!(held.exists());
        assert_eq!(
            job.items[0].committed_target,
            Some(target_dir.join("source.bin"))
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_complete_covers_empty_directories_symlinks_and_types() {
        let root = temp_root("verify-tree");
        let source = root.join("tree");
        fs::create_dir_all(source.join("empty")).unwrap();
        fs::write(source.join("file.txt"), b"data").unwrap();
        std::os::unix::fs::symlink("file.txt", source.join("link")).unwrap();
        let temp = RealJobFs
            .copy_to_temp(&source, &root, &mut |_, _| true)
            .unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_ok());

        fs::remove_dir(temp.join("empty")).unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_err());
        fs::create_dir(temp.join("empty")).unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_ok());

        fs::remove_file(temp.join("link")).unwrap();
        std::os::unix::fs::symlink("other.txt", temp.join("link")).unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_err());
        fs::remove_file(temp.join("link")).unwrap();
        std::os::unix::fs::symlink("file.txt", temp.join("link")).unwrap();

        fs::remove_dir(temp.join("empty")).unwrap();
        fs::write(temp.join("empty"), b"not a directory").unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_err());
        fs::remove_file(temp.join("empty")).unwrap();
        fs::create_dir(temp.join("empty")).unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_ok());

        fs::write(temp.join("file.txt"), b"XXXX").unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_err());
        fs::write(temp.join("file.txt"), b"data").unwrap();
        fs::write(temp.join("extra.txt"), b"extra").unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_err());
        fs::remove_file(temp.join("extra.txt")).unwrap();
        assert!(RealJobFs.verify_complete(&source, &temp).is_ok());
        RealJobFs.cleanup_temp(&temp).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_rejects_incomplete_target_and_keeps_source() {
        let root = temp_root("incomplete");
        let source = root.join("tree");
        let target_dir = root.join("dst");
        fs::create_dir_all(source.join("empty")).unwrap();
        fs::write(source.join("file.txt"), b"data").unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        let fs = HookedFs::new().with_copy_hook(|_source, temp| {
            fs::remove_dir(temp.join("empty")).unwrap();
        });
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Move,
                sources: vec![source.clone()],
                target_dir: target_dir.clone(),
            },
            &fs,
        );
        run_job(&mut job, &fs, &CancelToken::new(), &mut |_| {});
        assert_eq!(job.phase, JobPhase::Finished);
        assert!(matches!(
            &job.items[0].state,
            ItemState::Failed { reason } if reason.contains("不一致")
        ));
        assert!(source.join("empty").is_dir());
        assert!(source.join("file.txt").exists());
        assert!(fs::read_dir(&target_dir)
            .unwrap()
            .flatten()
            .next()
            .is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mixed_batch_cancel_keeps_committed_items_and_cleans_only_uncommitted() {
        let root = temp_root("mixed-cancel");
        let target_dir = root.join("dst");
        fs::create_dir_all(&target_dir).unwrap();
        let first = root.join("first.txt");
        let second = root.join("large.bin");
        let third = root.join("third.txt");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, vec![9_u8; 256 * 1024]).unwrap();
        fs::write(&third, b"third").unwrap();
        let cancel = CancelToken::new();
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![first.clone(), second.clone(), third.clone()],
                target_dir: target_dir.clone(),
            },
            &RealJobFs,
        );
        let mut cancelled = false;
        run_job(&mut job, &RealJobFs, &cancel, &mut |snapshot| {
            if !cancelled
                && snapshot.items.get(1).is_some_and(
                    |item| matches!(item.state, ItemState::InProgress { done, .. } if done > 0),
                )
            {
                cancelled = true;
                cancel.cancel();
            }
        });
        assert_eq!(job.phase, JobPhase::Cancelled);
        assert!(matches!(job.items[0].state, ItemState::Committed { .. }));
        assert_eq!(job.items[1].state, ItemState::Cancelled);
        assert_eq!(job.items[2].state, ItemState::Cancelled);
        assert_eq!(fs::read(target_dir.join("first.txt")).unwrap(), b"first");
        assert!(!target_dir.join("large.bin").exists());
        assert!(!target_dir.join("third.txt").exists());
        assert_eq!(
            fs::read_dir(&target_dir).unwrap().flatten().count(),
            1,
            "only the committed target may remain"
        );
        assert!(first.exists() && second.exists() && third.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_failure_is_reported_per_item_without_touching_committed_items() {
        let root = temp_root("cleanup-fail");
        let target_dir = root.join("dst");
        fs::create_dir_all(&target_dir).unwrap();
        let first = root.join("first.txt");
        let second = root.join("large.bin");
        let third = root.join("third.txt");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, vec![5_u8; 256 * 1024]).unwrap();
        fs::write(&third, b"third").unwrap();
        let mut fs = HookedFs::new();
        fs.cleanup_fail = true;
        let cancel = CancelToken::new();
        let cancel_for_hook = cancel.clone();
        let copy_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let copy_count_for_hook = copy_count.clone();
        fs.after_copy = Some(Box::new(move |_source, _temp| {
            let count = copy_count_for_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if count == 2 {
                cancel_for_hook.cancel();
            }
        }));
        let mut job = preflight(
            1,
            JobRequest {
                kind: JobKind::Copy,
                sources: vec![first.clone(), second.clone(), third.clone()],
                target_dir: target_dir.clone(),
            },
            &fs,
        );
        run_job(&mut job, &fs, &cancel, &mut |_| {});
        assert_eq!(job.phase, JobPhase::Cancelled);
        assert!(matches!(job.items[0].state, ItemState::Committed { .. }));
        assert_eq!(fs::read(target_dir.join("first.txt")).unwrap(), b"first");
        assert_eq!(job.items[2].state, ItemState::Cancelled);
        assert!(matches!(
            &job.items[1].state,
            ItemState::Failed { reason } if reason.contains("清理未完成目标失败")
        ));
        let leftovers: Vec<_> = fs::read_dir(&target_dir).unwrap().flatten().collect();
        assert_eq!(
            leftovers.len(),
            2,
            "committed first item plus the uncleaned partial target"
        );
        assert_eq!(fs::read(&second).unwrap().len(), 256 * 1024);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn late_conflict_before_commit_preserves_source_and_new_target() {
        for (label, kind) in [("copy", JobKind::Copy), ("move", JobKind::Move)] {
            let root = temp_root(&format!("late-conflict-{label}"));
            let source = root.join("report.txt");
            let target_dir = root.join("dst");
            fs::create_dir_all(&target_dir).unwrap();
            fs::write(&source, b"source bytes").unwrap();
            let target = target_dir.join("report.txt");
            let late_target = target.clone();
            let target_identity = std::sync::Arc::new(std::sync::Mutex::new(None));
            let identity_slot = target_identity.clone();
            let fs = HookedFs::new().with_copy_hook(move |_source, _temp| {
                fs::write(&late_target, b"late target").unwrap();
                let identity = RealJobFs.identity(&late_target).unwrap();
                *identity_slot.lock().unwrap() = Some(identity);
            });
            let mut job = preflight(
                1,
                JobRequest {
                    kind,
                    sources: vec![source.clone()],
                    target_dir: target_dir.clone(),
                },
                &fs,
            );
            assert_eq!(job.phase, JobPhase::Running);
            run_job(&mut job, &fs, &CancelToken::new(), &mut |_| {});
            assert_eq!(job.phase, JobPhase::Finished);
            assert!(matches!(
                &job.items[0].state,
                ItemState::Failed { reason }
                    if reason.contains("未覆盖") || reason.contains("目标已存在")
            ));
            assert_eq!(fs::read(&target).unwrap(), b"late target");
            assert_eq!(
                RealJobFs.identity(&target).unwrap(),
                target_identity.lock().unwrap().unwrap()
            );
            assert_eq!(fs::read(&source).unwrap(), b"source bytes");
            assert_eq!(fs::read_dir(&target_dir).unwrap().flatten().count(), 1);
            let _ = fs::remove_dir_all(&root);
        }
    }
}
