use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::entry::Entry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortField {
    Name,
    Size,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortOrder {
    pub field: SortField,
    pub direction: SortDirection,
}

impl Default for SortOrder {
    fn default() -> Self {
        Self {
            field: SortField::Name,
            direction: SortDirection::Ascending,
        }
    }
}

impl SortOrder {
    pub fn label(&self) -> String {
        let field = match self.field {
            SortField::Name => "名称",
            SortField::Size => "大小",
            SortField::Modified => "修改时间",
        };
        let arrow = match self.direction {
            SortDirection::Ascending => "↑",
            SortDirection::Descending => "↓",
        };
        format!("排序 · {field} {arrow}")
    }

    pub fn toggled_direction(self) -> Self {
        let direction = match self.direction {
            SortDirection::Ascending => SortDirection::Descending,
            SortDirection::Descending => SortDirection::Ascending,
        };
        Self { direction, ..self }
    }
}

fn name_cmp(left: &str, right: &str) -> Ordering {
    let lower_left = left.to_lowercase();
    let lower_right = right.to_lowercase();
    lower_left.cmp(&lower_right).then_with(|| left.cmp(right))
}

pub fn compare_entries(left: &Entry, right: &Entry, order: SortOrder) -> Ordering {
    let primary = match order.field {
        SortField::Name => {
            let ordering = name_cmp(&left.name, &right.name);
            match order.direction {
                SortDirection::Ascending => ordering,
                SortDirection::Descending => ordering.reverse(),
            }
        }
        SortField::Size => match (left.size, right.size) {
            (Some(a), Some(b)) => {
                let ordering = a.cmp(&b);
                match order.direction {
                    SortDirection::Ascending => ordering,
                    SortDirection::Descending => ordering.reverse(),
                }
            }
            // Unknown values always sort after known values.
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
        SortField::Modified => match (left.modified, right.modified) {
            (Some(a), Some(b)) => {
                let ordering = a.cmp(&b);
                match order.direction {
                    SortDirection::Ascending => ordering,
                    SortDirection::Descending => ordering.reverse(),
                }
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
    };
    primary.then_with(|| name_cmp(&left.name, &right.name))
}

pub fn sorted_entries(
    entries: &[Entry],
    order: SortOrder,
    show_hidden: bool,
    query: &str,
) -> Vec<Entry> {
    let mut result: Vec<Entry> = entries
        .iter()
        .filter(|entry| show_hidden || !entry.is_hidden())
        .filter(|entry| query.is_empty() || entry.name.starts_with(query))
        .cloned()
        .collect();
    result.sort_by(|left, right| compare_entries(left, right, order));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use crate::entry::{EntryId, EntryKind};

    fn entry(name: &str, size: Option<u64>, modified_secs: Option<u64>) -> Entry {
        Entry {
            id: EntryId::Synthetic(name.to_string()),
            name: name.to_string(),
            path: PathBuf::from("/a").join(name),
            kind: EntryKind::File,
            size,
            modified: modified_secs.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)),
            hidden: name.starts_with('.'),
            symlink: false,
        }
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    fn order(field: SortField, direction: SortDirection) -> SortOrder {
        SortOrder { field, direction }
    }

    #[test]
    fn default_order_is_name_ascending_with_hidden_items_excluded() {
        let entries = vec![
            entry("beta.txt", Some(1), Some(1)),
            entry(".hidden", Some(1), Some(1)),
            entry("Alpha.txt", Some(1), Some(1)),
            entry("alpha.txt", Some(1), Some(1)),
        ];
        let result = sorted_entries(&entries, SortOrder::default(), false, "");
        assert_eq!(names(&result), vec!["Alpha.txt", "alpha.txt", "beta.txt"]);
        let with_hidden = sorted_entries(&entries, SortOrder::default(), true, "");
        assert_eq!(
            names(&with_hidden),
            vec![".hidden", "Alpha.txt", "alpha.txt", "beta.txt"]
        );
    }

    #[test]
    fn equal_primary_values_tie_break_by_name_ascending_in_both_directions() {
        let entries = vec![
            entry("b.txt", Some(5), Some(10)),
            entry("c.txt", Some(9), Some(10)),
            entry("a.txt", Some(5), Some(10)),
        ];
        let size_desc = sorted_entries(
            &entries,
            order(SortField::Size, SortDirection::Descending),
            true,
            "",
        );
        assert_eq!(names(&size_desc), vec!["c.txt", "a.txt", "b.txt"]);
        let modified_asc = sorted_entries(
            &entries,
            order(SortField::Modified, SortDirection::Ascending),
            true,
            "",
        );
        assert_eq!(names(&modified_asc), vec!["a.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn unknown_size_and_modified_values_always_sort_last() {
        let entries = vec![
            entry("missing-a.txt", None, None),
            entry("one.txt", Some(1), Some(1)),
            entry("missing-b.txt", None, None),
        ];
        for direction in [SortDirection::Ascending, SortDirection::Descending] {
            for field in [SortField::Size, SortField::Modified] {
                let result = sorted_entries(&entries, order(field, direction), true, "");
                assert_eq!(
                    names(&result),
                    vec!["one.txt", "missing-a.txt", "missing-b.txt"]
                );
            }
        }
    }

    #[test]
    fn prefix_query_matches_only_names_starting_with_query() {
        let entries = vec![
            entry("项目周报.md", Some(1), Some(1)),
            entry("周报初稿.txt", Some(1), Some(1)),
            entry("月度周报.txt", Some(1), Some(1)),
        ];
        let result = sorted_entries(&entries, SortOrder::default(), true, "周报");
        assert_eq!(names(&result), vec!["周报初稿.txt"]);
        assert!(sorted_entries(&entries, SortOrder::default(), true, "不存在").is_empty());
    }
}
