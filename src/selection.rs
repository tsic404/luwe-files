use std::collections::BTreeSet;

use crate::entry::EntryId;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    selected: BTreeSet<EntryId>,
    focus: Option<EntryId>,
}

impl Selection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn selected_ids(&self) -> &BTreeSet<EntryId> {
        &self.selected
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn contains(&self, id: &EntryId) -> bool {
        self.selected.contains(id)
    }

    pub fn focus(&self) -> Option<&EntryId> {
        self.focus.as_ref()
    }

    pub fn set_focus(&mut self, id: Option<EntryId>) {
        self.focus = id;
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.focus = None;
    }

    pub fn select_single(&mut self, id: EntryId) {
        self.selected.clear();
        self.selected.insert(id.clone());
        self.focus = Some(id);
    }

    pub fn toggle(&mut self, id: EntryId) {
        if !self.selected.remove(&id) {
            self.selected.insert(id.clone());
        }
        self.focus = Some(id);
    }

    pub fn extend(&mut self, ids: impl IntoIterator<Item = EntryId>) {
        self.selected.extend(ids);
    }

    pub fn deselect(&mut self, id: &EntryId) {
        self.selected.remove(id);
    }

    /// Keeps only items that remain visible in the current result.
    /// The focus moves to the first remaining item when its item disappears.
    pub fn retain_visible(&mut self, visible: &[EntryId]) {
        let visible_set: BTreeSet<&EntryId> = visible.iter().collect();
        self.selected.retain(|id| visible_set.contains(id));
        let focus_visible = self
            .focus
            .as_ref()
            .is_some_and(|focus| visible_set.contains(focus));
        if !focus_visible {
            self.focus = visible.first().cloned();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> EntryId {
        EntryId::Synthetic(name.to_string())
    }

    #[test]
    fn retain_visible_drops_items_that_left_the_result() {
        let mut selection = Selection::new();
        selection.select_single(id("a"));
        selection.toggle(id("b"));
        selection.retain_visible(&[id("a"), id("c")]);
        assert!(selection.contains(&id("a")));
        assert!(!selection.contains(&id("b")));
        assert_eq!(selection.len(), 1);
    }

    #[test]
    fn focus_is_independent_from_selection() {
        let mut selection = Selection::new();
        selection.select_single(id("a"));
        selection.set_focus(Some(id("b")));
        assert!(selection.contains(&id("a")));
        assert!(!selection.contains(&id("b")));
        assert_eq!(selection.focus(), Some(&id("b")));
    }

    #[test]
    fn clearing_selection_also_clears_item_focus() {
        let mut selection = Selection::new();
        selection.select_single(id("a"));
        selection.set_focus(Some(id("b")));
        selection.clear();
        assert!(selection.is_empty());
        assert_eq!(selection.focus(), None);
    }
}
