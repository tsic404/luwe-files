use std::path::{Path, PathBuf};

use crate::actions::ActionState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuAction {
    Open,
    OpenWith,
    Paste,
    PinBookmark,
    OpenTerminal,
    Cut,
    Copy,
    Rename,
    MoveToTrash,
    Properties,
    NewFolder,
    Sort,
    ToggleHidden,
    RemoveBookmark,
    RestoreSelected,
    EmptyTrash,
}

impl MenuAction {
    pub fn label(self) -> &'static str {
        match self {
            MenuAction::Open => "打开",
            MenuAction::OpenWith => "打开方式",
            MenuAction::Paste => "粘贴",
            MenuAction::PinBookmark => "固定到书签",
            MenuAction::OpenTerminal => "在此目录打开终端",
            MenuAction::Cut => "剪切",
            MenuAction::Copy => "复制",
            MenuAction::Rename => "重命名",
            MenuAction::MoveToTrash => "移入回收站",
            MenuAction::Properties => "属性",
            MenuAction::NewFolder => "新建文件夹",
            MenuAction::Sort => "排序",
            MenuAction::ToggleHidden => "显示隐藏文件",
            MenuAction::RemoveBookmark => "移除书签",
            MenuAction::RestoreSelected => "恢复选中项",
            MenuAction::EmptyTrash => "清空回收站",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuTrigger {
    SingleFile { name: String },
    SingleDirectory { name: String },
    MultiSelection { count: usize },
    BlankDirectory { name: String },
    Bookmark { label: String },
    Trash,
    NetworkLocation { label: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MenuContext {
    pub actions: ActionPermissions,
    pub trash_has_selection: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionPermissions {
    pub copy: ActionState,
    pub cut: ActionState,
    pub rename: ActionState,
    pub move_to_trash: ActionState,
    pub paste: ActionState,
    pub new_folder: ActionState,
    pub open_terminal: ActionState,
    pub pin_bookmark: ActionState,
}

impl Default for ActionPermissions {
    fn default() -> Self {
        Self {
            copy: ActionState::enabled(),
            cut: ActionState::enabled(),
            rename: ActionState::enabled(),
            move_to_trash: ActionState::enabled(),
            paste: ActionState::disabled("剪贴板为空"),
            new_folder: ActionState::enabled(),
            open_terminal: ActionState::enabled(),
            pin_bookmark: ActionState::enabled(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub action: MenuAction,
    pub label: String,
    pub enabled: bool,
    pub reason: Option<String>,
}

impl MenuItem {
    fn enabled(action: MenuAction) -> Self {
        Self {
            action,
            label: action.label().to_string(),
            enabled: true,
            reason: None,
        }
    }

    fn disabled(action: MenuAction, reason: impl Into<String>) -> Self {
        Self {
            action,
            label: action.label().to_string(),
            enabled: false,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub title: String,
    pub groups: Vec<Vec<MenuItem>>,
}

impl MenuModel {
    pub fn actions(&self) -> Vec<MenuAction> {
        self.groups
            .iter()
            .flat_map(|group| group.iter().map(|item| item.action))
            .collect()
    }

    pub fn item(&self, action: MenuAction) -> Option<&MenuItem> {
        self.groups
            .iter()
            .flat_map(|group| group.iter())
            .find(|item| item.action == action)
    }
}

fn item_from(action: MenuAction, state: &ActionState) -> MenuItem {
    if state.enabled {
        MenuItem::enabled(action)
    } else {
        MenuItem::disabled(
            action,
            state
                .reason
                .clone()
                .unwrap_or_else(|| "当前不可用".to_string()),
        )
    }
}

fn trash_item(context: &MenuContext) -> MenuItem {
    item_from(MenuAction::MoveToTrash, &context.actions.move_to_trash)
}

fn terminal_item(context: &MenuContext) -> MenuItem {
    item_from(MenuAction::OpenTerminal, &context.actions.open_terminal)
}

fn paste_item(context: &MenuContext) -> MenuItem {
    item_from(MenuAction::Paste, &context.actions.paste)
}

fn pin_item(context: &MenuContext) -> MenuItem {
    item_from(MenuAction::PinBookmark, &context.actions.pin_bookmark)
}

fn file_operation_group(context: &MenuContext) -> Vec<MenuItem> {
    vec![
        item_from(MenuAction::Cut, &context.actions.cut),
        item_from(MenuAction::Copy, &context.actions.copy),
        item_from(MenuAction::Rename, &context.actions.rename),
        trash_item(context),
    ]
}

/// Builds the context menu for the exact trigger object (C-126). Items that do
/// not apply are omitted; applicable but unavailable items carry a reason.
pub fn menu_for(trigger: &MenuTrigger, context: &MenuContext) -> MenuModel {
    match trigger {
        MenuTrigger::SingleFile { name } => MenuModel {
            title: name.clone(),
            groups: vec![
                vec![
                    MenuItem::enabled(MenuAction::Open),
                    MenuItem::enabled(MenuAction::OpenWith),
                ],
                file_operation_group(context),
                vec![MenuItem::enabled(MenuAction::Properties)],
            ],
        },
        MenuTrigger::SingleDirectory { name } => MenuModel {
            title: name.clone(),
            groups: vec![
                vec![
                    MenuItem::enabled(MenuAction::Open),
                    paste_item(context),
                    pin_item(context),
                    terminal_item(context),
                ],
                file_operation_group(context),
                vec![MenuItem::enabled(MenuAction::Properties)],
            ],
        },
        MenuTrigger::MultiSelection { count } => MenuModel {
            title: format!("已选 {count} 项"),
            groups: vec![vec![
                item_from(MenuAction::Cut, &context.actions.cut),
                item_from(MenuAction::Copy, &context.actions.copy),
                trash_item(context),
            ]],
        },
        MenuTrigger::BlankDirectory { name } => {
            let new_folder = item_from(MenuAction::NewFolder, &context.actions.new_folder);
            MenuModel {
                title: name.clone(),
                groups: vec![
                    vec![new_folder, paste_item(context)],
                    vec![
                        MenuItem::enabled(MenuAction::Sort),
                        MenuItem::enabled(MenuAction::ToggleHidden),
                    ],
                    vec![pin_item(context), terminal_item(context)],
                ],
            }
        }
        MenuTrigger::Bookmark { label } => MenuModel {
            title: label.clone(),
            groups: vec![vec![
                MenuItem::enabled(MenuAction::Open),
                MenuItem::enabled(MenuAction::RemoveBookmark),
            ]],
        },
        MenuTrigger::Trash => MenuModel {
            title: "回收站".to_string(),
            groups: vec![vec![
                if context.trash_has_selection {
                    MenuItem::enabled(MenuAction::RestoreSelected)
                } else {
                    MenuItem::disabled(MenuAction::RestoreSelected, "未选择回收站项目")
                },
                MenuItem::enabled(MenuAction::EmptyTrash),
            ]],
        },
        MenuTrigger::NetworkLocation { label } => MenuModel {
            title: label.clone(),
            groups: vec![vec![
                MenuItem::enabled(MenuAction::Open),
                MenuItem::enabled(MenuAction::Properties),
                pin_item(context),
            ]],
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropOption {
    MoveHere,
    CopyHere,
    Cancel,
}

impl DropOption {
    pub fn label(self) -> &'static str {
        match self {
            DropOption::MoveHere => "移动到此处",
            DropOption::CopyHere => "复制到此处",
            DropOption::Cancel => "取消",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropOptionState {
    pub option: DropOption,
    pub enabled: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropMenuModel {
    pub target_display: String,
    pub options: Vec<DropOptionState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropRejection {
    NoSources,
    TargetNotDirectory(String),
    TargetInsideSource(String),
}

impl DropRejection {
    pub fn reason(&self) -> String {
        match self {
            DropRejection::NoSources => "没有可拖放的项目".to_string(),
            DropRejection::TargetNotDirectory(detail) => format!("目标不是目录：{detail}"),
            DropRejection::TargetInsideSource(detail) => {
                format!("不能将目录拖到自身或其后代：{detail}")
            }
        }
    }
}

pub trait DropFs {
    fn is_directory(&self, path: &Path) -> bool;
    fn can_write_dir(&self, path: &Path) -> bool;
    fn can_read(&self, path: &Path) -> bool;
    fn can_remove(&self, path: &Path) -> bool;
}

pub fn evaluate_drop(
    sources: &[PathBuf],
    target: &Path,
    target_display: &str,
    fs: &dyn DropFs,
) -> Result<DropMenuModel, DropRejection> {
    if sources.is_empty() {
        return Err(DropRejection::NoSources);
    }
    if !fs.is_directory(target) {
        return Err(DropRejection::TargetNotDirectory(
            target.display().to_string(),
        ));
    }
    let canonical_target = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    for source in sources {
        let is_dir = fs.is_directory(source);
        if !is_dir {
            continue;
        }
        let canonical_source =
            std::fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
        if canonical_target == canonical_source || canonical_target.starts_with(&canonical_source) {
            return Err(DropRejection::TargetInsideSource(
                source.display().to_string(),
            ));
        }
    }
    let writable = fs.can_write_dir(target);
    let all_readable = sources.iter().all(|source| fs.can_read(source));
    let all_removable = sources.iter().all(|source| fs.can_remove(source));
    let copy_enabled = writable && all_readable;
    let copy_reason = if !writable {
        Some("目标目录不可写".to_string())
    } else if !all_readable {
        Some("部分源对象不可读".to_string())
    } else {
        None
    };
    let move_enabled = writable && all_readable && all_removable;
    let move_reason = if !writable {
        Some("目标目录不可写".to_string())
    } else if !all_readable {
        Some("部分源对象不可读".to_string())
    } else if !all_removable {
        Some("没有移除源对象的权限，仅可复制".to_string())
    } else {
        None
    };
    Ok(DropMenuModel {
        target_display: target_display.to_string(),
        options: vec![
            DropOptionState {
                option: DropOption::MoveHere,
                enabled: move_enabled,
                reason: move_reason,
            },
            DropOptionState {
                option: DropOption::CopyHere,
                enabled: copy_enabled,
                reason: copy_reason,
            },
            DropOptionState {
                option: DropOption::Cancel,
                enabled: true,
                reason: None,
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(model: &MenuModel) -> Vec<&'static str> {
        model
            .groups
            .iter()
            .flatten()
            .map(|item| item.action.label())
            .collect()
    }

    #[test]
    fn file_menu_has_open_file_ops_and_properties_groups() {
        let model = menu_for(
            &MenuTrigger::SingleFile {
                name: "report.pdf".into(),
            },
            &MenuContext::default(),
        );
        assert_eq!(model.title, "report.pdf");
        assert_eq!(
            names(&model),
            vec![
                "打开",
                "打开方式",
                "剪切",
                "复制",
                "重命名",
                "移入回收站",
                "属性"
            ]
        );
        assert_eq!(model.groups.len(), 3);
    }

    #[test]
    fn directory_menu_adds_paste_pin_and_terminal() {
        let model = menu_for(
            &MenuTrigger::SingleDirectory {
                name: "docs".into(),
            },
            &MenuContext::default(),
        );
        assert_eq!(
            names(&model),
            vec![
                "打开",
                "粘贴",
                "固定到书签",
                "在此目录打开终端",
                "剪切",
                "复制",
                "重命名",
                "移入回收站",
                "属性"
            ]
        );
        let paste = model.item(MenuAction::Paste).unwrap();
        assert!(!paste.enabled);
        assert_eq!(paste.reason.as_deref(), Some("剪贴板为空"));
    }

    #[test]
    fn multi_selection_and_blank_menus_omit_inapplicable_items() {
        let multi = menu_for(
            &MenuTrigger::MultiSelection { count: 3 },
            &MenuContext::default(),
        );
        assert_eq!(names(&multi), vec!["剪切", "复制", "移入回收站"]);
        let blank = menu_for(
            &MenuTrigger::BlankDirectory {
                name: "workspace".into(),
            },
            &MenuContext::default(),
        );
        assert_eq!(
            names(&blank),
            vec![
                "新建文件夹",
                "粘贴",
                "排序",
                "显示隐藏文件",
                "固定到书签",
                "在此目录打开终端"
            ]
        );
    }

    #[test]
    fn bookmark_trash_and_network_menus_match_contract() {
        let bookmark = menu_for(
            &MenuTrigger::Bookmark {
                label: "docs".into(),
            },
            &MenuContext::default(),
        );
        assert_eq!(names(&bookmark), vec!["打开", "移除书签"]);
        let trash = menu_for(&MenuTrigger::Trash, &MenuContext::default());
        assert_eq!(names(&trash), vec!["恢复选中项", "清空回收站"]);
        assert!(!trash.item(MenuAction::RestoreSelected).unwrap().enabled);
        let network = menu_for(
            &MenuTrigger::NetworkLocation {
                label: "smb://nas/share".into(),
            },
            &MenuContext::default(),
        );
        assert_eq!(names(&network), vec!["打开", "属性", "固定到书签"]);
    }

    #[test]
    fn unavailable_actions_explain_reason() {
        let context = MenuContext {
            actions: ActionPermissions {
                new_folder: ActionState::disabled("当前位置不可写"),
                open_terminal: ActionState::disabled("位置类型不支持"),
                move_to_trash: ActionState::disabled("卷不支持回收站"),
                paste: ActionState::disabled("当前位置不可写"),
                ..ActionPermissions::default()
            },
            ..MenuContext::default()
        };
        let model = menu_for(
            &MenuTrigger::BlankDirectory {
                name: "readonly".into(),
            },
            &context,
        );
        let new_folder = model.item(MenuAction::NewFolder).unwrap();
        assert!(!new_folder.enabled);
        assert_eq!(new_folder.reason.as_deref(), Some("当前位置不可写"));
        let terminal = model.item(MenuAction::OpenTerminal).unwrap();
        assert!(!terminal.enabled);
        assert_eq!(terminal.reason.as_deref(), Some("位置类型不支持"));
        let file = menu_for(
            &MenuTrigger::SingleFile {
                name: "a.txt".into(),
            },
            &context,
        );
        let trash = file.item(MenuAction::MoveToTrash).unwrap();
        assert!(!trash.enabled);
        assert_eq!(trash.reason.as_deref(), Some("卷不支持回收站"));
    }

    struct DropTestFs {
        writable: bool,
        removable: bool,
        readable: bool,
    }

    impl DropFs for DropTestFs {
        fn is_directory(&self, path: &Path) -> bool {
            path.is_dir()
        }
        fn can_write_dir(&self, _path: &Path) -> bool {
            self.writable
        }
        fn can_read(&self, _path: &Path) -> bool {
            self.readable
        }
        fn can_remove(&self, _path: &Path) -> bool {
            self.removable
        }
    }

    #[test]
    fn drop_requires_explicit_action_and_explains_unavailable_move() {
        let root = std::env::temp_dir().join(format!("luwe-files-drop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let source = root.join("src");
        let target = root.join("dst");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let nested = source.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let file = source.join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let fs = DropTestFs {
            writable: true,
            removable: false,
            readable: true,
        };
        let model = evaluate_drop(std::slice::from_ref(&file), &target, "dst", &fs).unwrap();
        let move_option = model
            .options
            .iter()
            .find(|option| option.option == DropOption::MoveHere)
            .unwrap();
        assert!(!move_option.enabled);
        assert!(move_option.reason.as_deref().unwrap().contains("仅可复制"));
        let copy_option = model
            .options
            .iter()
            .find(|option| option.option == DropOption::CopyHere)
            .unwrap();
        assert!(copy_option.enabled);
        let cancel = model
            .options
            .iter()
            .find(|option| option.option == DropOption::Cancel)
            .unwrap();
        assert!(cancel.enabled);
        assert!(matches!(
            evaluate_drop(std::slice::from_ref(&source), &nested, "src/nested", &fs),
            Err(DropRejection::TargetInsideSource(_))
        ));
        assert!(matches!(
            evaluate_drop(&[file], &source.join("a.txt"), "a.txt", &fs),
            Err(DropRejection::TargetNotDirectory(_))
        ));
        let _ = std::fs::remove_dir_all(&root);
    }
}
