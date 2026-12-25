//! Right-click menus — for a file row, for empty space, and for a tab.
//!
//! Like the menubar's menus these are not pop-ups. The entries go on the
//! ticker line beneath the menubar (`ui::menu`), led by the name of what
//! was right-clicked — the same way Scitano shows its editor context menu.
//! This module decides the entries; `App.context_menu` says which target
//! they are for.
//!
//! ## Entry sets
//!
//! Mirrors Thunar / PCManFM right-click menus, type-aware:
//!
//!   * **Folders**: Open, Open in New Tab, Open in Terminal, the
//!     clipboard entries, Copy Path, Rename, the delete entries, Properties
//!   * **AppDirs**: Launch, Enter Directory, then the same as folders
//!   * **Files**: Open, Open With…, then the same minus the folder-only ones
//!   * **Symlinks**: Follow Link, then the same
//!   * **Inside the trash**: Restore (with the item's original location),
//!     Copy Path, Delete Permanently
//!   * **Empty space**: New Folder / New File / From Template, Paste, the
//!     selection entries, Open Terminal Here, the sort and hidden-file
//!     toggles, Properties
//!   * **A tab**: Close Tab, Close Other Tabs, Duplicate Tab

use super::menu::MenuEntry;
use super::{ContextMenu, Message};
use crate::config::prefs::SortBy;
use crate::vfs::{EntryKind, FileEntry};
use std::path::PathBuf;

/// The entries of the open right-click menu; `None` when none is open.
pub fn open_items(app: &super::App) -> Option<Vec<MenuEntry>> {
    match app.context_menu()? {
        ContextMenu::Row(idx) => {
            let entry = app.entries().get(idx)?;
            Some(row_items(app, entry, idx))
        }
        ContextMenu::Background => Some(background_items(app)),
        ContextMenu::Tab(idx) => Some(tab_items(app, idx)),
    }
}

/// Short name of what the open right-click menu refers to, shown at the
/// start of the line.
pub fn lead(app: &super::App) -> Option<String> {
    let name_of = |p: &std::path::Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.display().to_string())
    };
    Some(match app.context_menu()? {
        ContextMenu::Row(idx) => app
            .entries()
            .get(idx)
            .map(|e| e.name.clone())
            .unwrap_or_default(),
        ContextMenu::Background => name_of(app.current_dir()),
        ContextMenu::Tab(idx) => app
            .tabs()
            .get(idx)
            .map(|t| name_of(&t.dir))
            .unwrap_or_default(),
    })
}

fn row_items(app: &super::App, entry: &FileEntry, idx: usize) -> Vec<MenuEntry> {
    let multi = app.selected_paths().len() > 1;
    let in_trash = app.in_trash_view();
    let selected_paths = app.selected_paths();

    let mut items = Vec::new();

    if in_trash {
        items.push(MenuEntry::entry_with_shortcut(
            if multi { "Restore Selected" } else { "Restore" },
            "",
            Message::RestoreSelection,
        ));
        // Where it came from, read from its restore record.
        if let Some(orig) = crate::ops::trash_original_of(&entry.path) {
            items.push(MenuEntry::disabled_entry(format!(
                "was: {}",
                truncate(&orig.display().to_string(), 40)
            )));
        }
    } else {
        match &entry.kind {
            EntryKind::Directory => {
                items.push(MenuEntry::entry_with_shortcut(
                    "Open",
                    "Enter",
                    Message::EntryActivated(idx, false),
                ));
                items.push(MenuEntry::entry(
                    "Open in New Tab",
                    Message::OpenInNewTab(entry.path.clone()),
                ));
                items.push(MenuEntry::entry(
                    "Open in Terminal",
                    Message::OpenTerminalIn(entry.path.clone()),
                ));
            }
            EntryKind::AppDir { .. } => {
                items.push(MenuEntry::entry_with_shortcut(
                    "Launch",
                    "Enter",
                    Message::EntryActivated(idx, false),
                ));
                items.push(MenuEntry::entry_with_shortcut(
                    "Enter Directory",
                    "Shift+Enter",
                    Message::EntryActivated(idx, true),
                ));
            }
            EntryKind::File => {
                let mime_label = entry.mime_type.as_deref().unwrap_or("unknown type");
                items.push(MenuEntry::entry_with_shortcut(
                    format!("Open ({})", truncate(mime_label, 24)),
                    "Enter",
                    Message::EntryActivated(idx, false),
                ));
                items.push(MenuEntry::entry("Open With…", Message::OpenWithDialog));
            }
            EntryKind::Symlink { .. } => {
                items.push(MenuEntry::entry_with_shortcut(
                    "Follow Link",
                    "Enter",
                    Message::EntryActivated(idx, false),
                ));
            }
        }
    }

    items.push(MenuEntry::separator());
    // The clipboard entries act on the whole selection.
    if app.clipboard().is_some() {
        items.push(MenuEntry::entry_with_shortcut("Paste", "Ctrl+V", Message::Paste));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Paste", "Ctrl+V"));
    }
    items.push(MenuEntry::entry_with_shortcut("Cut", "Ctrl+X", Message::CutSelection));
    items.push(MenuEntry::entry_with_shortcut(
        "Copy",
        "Ctrl+C",
        Message::CopySelection,
    ));
    if !multi && !in_trash && entry.path.is_dir() {
        items.push(MenuEntry::entry("Paste Into Folder", Message::PasteIntoFolder));
    }

    items.push(MenuEntry::separator());
    if multi {
        items.push(MenuEntry::entry(
            format!("Copy Paths ({})", selected_paths.len()),
            Message::CopyPaths(selected_paths.clone()),
        ));
    } else {
        items.push(MenuEntry::entry(
            "Copy Path",
            Message::CopyPaths(vec![entry.path.clone()]),
        ));
    }

    if !in_trash {
        if multi {
            items.push(MenuEntry::disabled_entry_with_shortcut(
                "Rename (single item only)",
                "F2",
            ));
        } else {
            items.push(MenuEntry::entry_with_shortcut(
                "Rename",
                "F2",
                Message::RenameSelection,
            ));
        }
        items.push(MenuEntry::entry_with_shortcut(
            "Move to Trash",
            "Delete",
            Message::TrashSelection,
        ));
    }
    items.push(MenuEntry::entry_with_shortcut(
        "Delete Permanently",
        "Shift+Delete",
        Message::DeleteSelection,
    ));

    items.push(MenuEntry::separator());
    items.push(MenuEntry::entry_with_shortcut(
        "Properties",
        "Alt+Enter",
        Message::ShowProperties(selected_paths),
    ));

    items
}

fn background_items(app: &super::App) -> Vec<MenuEntry> {
    let v = &app.config().prefs.view;
    let in_trash = app.in_trash_view();

    let mut items = Vec::new();

    if in_trash {
        let n = app.trash_count();
        items.push(MenuEntry::entry(
            if n == 1 {
                "Empty Trash (1 item)".to_string()
            } else {
                format!("Empty Trash ({n} items)")
            },
            Message::EmptyTrash,
        ));
        items.push(MenuEntry::separator());
    } else {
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
        items.push(MenuEntry::separator());
    }

    if app.clipboard().is_some() {
        items.push(MenuEntry::entry_with_shortcut("Paste", "Ctrl+V", Message::Paste));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut("Paste", "Ctrl+V"));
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
    items.push(MenuEntry::separator());
    items.push(MenuEntry::entry(
        "Open Terminal Here",
        Message::OpenTerminalHere,
    ));
    items.push(MenuEntry::separator());

    // The sort options, as the View menu has them.
    items.push(MenuEntry::check_entry(
        "Sort by Name",
        "",
        v.sort_by == SortBy::Name,
        Message::SetSortBy(SortBy::Name),
    ));
    items.push(MenuEntry::check_entry(
        "Sort by Size",
        "",
        v.sort_by == SortBy::Size,
        Message::SetSortBy(SortBy::Size),
    ));
    items.push(MenuEntry::check_entry(
        "Sort by Type",
        "",
        v.sort_by == SortBy::Type,
        Message::SetSortBy(SortBy::Type),
    ));
    items.push(MenuEntry::check_entry(
        "Sort by Modified",
        "",
        v.sort_by == SortBy::Modified,
        Message::SetSortBy(SortBy::Modified),
    ));
    items.push(MenuEntry::check_entry(
        if v.ascending {
            "Ascending"
        } else {
            "Descending"
        },
        "",
        true,
        Message::ToggleSortDirection,
    ));
    items.push(MenuEntry::check_entry(
        "Folders Before Files",
        "",
        v.folders_first,
        Message::ToggleFoldersFirst,
    ));
    items.push(MenuEntry::check_entry(
        if app.show_hidden() {
            "Hide Hidden Files"
        } else {
            "Show Hidden Files"
        },
        "Ctrl+H",
        app.show_hidden(),
        Message::ToggleHiddenFiles,
    ));
    items.push(MenuEntry::separator());
    items.push(MenuEntry::entry_with_shortcut(
        "Properties",
        "Alt+Enter",
        Message::ShowProperties(vec![PathBuf::from(app.current_dir())]),
    ));

    items
}

fn tab_items(app: &super::App, idx: usize) -> Vec<MenuEntry> {
    let mut items = Vec::new();
    if app.tab_count() > 1 {
        items.push(MenuEntry::entry_with_shortcut(
            "Close Tab",
            "Ctrl+W",
            Message::TabClosed(idx),
        ));
        items.push(MenuEntry::entry(
            "Close Other Tabs",
            Message::CloseOtherTabs(idx),
        ));
    } else {
        items.push(MenuEntry::disabled_entry_with_shortcut(
            "Close Tab",
            "Ctrl+W",
        ));
        items.push(MenuEntry::disabled_entry("Close Other Tabs"));
    }
    items.push(MenuEntry::entry("Duplicate Tab", Message::DuplicateTab(idx)));
    items
}

/// Shorten long strings for a one-line menu.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}
