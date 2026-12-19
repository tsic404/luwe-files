use crate::entry::{Entry, EntryId};
use crate::location::Location;
use crate::prefs::{Preferences, ViewMode};
use crate::properties::VolumeUsage;
use crate::selection::Selection;
use crate::sort::{sorted_entries, SortOrder};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnavailableReason {
    PermissionDenied(String),
    VolumeRemoved(String),
    NetworkUnavailable(String),
    InvalidAddress(String),
    NotADirectory(String),
    ReadFailed(String),
}

impl UnavailableReason {
    pub fn title(&self) -> &'static str {
        match self {
            UnavailableReason::PermissionDenied(_) => "权限不足",
            UnavailableReason::VolumeRemoved(_) => "位置不可用：卷已卸载",
            UnavailableReason::NetworkUnavailable(_) => "网络位置不可用",
            UnavailableReason::InvalidAddress(_) => "地址无效",
            UnavailableReason::NotADirectory(_) => "不是目录",
            UnavailableReason::ReadFailed(_) => "无法读取当前目录",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            UnavailableReason::PermissionDenied(detail)
            | UnavailableReason::VolumeRemoved(detail)
            | UnavailableReason::NetworkUnavailable(detail)
            | UnavailableReason::InvalidAddress(detail)
            | UnavailableReason::NotADirectory(detail)
            | UnavailableReason::ReadFailed(detail) => detail,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseStatus {
    Loading,
    Ready,
    Empty,
    NoMatch { query: String },
    Unavailable { reason: UnavailableReason },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectorySnapshot {
    pub location: Location,
    pub entries: Vec<Entry>,
    pub volume: Option<VolumeUsage>,
}

#[derive(Debug, Clone)]
pub struct BrowseState {
    generation: u64,
    location: Location,
    query: String,
    status: BrowseStatus,
    all_entries: Vec<Entry>,
    entries: Vec<Entry>,
    selection: Selection,
    selection_checked: Vec<EntryId>,
    view: ViewMode,
    sort: SortOrder,
    show_hidden: bool,
    history: Vec<Location>,
    history_index: usize,
    pending_history: bool,
    volume: Option<VolumeUsage>,
    needs_reread: bool,
}

impl BrowseState {
    pub fn new(location: Location, prefs: Preferences) -> Self {
        Self {
            generation: 0,
            location,
            query: String::new(),
            status: BrowseStatus::Loading,
            all_entries: Vec::new(),
            entries: Vec::new(),
            selection: Selection::new(),
            selection_checked: Vec::new(),
            view: prefs.view,
            sort: prefs.sort,
            show_hidden: prefs.show_hidden,
            history: Vec::new(),
            history_index: 0,
            pending_history: false,
            volume: None,
            needs_reread: false,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn location(&self) -> &Location {
        &self.location
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn status(&self) -> &BrowseStatus {
        &self.status
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn all_entries(&self) -> &[Entry] {
        &self.all_entries
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    pub fn selection_mut(&mut self) -> &mut Selection {
        &mut self.selection
    }

    pub fn view(&self) -> ViewMode {
        self.view
    }

    pub fn sort(&self) -> SortOrder {
        self.sort
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn volume(&self) -> Option<&VolumeUsage> {
        self.volume.as_ref()
    }

    pub fn history(&self) -> &[Location] {
        &self.history
    }

    pub fn history_index(&self) -> usize {
        self.history_index
    }

    pub fn set_history_index(&mut self, index: usize) {
        self.history_index = index.min(self.history.len().saturating_sub(1));
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    pub fn is_available(&self) -> bool {
        !matches!(self.status, BrowseStatus::Unavailable { .. })
    }

    /// Starts a new browse request. The old selection is dropped immediately
    /// so a late answer from a previous location can never restore it.
    pub fn begin_navigation(&mut self, location: Location, record_history: bool) {
        self.generation += 1;
        self.location = location.clone();
        self.query.clear();
        self.status = BrowseStatus::Loading;
        self.all_entries.clear();
        self.entries.clear();
        self.selection.clear();
        self.volume = None;
        self.needs_reread = false;
        self.pending_history = record_history;
    }

    fn commit_history(&mut self) {
        if !self.pending_history {
            return;
        }
        self.pending_history = false;
        self.history.truncate(self.history_index + 1);
        if self.history.last() != Some(&self.location) {
            self.history.push(self.location.clone());
        }
        self.history_index = self.history.len().saturating_sub(1);
    }

    pub fn begin_refresh(&mut self) {
        self.generation += 1;
        self.status = BrowseStatus::Loading;
    }

    /// Applies a directory result only when it belongs to the current request.
    pub fn apply_result(
        &mut self,
        generation: u64,
        location: &Location,
        result: Result<DirectorySnapshot, UnavailableReason>,
    ) -> bool {
        if generation != self.generation || location != &self.location {
            return false;
        }
        match result {
            Ok(snapshot) => {
                self.commit_history();
                self.all_entries = snapshot.entries;
                self.volume = snapshot.volume;
                self.needs_reread = false;
                self.rebuild_view();
                true
            }
            Err(reason) => {
                self.pending_history = false;
                self.all_entries.clear();
                self.entries.clear();
                self.selection.clear();
                self.volume = None;
                self.status = BrowseStatus::Unavailable { reason };
                true
            }
        }
    }

    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.rebuild_view();
    }

    pub fn clear_query(&mut self) {
        self.query.clear();
        self.rebuild_view();
    }

    pub fn set_view(&mut self, view: ViewMode) {
        self.view = view;
    }

    pub fn set_sort(&mut self, sort: SortOrder) {
        self.sort = sort;
        self.rebuild_view();
    }

    pub fn set_show_hidden(&mut self, show_hidden: bool) {
        self.show_hidden = show_hidden;
        self.rebuild_view();
    }

    pub fn apply_preferences(&mut self, prefs: Preferences) {
        self.view = prefs.view;
        self.sort = prefs.sort;
        self.show_hidden = prefs.show_hidden;
        self.rebuild_view();
    }

    /// Called when the change watcher loses continuity. The caller must issue
    /// a fresh read of the current directory.
    pub fn on_watch_gap(&mut self) {
        self.needs_reread = true;
    }

    pub fn needs_reread(&self) -> bool {
        self.needs_reread
    }

    pub fn mark_unavailable(&mut self, reason: UnavailableReason) {
        self.pending_history = false;
        self.status = BrowseStatus::Unavailable { reason };
        self.all_entries.clear();
        self.entries.clear();
        self.selection.clear();
        self.volume = None;
    }

    pub fn rebuild_view(&mut self) {
        if matches!(self.status, BrowseStatus::Unavailable { .. }) {
            self.entries.clear();
            self.selection.clear();
            return;
        }
        self.entries = sorted_entries(&self.all_entries, self.sort, self.show_hidden, &self.query);
        let visible: Vec<EntryId> = self.entries.iter().map(|entry| entry.id.clone()).collect();
        self.selection.retain_visible(&visible);
        self.selection_checked = visible;
        if self.all_entries.is_empty() && self.query.is_empty() {
            self.status = BrowseStatus::Empty;
        } else if self.entries.is_empty() && !self.query.is_empty() {
            self.status = BrowseStatus::NoMatch {
                query: self.query.clone(),
            };
        } else if self.entries.is_empty() && !self.show_hidden && !self.all_entries.is_empty() {
            self.status = BrowseStatus::Empty;
        } else {
            self.status = BrowseStatus::Ready;
        }
    }

    pub fn visible_for_selection_check(&self) -> &[EntryId] {
        &self.selection_checked
    }

    pub fn has_visible_entries(&self) -> bool {
        !self.entries.is_empty()
    }

    pub fn can_perform_selection_actions(&self) -> bool {
        self.is_available() && !self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use crate::location::LocalLocation;
    use crate::prefs::{Preferences, ViewMode};
    use std::time::{Duration, UNIX_EPOCH};

    fn entry(name: &str, size: Option<u64>, hidden: bool) -> Entry {
        Entry {
            id: EntryId::Synthetic(name.to_string()),
            name: name.to_string(),
            path: format!("/tmp/{name}").into(),
            kind: EntryKind::File,
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(100)),
            hidden,
            symlink: false,
        }
    }

    fn state() -> BrowseState {
        let mut state = BrowseState::new(
            Location::Local(LocalLocation::new("/a")),
            Preferences::default(),
        );
        state.begin_navigation(Location::Local(LocalLocation::new("/a")), true);
        state
    }

    fn snapshot(location: &str, entries: Vec<Entry>) -> DirectorySnapshot {
        DirectorySnapshot {
            location: Location::Local(LocalLocation::new(location)),
            entries,
            volume: None,
        }
    }

    #[test]
    fn late_result_from_previous_directory_does_not_replace_current_one() {
        let mut state = state();
        let old_gen = state.generation();
        let old_location = state.location().clone();
        state
            .selection_mut()
            .select_single(EntryId::Synthetic("old".into()));
        state.begin_navigation(Location::Local(LocalLocation::new("/b")), true);
        let applied = state.apply_result(
            old_gen,
            &old_location,
            Ok(snapshot("/a", vec![entry("old", Some(1), false)])),
        );
        assert!(!applied);
        assert!(!state
            .selection()
            .contains(&EntryId::Synthetic("old".into())));
        assert!(matches!(state.status(), BrowseStatus::Loading));
    }

    #[test]
    fn stale_generation_at_same_location_does_not_replace_applied_result_or_selection() {
        let mut state = state();
        let location = state.location().clone();
        let first_gen = state.generation();
        state
            .apply_result(
                first_gen,
                &location,
                Ok(snapshot("/a", vec![entry("old.txt", Some(1), false)])),
            )
            .then_some(())
            .unwrap();
        state.begin_refresh();
        let current_gen = state.generation();
        state
            .apply_result(
                current_gen,
                &location,
                Ok(snapshot(
                    "/a",
                    vec![
                        entry("new.txt", Some(2), false),
                        entry("kept.txt", Some(3), false),
                    ],
                )),
            )
            .then_some(())
            .unwrap();
        state
            .selection_mut()
            .select_single(EntryId::Synthetic("new.txt".into()));
        let applied = state.apply_result(
            first_gen,
            &location,
            Ok(snapshot("/a", vec![entry("stale.txt", Some(9), false)])),
        );
        assert!(!applied);
        let names: Vec<&str> = state.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["kept.txt", "new.txt"]);
        assert!(state
            .selection()
            .contains(&EntryId::Synthetic("new.txt".into())));
        assert!(!state
            .selection()
            .contains(&EntryId::Synthetic("stale.txt".into())));
        assert!(!state
            .selection()
            .contains(&EntryId::Synthetic("old.txt".into())));
        assert!(state.can_perform_selection_actions());
        assert_eq!(state.generation(), current_gen);
    }

    #[test]
    fn current_result_sorts_and_filters_hidden_and_prefix() {
        let mut state = state();
        let gen = state.generation();
        let location = state.location().clone();
        state
            .apply_result(
                gen,
                &location,
                Ok(snapshot(
                    "/a",
                    vec![
                        entry("beta", Some(10), false),
                        entry("Alpha", Some(5), false),
                        entry(".secret", Some(1), false),
                    ],
                )),
            )
            .then_some(())
            .unwrap();
        let names: Vec<&str> = state.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "beta"]);
        state.set_show_hidden(true);
        let names: Vec<&str> = state.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec![".secret", "Alpha", "beta"]);
        state.set_query("Al".to_string());
        let names: Vec<&str> = state.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha"]);
        assert_eq!(state.status(), &BrowseStatus::Ready);
        state.set_query("zzz".to_string());
        assert_eq!(
            state.status(),
            &BrowseStatus::NoMatch {
                query: "zzz".to_string()
            }
        );
    }

    #[test]
    fn selection_survives_view_and_sort_but_not_hidden_filter() {
        let mut state = state();
        let gen = state.generation();
        let location = state.location().clone();
        state
            .apply_result(
                gen,
                &location,
                Ok(snapshot(
                    "/a",
                    vec![entry("a", Some(2), false), entry(".hidden", Some(1), false)],
                )),
            )
            .then_some(())
            .unwrap();
        state.set_show_hidden(true);
        state
            .selection_mut()
            .select_single(EntryId::Synthetic(".hidden".into()));
        state.selection_mut().toggle(EntryId::Synthetic("a".into()));
        state.set_view(ViewMode::Grid);
        state.set_sort(SortOrder {
            field: crate::sort::SortField::Size,
            direction: crate::sort::SortDirection::Descending,
        });
        assert!(state
            .selection()
            .contains(&EntryId::Synthetic(".hidden".into())));
        assert!(state.selection().contains(&EntryId::Synthetic("a".into())));
        state.set_show_hidden(false);
        assert!(!state
            .selection()
            .contains(&EntryId::Synthetic(".hidden".into())));
        assert!(state.selection().contains(&EntryId::Synthetic("a".into())));
    }

    #[test]
    fn clearing_query_does_not_restore_old_selection() {
        let mut state = state();
        let gen = state.generation();
        let location = state.location().clone();
        state
            .apply_result(
                gen,
                &location,
                Ok(snapshot(
                    "/a",
                    vec![
                        entry("month.pdf", None, false),
                        entry("other.txt", None, false),
                    ],
                )),
            )
            .then_some(())
            .unwrap();
        state
            .selection_mut()
            .select_single(EntryId::Synthetic("month.pdf".into()));
        state.set_query("month".to_string());
        assert_eq!(state.entries().len(), 1);
        assert!(state
            .selection()
            .contains(&EntryId::Synthetic("month.pdf".into())));
        state.set_query("zzz".to_string());
        assert!(state.selection().is_empty());
        state.clear_query();
        assert!(state.selection().is_empty());
        assert_eq!(state.entries().len(), 2);
    }

    #[test]
    fn unavailable_location_clears_old_list_and_selection() {
        let mut state = state();
        let gen = state.generation();
        let location = state.location().clone();
        state
            .apply_result(
                gen,
                &location,
                Ok(snapshot("/a", vec![entry("one.txt", Some(1), false)])),
            )
            .then_some(())
            .unwrap();
        state
            .selection_mut()
            .select_single(EntryId::Synthetic("one.txt".into()));
        state.begin_refresh();
        let gen = state.generation();
        let location = state.location().clone();
        state
            .apply_result(
                gen,
                &location,
                Err(UnavailableReason::VolumeRemoved("卷已卸载".to_string())),
            )
            .then_some(())
            .unwrap();
        assert!(state.entries().is_empty());
        assert!(state.selection().is_empty());
        assert!(!state.can_perform_selection_actions());
    }
}
