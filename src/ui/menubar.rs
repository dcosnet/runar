//! Top menubar — File / Edit / View / Go / Bookmarks / Help.
//!
//! iced 0.13 has no menubar widget, so the bar is a row of `button`
//! primitives. A menu doesn't drop down from it: the chosen menu's
//! entries are put on the ticker line right beneath the bar (see
//! `ui::menu`). This module decides what each menu holds and which of its
//! entries apply right now.
//!
//! ## Menu structure
//!
//! Mirrors Thunar, with PCManFM's additions:
//!
//!   * **File** — New Window, New Tab, Open Terminal Here, Open / Open
//!     With / Open in New Tab, New Folder / New File / New from Template,
//!     Rename, Move to Trash, Delete Permanently, Properties, Close Tab,
//!     Close Window. Inside the trash: Restore, Empty Trash.
//!   * **Edit** — Undo / Redo, Cut / Copy / Paste / Paste Into Folder,
//!     the delete actions, Select All / Invert / Deselect / by Pattern,
//!     Preferences.
//!   * **View** — Reload, Icons / Detailed List, sort key and direction,
//!     folders first, hidden files, zoom, sidebar and status bar.
//!   * **Go** — Up / Back / Forward / Home, Next / Previous Tab, Edit
//!     Path, Open Trash, and the fixed locations.
//!   * **Bookmarks** — Add Current Directory, Edit Bookmarks, the list.
//!   * **Help** — About, Keyboard Shortcuts, Online Documentation.
//!
//! Entries that can't apply right now (Paste with an empty clipboard,
//! Rename with nothing selected, Back at the start of the history) are
//! grayed out rather than silently ignored.

use super::menu::MenuEntry;
use super::Message;
use crate::config::prefs::{SortBy, ViewMode};
use iced::widget::{button, container, row, text, Space};
use iced::{Alignment, Color, Element, Length};
use std::path::PathBuf;

/// Which top-level menu is currently open, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    File,
    Edit,
    View,
    Go,
    Bookmarks,
    Help,
}

impl MenuKind {
    pub fn label(self) -> &'static str {
        match self {
            MenuKind::File => "File",
            MenuKind::Edit => "Edit",
            MenuKind::View => "View",
            MenuKind::Go => "Go",
            MenuKind::Bookmarks => "Bookmarks",
            MenuKind::Help => "Help",
        }
    }

    pub const ALL: [MenuKind; 6] = [
        MenuKind::File,
        MenuKind::Edit,
        MenuKind::View,
        MenuKind::Go,
        MenuKind::Bookmarks,
        MenuKind::Help,
    ];
}

/// Draw the bar: one button per menu, the open one lit.
pub fn view(app: &super::App) -> Element<'static, Message> {
    let open = app.open_menu();
    let mut bar = row![].spacing(0).align_y(Alignment::Center);

    for kind in MenuKind::ALL {
        let is_open = open == Some(kind);
        bar = bar.push(
            button(text(kind.label()).size(13))
                .padding([4, 10])
                .style(move |theme: &iced::Theme, status: button::Status| {
                    let base = button::secondary(theme, status);
                    let bg = if is_open {
                        Some(Color::from_rgb(0.18, 0.32, 0.55).into())
                    } else if matches!(status, button::Status::Hovered) {
                        Some(Color::from_rgb(0.18, 0.18, 0.20).into())
                    } else {
                        None
                    };
                    button::Style {
                        background: bg.or(base.background),
                        ..base
                    }
                })
                .on_press(Message::MenuToggled(kind)),
        );
    }

    container(bar.push(Space::new(Length::Fill, 0)))
        .padding([2, 4])
        .style(|_: &iced::Theme| container::Style {
            background: Some(Color::from_rgb(0.10, 0.10, 0.11).into()),
            ..Default::default()
        })
        .into()
}

/// The entries of the open menu; `None` when no menu is open.
pub fn open_items(app: &super::App) -> Option<Vec<MenuEntry>> {
    let kind = app.open_menu()?;
    Some(
        match kind {
            MenuKind::File => file_items(app),
            MenuKind::Edit => edit_items(app),
            MenuKind::View => view_items(app),
            MenuKind::Go => go_items(app),
            MenuKind::Bookmarks => bookmark_items(app),
            MenuKind::Help => vec![
                MenuEntry::entry("About runar", Message::ShowAbout),
                MenuEntry::entry_with_shortcut("Keyboard Shortcuts", "F1", Message::ShortcutsDialog),
                MenuEntry::separator(),
                MenuEntry::entry("Online Documentation", Message::OpenDocs),
            ],
        },
    )
}

fn file_items(app: &super::App) -> Vec<MenuEntry> {
    let selection = app.selected_paths();
    let has_selection = !selection.is_empty();
    let in_trash = app.in_trash_view();

    let mut items = vec![
        MenuEntry::entry_with_shortcut("New Window", "Ctrl+N", Message::NewWindow),
        MenuEntry::entry_with_shortcut("New Tab", "Ctrl+T", Message::NewTab),
        MenuEntry::entry_with_shortcut(
            "Open Terminal Here",
            "Ctrl+Shift+T",
            Message::OpenTerminalHere,
        ),
        MenuEntry::separator(),
    ];

    if in_trash {
        if has_selection {
            items.push(MenuEntry::entry_with_shortcut(
                "Restore Selected",
                "Enter",
                Message::RestoreSelection,
            ));
        } else {
            items.push(MenuEntry::disabled_entry_with_shortcut(
                "Restore Selected",
                "Enter",
            ));
        }
        items.push(MenuEntry::entry("Empty Trash", Message::EmptyTrash));
    } else {
        // "Open" acts on the keyboard-cursor row of the selection.
        match app.selected() {
            Some(i) => items.push(MenuEntry::entry_with_shortcut(
                "Open",
                "Enter",
                Message::EntryActivated(i, false),
            )),
            None => items.push(MenuEntry::disabled_entry_with_shortcut("Open", "Enter")),
        }
        if has_selection {
            items.push(MenuEntry::entry("Open With…", Message::OpenWithDialog));
        } else {
            items.push(MenuEntry::disabled_entry("Open With…"));
        }
        if let Some(dir) = single_selected_dir(app) {
            items.push(MenuEntry::entry(
                "Open in New Tab",
                Message::OpenInNewTab(dir),
            ));
        }
    }

    items.push(MenuEntry::separator());
    if !in_trash {
        items.push(MenuEntry::entry_with_shortcut(
            "New Folder",
            "Ctrl+Shift+N",
            Message::NewFolder,
        ));
        items.push(MenuEntry::entry_with_shortcut(
            "New File",
            "Ctrl+Alt+N",
            Message::NewFile,
        ));
        items.push(MenuEntry::entry("New from Template…", Message::NewFromTemplate));
    }
    items.push(MenuEntry::separator());

    if selection.len() == 1 {
        items.push(MenuEntry::entry_with_shortcut("Rename", "F2", Message::RenameSelection));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Rename", "F2"));
    }

    if in_trash {
        if has_selection {
            items.push(MenuEntry::entry_with_shortcut(
                "Delete Permanently",
                "Delete",
                Message::DeleteSelection,
            ));
        } else {
            items.push(MenuEntry::disabled_entry_with_shortcut(
                "Delete Permanently",
                "Delete",
            ));
        }
    } else if has_selection {
        items.push(MenuEntry::entry_with_shortcut(
            "Move to Trash",
            "Delete",
            Message::TrashSelection,
        ));
        items.push(MenuEntry::entry_with_shortcut(
            "Delete Permanently",
            "Shift+Delete",
            Message::DeleteSelection,
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Move to Trash",
            "Delete",
        ));
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Delete Permanently",
            "Shift+Delete",
        ));
    }

    items.push(MenuEntry::separator());
    // With nothing selected, Properties describes the folder being viewed.
    items.push(MenuEntry::entry_with_shortcut(
        "Properties",
        "Alt+Enter",
        Message::ShowProperties(properties_targets(app)),
    ));
    items.push(MenuEntry::separator());

    if app.tab_count() > 1 {
        items.push(MenuEntry::entry_with_shortcut(
            "Close Tab",
            "Ctrl+W",
            Message::CloseCurrentTab,
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Close Tab", "Ctrl+W"));
    }
    items.push(MenuEntry::entry_with_shortcut(
        "Close Window",
        "Ctrl+Shift+W",
        Message::CloseWindow,
    ));

    items
}

fn edit_items(app: &super::App) -> Vec<MenuEntry> {
    let has_selection = !app.selection().is_empty();
    let has_clipboard = app.clipboard().is_some();
    let in_trash = app.in_trash_view();

    let mut items = Vec::new();

    if app.undo_depth() > 0 {
        items.push(MenuEntry::entry_with_shortcut("Undo", "Ctrl+Z", Message::Undo));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Undo", "Ctrl+Z"));
    }
    if app.redo_depth() > 0 {
        items.push(MenuEntry::entry_with_shortcut(
            "Redo",
            "Ctrl+Shift+Z",
            Message::Redo,
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Redo",
            "Ctrl+Shift+Z",
        ));
    }

    items.push(MenuEntry::separator());
    if has_selection {
        items.push(MenuEntry::entry_with_shortcut("Cut", "Ctrl+X", Message::CutSelection));
        items.push(MenuEntry::entry_with_shortcut(
            "Copy",
            "Ctrl+C",
            Message::CopySelection,
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Cut", "Ctrl+X"));
        items.push(MenuEntry::disabled_entry_with_shortcut("Copy", "Ctrl+C"));
    }
    if has_clipboard {
        items.push(MenuEntry::entry_with_shortcut("Paste", "Ctrl+V", Message::Paste));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Paste", "Ctrl+V"));
    }
    match single_selected_dir(app) {
        Some(path) => items.push(MenuEntry::entry(
            format!(
                "Paste Into “{}”",
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string())
            ),
            Message::PasteIntoFolder,
        )),
        None => items.push(MenuEntry::disabled_entry("Paste Into Folder")),
    }

    // Thunar keeps the delete actions in Edit as well as File.
    if has_selection {
        if in_trash {
            items.push(MenuEntry::entry_with_shortcut(
                "Delete Permanently",
                "Delete",
                Message::DeleteSelection,
            ));
        } else {
            items.push(MenuEntry::entry_with_shortcut(
                "Move to Trash",
                "Delete",
                Message::TrashSelection,
            ));
            items.push(MenuEntry::entry_with_shortcut(
                "Delete Permanently",
                "Shift+Delete",
                Message::DeleteSelection,
            ));
        }
    } else if in_trash {
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Delete Permanently",
            "Delete",
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Move to Trash",
            "Delete",
        ));
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Delete Permanently",
            "Shift+Delete",
        ));
    }

    items.push(MenuEntry::separator());
    items.push(MenuEntry::entry_with_shortcut(
        "Select All",
        "Ctrl+A",
        Message::SelectAll,
    ));
    items.push(MenuEntry::entry_with_shortcut(
        "Invert Selection",
        "Ctrl+I",
        Message::InvertSelection,
    ));
    items.push(MenuEntry::entry("Deselect All", Message::SelectNone));
    items.push(MenuEntry::entry_with_shortcut(
        "Select by Pattern…",
        "Ctrl+S",
        Message::PatternDialog,
    ));
    items.push(MenuEntry::separator());
    items.push(MenuEntry::entry("Preferences…", Message::PreferencesDialog));

    items
}

fn view_items(app: &super::App) -> Vec<MenuEntry> {
    let v = &app.config().prefs.view;

    vec![
        MenuEntry::entry_with_shortcut("Reload", "Ctrl+R", Message::Reload),
        MenuEntry::separator(),
        MenuEntry::check_entry(
            "Icons",
            "Ctrl+1",
            v.mode == ViewMode::Icons,
            Message::SetViewMode(ViewMode::Icons),
        ),
        MenuEntry::check_entry(
            "Detailed List",
            "Ctrl+2",
            v.mode == ViewMode::Detailed,
            Message::SetViewMode(ViewMode::Detailed),
        ),
        MenuEntry::separator(),
        MenuEntry::check_entry(
            "Sort by Name",
            "",
            v.sort_by == SortBy::Name,
            Message::SetSortBy(SortBy::Name),
        ),
        MenuEntry::check_entry(
            "Sort by Size",
            "",
            v.sort_by == SortBy::Size,
            Message::SetSortBy(SortBy::Size),
        ),
        MenuEntry::check_entry(
            "Sort by Type",
            "",
            v.sort_by == SortBy::Type,
            Message::SetSortBy(SortBy::Type),
        ),
        MenuEntry::check_entry(
            "Sort by Modified",
            "",
            v.sort_by == SortBy::Modified,
            Message::SetSortBy(SortBy::Modified),
        ),
        MenuEntry::separator(),
        MenuEntry::check_entry(
            if v.ascending {
                "Ascending"
            } else {
                "Descending"
            },
            "",
            true,
            Message::ToggleSortDirection,
        ),
        MenuEntry::check_entry(
            "Folders Before Files",
            "",
            v.folders_first,
            Message::ToggleFoldersFirst,
        ),
        MenuEntry::separator(),
        MenuEntry::check_entry(
            if app.show_hidden() {
                "Hide Hidden Files"
            } else {
                "Show Hidden Files"
            },
            "Ctrl+H",
            app.show_hidden(),
            Message::ToggleHiddenFiles,
        ),
        MenuEntry::separator(),
        MenuEntry::entry_with_shortcut("Zoom In", "Ctrl++", Message::ZoomIn),
        MenuEntry::entry_with_shortcut("Zoom Out", "Ctrl+-", Message::ZoomOut),
        MenuEntry::entry_with_shortcut("Normal Size", "Ctrl+0", Message::ZoomReset),
        MenuEntry::separator(),
        MenuEntry::check_entry(
            "Show Sidebar",
            "F9",
            v.sidebar_visible,
            Message::ToggleSidebar,
        ),
        MenuEntry::check_entry(
            "Show Status Bar",
            "",
            v.statusbar_visible,
            Message::ToggleStatusbar,
        ),
    ]
}

fn go_items(app: &super::App) -> Vec<MenuEntry> {
    let mut items = vec![MenuEntry::entry_with_shortcut(
        "Up",
        "Alt+Up",
        Message::GoUp,
    )];
    if app.can_go_back() {
        items.push(MenuEntry::entry_with_shortcut(
            "Back",
            "Alt+Left",
            Message::GoBack,
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Back", "Alt+Left"));
    }
    if app.can_go_forward() {
        items.push(MenuEntry::entry_with_shortcut(
            "Forward",
            "Alt+Right",
            Message::GoForward,
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Forward",
            "Alt+Right",
        ));
    }
    items.push(MenuEntry::entry_with_shortcut("Home", "Alt+Home", Message::GoHome));
    items.push(MenuEntry::separator());
    if app.tab_count() > 1 {
        items.push(MenuEntry::entry_with_shortcut(
            "Next Tab",
            "Ctrl+Tab",
            Message::NextTab,
        ));
        items.push(MenuEntry::entry_with_shortcut(
            "Previous Tab",
            "Ctrl+Shift+Tab",
            Message::PrevTab,
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Next Tab",
            "Ctrl+Tab",
        ));
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Previous Tab",
            "Ctrl+Shift+Tab",
        ));
    }
    items.push(MenuEntry::separator());
    items.push(MenuEntry::entry_with_shortcut(
        "Edit Path…",
        "Ctrl+L",
        Message::PathBarToggleEdit,
    ));
    items.push(MenuEntry::entry("Open Trash", Message::OpenTrash));
    items.push(MenuEntry::separator());

    for loc in crate::config::default_locations() {
        if let Some(p) = loc.path {
            items.push(MenuEntry::entry(loc.label, Message::MountSelected(p)));
        }
    }
    items
}

fn bookmark_items(app: &super::App) -> Vec<MenuEntry> {
    let mut items = vec![
        MenuEntry::entry_with_shortcut(
            "Add Current Directory",
            "Ctrl+D",
            Message::AddBookmarkFor(PathBuf::from(app.current_dir())),
        ),
        MenuEntry::entry("Edit Bookmarks…", Message::EditBookmarksDialog),
        MenuEntry::separator(),
    ];
    if app.bookmarks().is_empty() {
        items.push(MenuEntry::disabled_entry("(no bookmarks)"));
    } else {
        for entry in app.bookmarks() {
            let label = entry
                .label
                .clone()
                .or_else(|| {
                    entry
                        .path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| entry.path.display().to_string());
            items.push(MenuEntry::entry(
                label,
                Message::BookmarkSelected(entry.path.clone()),
            ));
        }
    }
    items
}

/// Paths the Properties entry should describe: the selection, or the
/// current directory when nothing is selected.
fn properties_targets(app: &super::App) -> Vec<PathBuf> {
    let paths = app.selected_paths();
    if paths.is_empty() {
        vec![PathBuf::from(app.current_dir())]
    } else {
        paths
    }
}

/// The single selected entry if it is a directory (for Paste Into Folder
/// and Open in New Tab).
fn single_selected_dir(app: &super::App) -> Option<PathBuf> {
    let paths = app.selected_paths();
    if paths.len() == 1 && paths[0].is_dir() {
        paths.into_iter().next()
    } else {
        None
    }
}
