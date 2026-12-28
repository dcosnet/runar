//! iced UI shell — layout, state, update loop.
//!
//! Layout (top to bottom):
//!
//! ```text
//! │ File  Edit  View  Go  Bookmarks  Help                       ← menubar
//! │ Open  F2 Rename  Delete Trash  …      (while a menu is open) ← menu line
//! │ [runar] [src] [docs] [+]                                   ← tabs
//! │ [←][→][↑][⟳][>_] [/ home user documents]            [✎]    ← pathbar
//! ├─────────────┬───────────────────────────────────────────────┤
//! │ DEVICES     │                                               │
//! │ LOCATIONS   │   files: detailed list, or icon view          │
//! │ BOOKMARKS   │                                               │
//! ├─────────────┴───────────────────────────────────────────────┤
//! │ Copying 3 items  [====    ] 45%  a.txt            Cancel     │ ← jobs
//! │ 12 items • /home/user                                       │ ← status bar
//! ```
//!
//! The menu line and the jobs strip are rows of their own and only exist
//! while something is open or running.
//!
//! All listing happens off the UI thread via iced subscriptions, and file
//! operations run as jobs (`ui::jobs`) on the tokio runtime, so `update`
//! only ever moves in-memory state.

mod menu;
mod pathbar;
mod sidebar;
mod grid;
mod menubar;
mod context_menu;
mod tabs;
mod jobs;
mod about;
mod dialog;

use crate::config::prefs::{SortBy, ViewMode};
use crate::config::Config;
use crate::mounts::{poll_mounts, MountInfo};
use crate::ops::{self, FileOp, JobHandle, OpOutcome, OpResult};
use crate::vfs::{
    watch_directory, scan_directory, EntryKind, FileEntry, ScanEvent, WatchEvent,
};
use iced::widget::{button, column, container, row, text, text_input};
use iced::{
    stream, Alignment, Color, Element, Font, Length, Subscription, Task, Theme, time,
};
use iced::futures::SinkExt; // for `tx.send(...).await` on futures::mpsc::Sender
use jobs::{Job, JobEnd};
use menu::MenuEntry;
use std::future::Future;
use std::pin::Pin;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use dialog::{ConfirmKind, Dialog, PropSingle};
pub use menubar::MenuKind;

/// What the open right-click menu refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenu {
    /// A row of the file list.
    Row(usize),
    /// Empty space in the file list: the menu is for the folder itself.
    Background,
    /// A tab in the tab bar.
    Tab(usize),
}

// ---------- Messages --------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Message {
    /// Streamed from `scan_directory`, tagged with the `scan_id` it
    /// belongs to so events from a superseded scan can be dropped.
    ScanEvent(u64, ScanEvent),
    /// Streamed from `watch_directory`, tagged with its `scan_id`.
    WatchEvent(u64, WatchEvent),
    /// A single entry has been (re)stat'd off the UI thread — upsert it
    /// into the listing (replace in place if the path is already listed,
    /// otherwise insert and re-sort). Emitted for inotify
    /// Created/Modified/Renamed events so the grid stays live without
    /// rescanning the whole directory.
    UpsertEntry(FileEntry),
    /// A re-stat found the path gone (moved out of the folder, or deleted
    /// between the event and the stat): drop its row if it is listed.
    EntryGone(PathBuf),
    /// Periodic mount poll tick.
    PollMounts,
    /// Result of a background count of the trash directory.
    TrashCount(usize),
    #[allow(dead_code)]
    MountsUpdated(Vec<MountInfo>),

    /// Raw key-press event from iced's global keyboard subscription.
    KeyPressed(iced::keyboard::Key, iced::keyboard::Modifiers),
    /// Keyboard modifier state changed (tracked so mouse clicks can be
    /// Ctrl/Shift-modified — iced 0.13's `mouse_area` doesn't report
    /// modifiers with its presses).
    ModsChanged(iced::keyboard::Modifiers),
    /// Window resized (icon-view column count; keeping menus on screen).
    WindowResized(iced::Size),

    // Pathbar
    PathBarToggleEdit,
    PathBarEdit(String),
    PathBarSubmit,
    PathBarSegment(PathBuf),
    GoUp,

    // Navigation history
    GoBack,
    GoForward,
    GoHome,

    // Sidebar
    MountSelected(PathBuf),
    BookmarkSelected(PathBuf),
    AddBookmarkFor(PathBuf),
    #[allow(dead_code)]
    RemoveBookmark(PathBuf),
    BookmarkMove(usize, i32),
    BookmarkRemove(usize),
    BookmarkRenameDialog(usize),
    /// Go → Open Trash / sidebar Trash row (navigates the trash dir).
    OpenTrash,

    // Tabs
    TabSelected(usize),
    /// A new tab on the home folder (Ctrl+T, the `+` button).
    NewTab,
    /// Close the tab at this index (middle-click, or its right-click menu).
    TabClosed(usize),
    /// Ctrl+W: close the active tab — or the window, if it is the last one.
    CloseCurrentTab,
    CloseOtherTabs(usize),
    /// Open the same folder in a second tab beside the first.
    DuplicateTab(usize),
    NextTab,
    PrevTab,
    /// Right-click on a tab: its menu goes on the menu line.
    TabMenu(usize),
    /// Open this folder in a new tab beside the current one and switch to it.
    OpenInNewTab(PathBuf),

    // Grid
    /// A grid row was clicked. Modifier semantics (Ctrl toggles, Shift
    /// extends) come from `App.current_mods`, captured at press time.
    EntryClicked(usize),
    EntryActivated(usize, bool), // index, shift_modifier
    Reload,
    BackgroundRightClicked,
    /// Left click on empty pane space (not on a row).
    BackgroundClicked,

    // Selection
    SelectAll,
    InvertSelection,
    SelectNone,
    /// Edit → Select by Pattern… (opens the dialog).
    PatternDialog,
    /// Edit → Preferences… (opens the dialog).
    PreferencesDialog,
    /// Bookmarks → Edit Bookmarks… (opens the dialog).
    EditBookmarksDialog,
    /// Help → Keyboard Shortcuts (opens the dialog).
    ShortcutsDialog,

    // Clipboard (cut/copy/paste)
    CutSelection,
    CopySelection,
    Paste,
    PasteIntoFolder,

    // File operations
    /// An instant operation (create, rename, change permissions) finished.
    OpFinished(Result<OpOutcome, String>),
    /// A job finished: an ordinary operation, or the inverse of an
    /// undo-stack or redo-stack entry.
    JobFinished {
        job: u64,
        kind: Finished,
        result: Result<OpOutcome, String>,
    },
    /// Periodic reading of every job's progress.
    JobTick,
    JobCancel(u64),
    JobDismiss(u64),
    Undo,
    Redo,
    TrashSelection,
    DeleteSelection,
    ConfirmTrash(Vec<PathBuf>),
    ConfirmDelete(Vec<PathBuf>),
    EmptyTrash,
    ConfirmEmptyTrash,
    RestoreSelection,

    // Create / rename
    NewFolder,
    NewFile,
    NewFromTemplate,
    InstantiateTemplate(PathBuf),
    RenameSelection,
    ApplyRename(String),

    // Properties
    ShowProperties(Vec<PathBuf>),
    PropsStats(PathBuf, u64, usize),
    PermToggle(u32),
    PermReset,
    PermApply,
    PermApplied(Result<(), String>),

    // Open With
    OpenWithDialog,
    ApplyOpenWith,

    // External actions
    OpenTerminalHere,
    /// Open a terminal with `dir` as CWD (context menu on a folder).
    OpenTerminalIn(PathBuf),
    /// Copy the given paths to the system clipboard as text.
    CopyPaths(Vec<PathBuf>),
    OpenDocs,
    NewWindow,
    CloseWindow,

    // View settings
    SetViewMode(ViewMode),
    SetSortBy(SortBy),
    ToggleSortDirection,
    ToggleFoldersFirst,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleSidebar,
    ToggleStatusbar,
    ToggleConfirmDelete,

    // Launch feedback
    LaunchDone(LaunchOutcome),

    // Config
    ConfigSaved(Result<(), String>),

    // Menubar + context menu
    MenuToggled(MenuKind),
    /// A dropdown/context-menu entry was chosen. Routed through one
    /// variant so choosing any entry always closes the menu it was in.
    MenuItemChosen(Box<Message>),
    CloseMenus,
    EntryRightClicked(usize),

    // Dialog plumbing
    DialogInput(String),
    DialogInput2(String),
    DialogCheck(bool),
    DialogSubmitted,
    CloseDialog,

    /// Show the About dialog.
    ShowAbout,
    CloseAbout,
    /// Toggle whether hidden (dotfile) entries are shown in the grid.
    ToggleHiddenFiles,
    /// No-op. Used by disabled menu entries and separators so they don't
    /// need an `Option<Message>` field.
    Noop,

    // Drag-and-drop (grid → sidebar bookmarks)
    GlobalMousePressed(iced::Point),
    /// The right button was pressed anywhere in the window.
    GlobalRightPressed,
    GlobalMouseReleased,
    GridRowMouseMoved(iced::Point),
    DragEnteredBookmark(usize),
    DragEnteredBookmarkAppendZone,
    /// Cursor left the bookmark row at the given index. Carries the index
    /// so update() only clears the hover state if the cursor is still
    /// hovering THAT row — mouse_area's on_exit of the previous widget can
    /// arrive after on_enter of the next one, and an unconditional clear
    /// would erase the newly-entered row's hover highlight.
    DragExitedBookmark(usize),
    /// Cursor left the append zone below the last bookmark. Clears the
    /// hover state only if it still points at the append slot.
    DragExitedBookmarkAppendZone,
}

/// Cloneable wrapper around `launch::LaunchResult` so it can travel
/// through iced's Message channel (which requires Clone).
#[derive(Debug, Clone)]
pub enum LaunchOutcome {
    Spawned(String),
    NoHandler,
    Failed(String),
}

impl From<crate::launch::LaunchResult> for LaunchOutcome {
    fn from(r: crate::launch::LaunchResult) -> Self {
        use crate::launch::LaunchResult;
        match r {
            LaunchResult::Spawned(s) => LaunchOutcome::Spawned(s),
            LaunchResult::NoHandler => LaunchOutcome::NoHandler,
            LaunchResult::Failed(s) => LaunchOutcome::Failed(s),
        }
    }
}

/// What a finished job was, so its result goes to the right place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finished {
    Op,
    Undo,
    Redo,
}

// ---------- State -----------------------------------------------------------

/// One tab: a folder, with the navigation history and selection that go
/// with it. The active tab's folder, history, and selection are not held
/// here — they are what `App` is showing (its `current_dir`, history
/// stacks, and selection). They are folded back into the `Tab` when
/// another tab takes over.
#[derive(Debug, Clone)]
pub struct Tab {
    pub dir: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    /// The selected rows when this tab was last active, by path.
    selected: Vec<PathBuf>,
    /// The keyboard cursor's row when this tab was last active.
    cursor: Option<PathBuf>,
}

impl Tab {
    fn at(dir: PathBuf) -> Self {
        Self {
            dir,
            back: Vec::new(),
            forward: Vec::new(),
            selected: Vec::new(),
            cursor: None,
        }
    }
}

/// A tab's folder as it is named on its tab: the folder's own name, or
/// `/` for the root.
fn folder_label(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string())
}


pub struct App {
    /// Currently-displayed directory. Changing this triggers a rescan
    /// (the scan subscription's ID incorporates the dir + a counter).
    current_dir: PathBuf,

    /// Monotonic counter bumped on every navigation, so the subscription
    /// is recreated even when returning to a dir visited before.
    scan_id: u64,

    /// Entries currently shown. Replaced wholesale on each scan.
    entries: Vec<FileEntry>,

    /// Indices into `entries` of the highlighted rows (multi-select).
    selected: BTreeSet<usize>,

    /// Keyboard focus row (arrow keys move this; Enter activates it).
    cursor: Option<usize>,

    /// Anchor for Shift+Click / Shift+Arrow range selection.
    anchor: Option<usize>,

    /// Paths to re-select after a rescan (selection survives sorting and
    /// watcher-triggered rescans).
    pending_reselect: Vec<PathBuf>,
    /// The row to put the keyboard cursor on after a rescan (when a tab
    /// is switched back to).
    pending_cursor: Option<PathBuf>,

    /// Pathbar UI mode: breadcrumb trail vs. raw text input.
    pathbar_editing: bool,
    pathbar_input: String,

    /// Navigation history for Back/Forward.
    back_stack: Vec<PathBuf>,
    forward_stack: Vec<PathBuf>,

    /// True while the current directory is the trash. Computed once per
    /// navigation (the resolved-path compare isn't free).
    in_trash: bool,

    /// Item count of the trash, refreshed in the background (sidebar
    /// badge and the Empty Trash confirmation).
    trash_count: usize,

    /// Mounts polled from `/proc/mounts`.
    mounts: Vec<MountInfo>,

    /// User config (bookmarks + actions + prefs).
    config: Config,

    /// Internal clipboard for cut/copy/paste: paths + cut flag.
    clip: Option<(Vec<PathBuf>, bool)>,

    /// Paths currently on the clipboard from a Cut — drawn dimmed until
    /// they are pasted or the clipboard changes.
    cut_set: BTreeSet<PathBuf>,

    /// Undo/redo stacks of invertible file operations.
    undo_stack: Vec<FileOp>,
    redo_stack: Vec<FileOp>,
    /// The operation whose inverse is running right now, kept so it can
    /// go back on its stack if the inverse fails.
    undo_in_flight: Option<FileOp>,
    redo_in_flight: Option<FileOp>,

    /// Status line shown in the bottom bar.
    status: String,

    /// Whether a scan is currently in flight (for the reload spinner).
    scanning: bool,

    /// Last grid row clicked + when, for double-click detection.
    last_click: Option<(usize, std::time::Instant)>,

    /// Live keyboard modifier state (for modifier-aware mouse clicks).
    current_mods: iced::keyboard::Modifiers,

    /// Last known window size in logical units (icon-view column count,
    /// and how much room the menu line has).
    window_size: iced::Size,

    tabs: Vec<Tab>,
    active_tab: usize,

    /// File operations running or just finished.
    jobs: Vec<Job>,
    next_job_id: u64,

    /// Index of the entry the keyboard has highlighted on the open menu
    /// line; `None` until an arrow key is pressed.
    menu_highlight: Option<usize>,
    /// Counts right-button presses, so the click that opened a right-click
    /// menu is not taken for a click outside it (that click's message
    /// arrives just after the widget's own).
    right_presses: u64,
    context_opened_on: Option<u64>,

    // --- Drag-and-drop state ---
    /// The entry path being dragged from the grid, once the drag threshold
    /// (5px movement while button held) is exceeded. None when not dragging.
    drag_source: Option<PathBuf>,
    /// The grid row index that was pressed, recorded on `on_press` so we
    /// know which entry's path to drag. Cleared on release.
    drag_candidate_idx: Option<usize>,
    /// The global cursor position when the button was pressed, for
    /// threshold computation. Set by the global mouse subscription.
    drag_press_pos: Option<iced::Point>,
    /// Which bookmark index the cursor is currently hovering over during
    /// a drag. None = not over any bookmark (or not dragging). Some(len)
    /// = over the append zone below the last bookmark.
    drag_hover_bookmark: Option<usize>,

    /// Which top-level menu (File/Edit/View/Go/Bookmarks/Help) is
    /// currently open, if any.
    open_menu: Option<MenuKind>,

    /// Right-click menu target, if any.
    context_menu: Option<ContextMenu>,

    /// The open modal dialog, if any.
    dialog: Option<Dialog>,

    /// Primary dialog text input (rename / new item / pattern / label).
    dialog_input: String,

    /// Secondary dialog text input (Open With command, terminal pref).
    dialog_input2: String,

    /// Dialog checkbox state ("remember for this file type").
    dialog_check: bool,

    /// Validation message shown inside the open dialog, if any.
    dialog_error: Option<String>,

    /// True when the About dialog is open.
    show_about: bool,
}

/// Window for double-click detection. 350ms matches GTK/Qt defaults.
const DOUBLE_CLICK_MS: u64 = 350;

/// Back/forward history cap. Deep histories just waste memory; Thunar
/// behaves similarly (bounded tab history).
const HISTORY_CAP: usize = 256;

impl App {
    /// Construct with an initial directory. Called once by `run_with`.
    pub fn new(initial_dir: PathBuf) -> Self {
        let config = Config::load();
        let mounts = poll_mounts();
        let in_trash = ops::is_trash_dir(&initial_dir);
        let tabs = vec![Tab::at(initial_dir.clone())];
        Self {
            current_dir: initial_dir,
            scan_id: 0,
            entries: Vec::new(),
            selected: BTreeSet::new(),
            cursor: None,
            anchor: None,
            pending_reselect: Vec::new(),
            pending_cursor: None,
            pathbar_editing: false,
            pathbar_input: String::new(),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            in_trash,
            trash_count: 0,
            mounts,
            config,
            clip: None,
            cut_set: BTreeSet::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            undo_in_flight: None,
            redo_in_flight: None,
            status: String::new(),
            scanning: false,
            last_click: None,
            current_mods: iced::keyboard::Modifiers::default(),
            window_size: iced::Size::new(1024.0, 768.0),
            tabs,
            active_tab: 0,
            jobs: Vec::new(),
            next_job_id: 0,
            menu_highlight: None,
            right_presses: 0,
            context_opened_on: None,
            drag_source: None,
            drag_candidate_idx: None,
            drag_press_pos: None,
            drag_hover_bookmark: None,
            open_menu: None,
            context_menu: None,
            dialog: None,
            dialog_input: String::new(),
            dialog_input2: String::new(),
            dialog_check: false,
            dialog_error: None,
            show_about: false,
        }
    }

    /// Navigate to `dir`, recording history. See `navigate_internal`.
    fn navigate(&mut self, dir: PathBuf) {
        self.navigate_internal(dir, true);
    }

    /// Navigate to `dir`. Bumps scan_id so the subscription restarts,
    /// clears the entry list immediately (so the UI feels responsive
    /// rather than showing stale entries from the old dir).
    ///
    /// If `dir` is relative, it's resolved against `current_dir` first —
    /// this is defensive (the breadcrumb builder now produces absolute
    /// paths, but a relative path typed into the pathbar edit field would
    /// otherwise be interpreted against the process CWD, which is rarely
    /// what the user means). Symlinks are deliberately left unresolved,
    /// because the user may have intentionally
    /// navigated to a symlinked path.
    ///
    /// `record` controls history: true pushes the old dir onto the back
    /// stack and clears the forward stack; false (Back/Forward) manages
    /// the stacks itself.
    fn navigate_internal(&mut self, dir: PathBuf, record: bool) {
        let dir = if dir.is_absolute() {
            dir
        } else {
            let mut resolved = self.current_dir.clone();
            resolved.push(dir);
            resolved
        };
        if record {
            if dir != self.current_dir {
                self.back_stack.push(self.current_dir.clone());
                if self.back_stack.len() > HISTORY_CAP {
                    self.back_stack.remove(0);
                }
            }
            self.forward_stack.clear();
        }
        // Nothing of the old folder's selection carries over.
        self.pending_reselect.clear();
        self.pending_cursor = None;
        let back = std::mem::take(&mut self.back_stack);
        let forward = std::mem::take(&mut self.forward_stack);
        self.load(&dir, back, forward);
    }

    /// Show `dir` and rescan it, with the given Back/Forward history.
    /// Whatever `pending_reselect` and `pending_cursor` hold is restored
    /// once the listing has arrived.
    fn load(&mut self, dir: &Path, back: Vec<PathBuf>, forward: Vec<PathBuf>) {
        self.current_dir = dir.to_path_buf();
        self.back_stack = back;
        self.forward_stack = forward;
        self.in_trash = ops::is_trash_dir(dir);
        self.scan_id = self.scan_id.wrapping_add(1);
        self.entries.clear();
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
        self.scanning = true;
        self.last_click = None;
        self.close_menus();
        self.status = format!("scanning {}...", dir.display());
    }

    // --- tabs ---

    /// Fold the active tab's live state (folder, history, selection) back
    /// into its `Tab`.
    fn stash_active_tab(&mut self) {
        let selected = self.selected_paths();
        let cursor = self
            .cursor
            .and_then(|c| self.entries.get(c).map(|e| e.path.clone()));
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        tab.dir = self.current_dir.clone();
        tab.back = std::mem::take(&mut self.back_stack);
        tab.forward = std::mem::take(&mut self.forward_stack);
        tab.selected = selected;
        tab.cursor = cursor;
    }

    /// Make tab `index` the active one. `stash` is false when the tab
    /// that was active no longer exists (it has just been closed).
    fn activate_tab(&mut self, index: usize, stash: bool) {
        if stash {
            self.stash_active_tab();
        }
        self.active_tab = index.min(self.tabs.len().saturating_sub(1));
        let Some(tab) = self.tabs.get(self.active_tab).cloned() else {
            return;
        };
        self.pending_reselect = tab.selected;
        self.pending_cursor = tab.cursor;
        self.load(&tab.dir, tab.back, tab.forward);
    }

    /// Open `dir` in a new tab right after tab `after`, and switch to it.
    fn open_tab(&mut self, dir: PathBuf, after: usize) {
        self.stash_active_tab();
        let at = (after + 1).min(self.tabs.len());
        self.tabs.insert(at, Tab::at(dir.clone()));
        self.active_tab = at;
        self.pending_reselect.clear();
        self.pending_cursor = None;
        self.load(&dir, Vec::new(), Vec::new());
    }

    /// Close tab `index`. Returns false when that was the last tab, in
    /// which case the caller closes the window.
    fn close_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return true;
        }
        let was_active = index == self.active_tab;
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            return false;
        }
        if was_active {
            // The tab to its right takes its place (or the left one, at
            // the end of the row).
            self.activate_tab(index, false);
        } else if index < self.active_tab {
            self.active_tab -= 1;
        }
        true
    }

    /// Soft refresh: rescan the current dir, preserving the selection
    /// (paths are matched up again once the scan finishes).
    fn refresh(&mut self) {
        self.pending_reselect = self.selected_paths();
        self.scan_id = self.scan_id.wrapping_add(1);
        self.entries.clear();
        self.selected.clear();
        self.scanning = true;
    }

    /// Sort `entries` per the view prefs, remapping selection/cursor
    /// indices by path so the highlight follows the rows.
    fn apply_sort(&mut self) {
        let by = self.config.prefs.view.sort_by;
        let asc = self.config.prefs.view.ascending;
        let folders_first = self.config.prefs.view.folders_first;

        let selected_paths = self.selected_paths();
        let cursor_path = self
            .cursor
            .and_then(|i| self.entries.get(i).map(|e| e.path.clone()));

        let name_of = |e: &FileEntry| e.name.to_lowercase();
        self.entries.sort_by(|a, b| {
            // "Folders first" is a grouping rule, not part of the sort
            // key: reversing the order must not put files above folders.
            let grouping = if folders_first {
                is_folder_kind(&b.kind).cmp(&is_folder_kind(&a.kind))
            } else {
                std::cmp::Ordering::Equal
            };
            let key = match by {
                SortBy::Name => name_of(a).cmp(&name_of(b)),
                SortBy::Size => a.size.cmp(&b.size),
                SortBy::Modified => a.modified.cmp(&b.modified),
                SortBy::Type => a
                    .mime_type
                    .cmp(&b.mime_type)
                    .then_with(|| name_of(a).cmp(&name_of(b))),
            }
            .then_with(|| name_of(a).cmp(&name_of(b)));
            grouping.then(if asc { key } else { key.reverse() })
        });

        self.selected = indices_of_paths(&self.entries, &selected_paths);
        self.cursor = cursor_path.and_then(|p| {
            self.entries.iter().position(|e| e.path == p)
        });
        self.anchor = self.cursor;
    }

    /// Select the rows visible between `anchor` and `target`, inclusive.
    /// Works on the visible list, not raw indices: a hidden entry sitting
    /// between the two must not be swept into the selection.
    fn select_range(&mut self, anchor: usize, target: usize) {
        let visible = self.visible_indices();
        let position = |index| visible.iter().position(|v| *v == index);
        if let (Some(a), Some(t)) = (position(anchor), position(target)) {
            let (lo, hi) = if a <= t { (a, t) } else { (t, a) };
            self.selected.extend(visible[lo..=hi].iter().copied());
        }
    }

    /// Re-apply `pending_reselect` against the freshly-scanned entries.
    fn consume_pending_reselect(&mut self) {
        if self.pending_reselect.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.pending_reselect);
        let cursor_path = self.pending_cursor.take();
        self.selected = indices_of_paths(&self.entries, &paths);
        // The keyboard cursor returns to its own row when a tab is
        // switched back to; after a plain rescan it is the first selected row.
        self.cursor = cursor_path
            .and_then(|p| self.entries.iter().position(|e| e.path == p))
            .or_else(|| self.selected.iter().next().copied());
        self.anchor = self.cursor;
    }

    // --- accessors used by subviews ---

    /// Borrowed view of entries (for grid and main.rs sentinel resolution).
    pub fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    /// Borrowed view of the current dir.
    pub fn current_dir(&self) -> &Path {
        &self.current_dir
    }

    /// Borrowed view of mounts.
    pub fn mounts(&self) -> &[MountInfo] {
        &self.mounts
    }

    /// Borrowed view of bookmarks.
    pub fn bookmarks(&self) -> &[crate::config::bookmarks::BookmarkEntry] {
        self.config.bookmarks.entries()
    }

    /// Borrowed view of the config (prefs, actions).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// True if a scan is in flight.
    pub fn scanning(&self) -> bool {
        self.scanning
    }

    /// Current status string.
    pub fn status(&self) -> &str {
        &self.status
    }

    /// True if pathbar is in edit mode.
    pub fn pathbar_editing(&self) -> bool {
        self.pathbar_editing
    }

    /// Current pathbar input text.
    pub fn pathbar_input(&self) -> &str {
        &self.pathbar_input
    }

    /// The keyboard-cursor row (activated by Enter, targeted by menus).
    pub fn selected(&self) -> Option<usize> {
        self.cursor
    }

    /// The full multi-selection set.
    pub fn selection(&self) -> &BTreeSet<usize> {
        &self.selected
    }

    /// Paths of all selected entries, in row order.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected
            .iter()
            .filter_map(|i| self.entries.get(*i).map(|e| e.path.clone()))
            .collect()
    }

    /// Indices of entries visible under the current hidden-files setting.
    pub fn visible_indices(&self) -> Vec<usize> {
        let show_hidden = self.config.prefs.view.show_hidden;
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| show_hidden || !e.hidden)
            .map(|(i, _)| i)
            .collect()
    }

    /// True when the current directory is the trash.
    pub fn in_trash_view(&self) -> bool {
        self.in_trash
    }

    /// Cached item count of the trash.
    pub fn trash_count(&self) -> usize {
        self.trash_count
    }

    /// True if `path` is waiting to be moved by a Cut.
    pub fn is_cut(&self, path: &Path) -> bool {
        self.cut_set.contains(path)
    }

    /// Validation message for the open dialog, if any.
    pub fn dialog_error(&self) -> Option<&str> {
        self.dialog_error.as_deref()
    }

    /// Whether Back/Forward can go anywhere.
    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }
    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    /// The internal clipboard, if a cut/copy is pending.
    pub fn clipboard(&self) -> Option<&(Vec<PathBuf>, bool)> {
        self.clip.as_ref()
    }

    /// Undo/redo stack depths (for menu enable/disable).
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }
    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    /// Which top-level menu is open, if any.
    pub fn open_menu(&self) -> Option<MenuKind> {
        self.open_menu
    }

    /// Right-click menu target, if any.
    pub fn context_menu(&self) -> Option<ContextMenu> {
        self.context_menu
    }

    /// The open dialog, if any.
    pub fn dialog(&self) -> Option<&Dialog> {
        self.dialog.as_ref()
    }

    /// Primary dialog input.
    pub fn dialog_input(&self) -> &str {
        &self.dialog_input
    }

    /// Secondary dialog input.
    pub fn dialog_input2(&self) -> &str {
        &self.dialog_input2
    }

    /// Dialog checkbox state.
    pub fn dialog_check(&self) -> bool {
        self.dialog_check
    }

    /// True if hidden (dotfile) entries are currently shown in the grid.
    pub fn show_hidden(&self) -> bool {
        self.config.prefs.view.show_hidden
    }

    /// Current zoom factor (1.0 = default; icon/text sizes scale with it).
    pub fn zoom(&self) -> f32 {
        self.config.prefs.view.zoom
    }

    /// Current layout mode (icons vs detailed list).
    pub fn view_mode(&self) -> ViewMode {
        self.config.prefs.view.mode
    }

    /// Sidebar visibility (F9).
    pub fn sidebar_visible(&self) -> bool {
        self.config.prefs.view.sidebar_visible
    }

    /// Status bar visibility.
    pub fn statusbar_visible(&self) -> bool {
        self.config.prefs.view.statusbar_visible
    }

    /// Last known window size in logical units.
    pub fn window_size(&self) -> iced::Size {
        self.window_size
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active_tab(&self) -> usize {
        self.active_tab
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// What each tab is called on its tab: the folder's name, with the
    /// parent folder's name in front when two tabs would read the same.
    pub fn tab_titles(&self) -> Vec<String> {
        let names: Vec<String> = self.tabs.iter().map(|t| folder_label(&t.dir)).collect();
        self.tabs
            .iter()
            .zip(&names)
            .map(|(tab, name)| {
                if names.iter().filter(|n| *n == name).count() < 2 {
                    return name.clone();
                }
                match tab.dir.parent().and_then(|p| p.file_name()) {
                    Some(parent) => format!("{}{}{name}", parent.to_string_lossy(), '/'),
                    None => tab.dir.display().to_string(),
                }
            })
            .collect()
    }

    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    pub fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// The entry the keyboard has highlighted on the open menu line.
    pub fn menu_highlight(&self) -> Option<usize> {
        self.menu_highlight
    }

    /// True if a drag-from-grid is in progress (threshold exceeded).
    #[allow(dead_code)]
    pub fn is_dragging(&self) -> bool {
        self.drag_source.is_some()
    }

    /// The path being dragged, if any.
    #[allow(dead_code)]
    pub fn drag_source(&self) -> Option<&Path> {
        self.drag_source.as_deref()
    }

    /// Which bookmark index the cursor is hovering over during a drag.
    /// `Some(len)` means the append zone (drop after last bookmark).
    pub fn drag_hover_bookmark(&self) -> Option<usize> {
        self.drag_hover_bookmark
    }
}

/// True for Directory and AppDir kinds (they sort as "folders").
fn is_folder_kind(kind: &EntryKind) -> bool {
    matches!(kind, EntryKind::Directory | EntryKind::AppDir { .. })
}

/// Map paths back to row indices after a sort or rescan.
fn indices_of_paths(entries: &[FileEntry], paths: &[PathBuf]) -> BTreeSet<usize> {
    paths
        .iter()
        .filter_map(|p| entries.iter().position(|e| &e.path == p))
        .collect()
}

// ---------- Update ----------------------------------------------------------

pub fn update(app: &mut App, msg: Message) -> Task<Message> {
    match msg {
        Message::ScanEvent(scan_id, event) => {
            // A superseded scan (navigation, reload) may still have
            // messages in flight. Mixing its entries into the new
            // listing would show the old folder's files here, twice.
            if scan_id != app.scan_id {
                return Task::none();
            }
            match event {
                ScanEvent::Entry(entry) => {
                    // A file created mid-scan can arrive twice: once via
                    // inotify (upserted) and once via the scan stream.
                    if let Some(existing) =
                        app.entries.iter_mut().find(|e| e.path == entry.path)
                    {
                        *existing = entry;
                    } else {
                        app.entries.push(entry);
                    }
                }
                ScanEvent::Done { total, .. } => {
                    app.scanning = false;
                    app.apply_sort();
                    app.consume_pending_reselect();
                    let visible = app.visible_indices().len();
                    // saturating_sub: a stale Done (from a superseded
                    // scan) can report a smaller total than the entries
                    // the newer scan has already streamed — an underflow
                    // here once hard-crashed the app after paste.
                    let hidden = total.saturating_sub(visible);
                    app.status = if hidden == 0 {
                        format!("{} items • {}", visible, app.current_dir.display())
                    } else {
                        format!(
                            "{} items ({} hidden) • {}",
                            visible,
                            hidden,
                            app.current_dir.display()
                        )
                    };
                }
                ScanEvent::EntryError { path, message } => {
                    log::warn!("scan error on {}: {message}", path.display());
                }
                ScanEvent::Fatal { dir, message } => {
                    app.scanning = false;
                    app.entries.clear();
                    app.status =
                        format!("cannot read {}: {message}", dir.display());
                }
            }
            Task::none()
        }

        Message::WatchEvent(scan_id, event) => {
            if scan_id == app.scan_id {
                return handle_watch_event(app, event);
            }
            Task::none()
        }

        Message::UpsertEntry(entry) => {
            upsert_entry(app, entry);
            Task::none()
        }

        Message::EntryGone(path) => {
            if app.entries.iter().any(|e| e.path == path) {
                remove_entry_by_path(app, &path);
            }
            Task::none()
        }

        Message::PollMounts => {
            app.mounts = poll_mounts();
            // The same slow tick keeps the trash badge current.
            trash_count_task()
        }

        Message::TrashCount(n) => {
            app.trash_count = n;
            Task::none()
        }
        Message::MountsUpdated(m) => {
            app.mounts = m;
            Task::none()
        }
        Message::ModsChanged(m) => {
            app.current_mods = m;
            Task::none()
        }
        Message::WindowResized(size) => {
            app.window_size = size;
            Task::none()
        }

        Message::KeyPressed(key, modifiers) => {
            handle_key(app, key, modifiers)
        }

        Message::PathBarToggleEdit => {
            toggle_pathbar_edit(app);
            Task::none()
        }
        Message::PathBarEdit(s) => {
            app.pathbar_input = s;
            Task::none()
        }
        Message::PathBarSubmit => {
            app.pathbar_editing = false;
            // Trim stray whitespace (easy to pick up when pasting a path)
            // and expand a leading `~/` — `PathBuf` does neither, so a
            // literal `~/Downloads` would otherwise be reported as
            // "not a directory".
            let raw = app.pathbar_input.trim().to_string();
            if raw.is_empty() {
                return Task::none();
            }
            let target = PathBuf::from(expand_tilde(&raw));
            if target.is_dir() {
                app.navigate(target);
            } else if target.exists() {
                app.status = format!("not a directory: {}", target.display());
            } else {
                app.status = format!("no such directory: {}", target.display());
            }
            Task::none()
        }
        Message::PathBarSegment(p) => {
            app.navigate(p);
            Task::none()
        }
        Message::GoUp => {
            if let Some(parent) = app.current_dir.parent() {
                app.navigate(parent.to_path_buf());
            }
            Task::none()
        }
        Message::GoBack => {
            if let Some(prev) = app.back_stack.pop() {
                app.forward_stack.push(app.current_dir.clone());
                app.navigate_internal(prev, false);
            } else {
                app.status = "nowhere to go back to".into();
            }
            Task::none()
        }
        Message::GoForward => {
            if let Some(next) = app.forward_stack.pop() {
                app.back_stack.push(app.current_dir.clone());
                app.navigate_internal(next, false);
            } else {
                app.status = "nowhere to go forward to".into();
            }
            Task::none()
        }
        Message::GoHome => {
            let home = crate::config::home_dir().unwrap_or_else(|| PathBuf::from("/"));
            app.navigate(home);
            Task::none()
        }

        Message::MountSelected(p) => {
            app.navigate(p);
            Task::none()
        }
        Message::BookmarkSelected(p) => {
            app.navigate(p);
            Task::none()
        }
        Message::AddBookmarkFor(p) => {
            if app.config.add_bookmark(p.clone()) {
                app.status = format!("bookmarked {}", p.display());
                return save_config(app);
            }
            Task::none()
        }
        Message::RemoveBookmark(p) => {
            if app.config.remove_bookmark(&p) {
                return save_config(app);
            }
            Task::none()
        }
        Message::BookmarkMove(idx, delta) => {
            let to = idx as i64 + delta as i64;
            if to >= 0 {
                app.config.bookmarks.move_entry(idx, to as usize);
                return save_config(app);
            }
            Task::none()
        }
        Message::BookmarkRemove(idx) => {
            if let Some(entry) = app.bookmarks().get(idx).cloned() {
                app.config.remove_bookmark(&entry.path);
                // If the rename dialog targeted this index, close it.
                if matches!(app.dialog, Some(Dialog::RenameBookmark { .. }) | Some(Dialog::EditBookmarks)) {
                    app.dialog = Some(Dialog::EditBookmarks);
                }
                return save_config(app);
            }
            Task::none()
        }
        Message::BookmarkRenameDialog(idx) => {
            if idx < app.bookmarks().len() {
                let current = app.bookmarks()[idx]
                    .label
                    .clone()
                    .or_else(|| {
                        app.bookmarks()[idx]
                            .path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_default();
                app.dialog_input = current;
                app.dialog_error = None;
                app.dialog = Some(Dialog::RenameBookmark { index: idx });
                return focus_and_select_dialog_input();
            }
            Task::none()
        }
        Message::OpenTrash => {
            app.navigate(ops::trash_dir());
            Task::none()
        }

        // --- tabs ---
        Message::TabSelected(i) => {
            if i < app.tabs.len() && i != app.active_tab {
                app.activate_tab(i, true);
            }
            Task::none()
        }
        Message::NewTab => {
            let home = crate::config::home_dir().unwrap_or_else(|| PathBuf::from("/"));
            app.open_tab(home, app.active_tab);
            Task::none()
        }
        Message::TabClosed(i) => {
            // Closing the last tab closes the window, as in Thunar.
            if app.close_tab(i) {
                Task::none()
            } else {
                iced::exit()
            }
        }
        Message::CloseCurrentTab => {
            let active = app.active_tab;
            if app.close_tab(active) {
                Task::none()
            } else {
                iced::exit()
            }
        }
        Message::CloseOtherTabs(i) => {
            if let Some(kept) = app.tabs.get(i).cloned() {
                app.tabs = vec![kept];
                app.close_menus();
                if i == app.active_tab {
                    // The active tab survived: the view stays as it is.
                    app.active_tab = 0;
                } else {
                    app.activate_tab(0, false);
                }
            }
            Task::none()
        }
        Message::DuplicateTab(i) => {
            let dir = app.tabs.get(i).map(|t| t.dir.clone());
            if let Some(dir) = dir {
                app.open_tab(dir, i);
            }
            Task::none()
        }
        Message::NextTab => step_tab(app, 1),
        Message::PrevTab => step_tab(app, -1),
        Message::TabMenu(i) => {
            if i < app.tabs.len() {
                app.open_menu = None;
                app.context_menu = Some(ContextMenu::Tab(i));
                app.note_context_opened();
            }
            Task::none()
        }
        Message::OpenInNewTab(path) => {
            app.open_tab(path, app.active_tab);
            Task::none()
        }

        Message::EntryClicked(i) => {
            // Record this row as a drag candidate. If the user holds the
            // button and moves (detected via GridRowMouseMoved), this
            // entry's path becomes the drag source.
            app.drag_candidate_idx = Some(i);

            let mods = app.current_mods;
            let now = std::time::Instant::now();

            if mods.control() && !mods.shift() {
                // Ctrl+Click: toggle membership, move cursor/anchor.
                if app.selected.contains(&i) {
                    app.selected.remove(&i);
                } else {
                    app.selected.insert(i);
                }
                app.cursor = Some(i);
                app.anchor = Some(i);
                app.last_click = None;
                return Task::none();
            }
            if mods.shift() {
                // Shift+Click: select the visible rows from the anchor
                // down to this one.
                let anchor = app.anchor.or(app.cursor).unwrap_or(i);
                app.select_range(anchor, i);
                app.cursor = Some(i);
                app.last_click = None;
                return Task::none();
            }

            // Plain click: single select + double-click activation.
            app.selected.clear();
            app.selected.insert(i);
            app.cursor = Some(i);
            app.anchor = Some(i);

            let is_double = match app.last_click {
                Some((prev_i, prev_t)) => {
                    prev_i == i
                        && now.duration_since(prev_t)
                            < std::time::Duration::from_millis(DOUBLE_CLICK_MS)
                }
                None => false,
            };

            if is_double {
                app.last_click = None;
                if let Some(entry) = app.entries.get(i).cloned() {
                    return activate_entry(app, entry, false);
                }
            } else {
                app.last_click = Some((i, now));
            }
            Task::none()
        }
        Message::EntryActivated(i, shift) => {
            if let Some(entry) = app.entries.get(i).cloned() {
                return activate_entry(app, entry, shift);
            }
            Task::none()
        }
        Message::Reload => {
            app.pending_reselect = app.selected_paths();
            app.scan_id = app.scan_id.wrapping_add(1);
            app.entries.clear();
            app.selected.clear();
            app.scanning = true;
            app.status = format!("reloading {}...", app.current_dir.display());
            Task::none()
        }

        Message::BackgroundRightClicked => {
            app.open_menu = None;
            app.context_menu = Some(ContextMenu::Background);
            app.note_context_opened();
            Task::none()
        }
        Message::BackgroundClicked => {
            // Clicking empty space drops the selection, as in Thunar.
            if !app.current_mods.control() && !app.current_mods.shift() {
                app.selected.clear();
                app.cursor = None;
                app.anchor = None;
            }
            Task::none()
        }

        Message::SelectAll => {
            let vis = app.visible_indices();
            app.selected = vis.iter().copied().collect();
            app.cursor = vis.last().copied();
            app.anchor = vis.first().copied();
            app.status = format!("{} selected", app.selected.len());
            Task::none()
        }
        Message::SelectNone => {
            app.selected.clear();
            app.cursor = None;
            app.anchor = None;
            Task::none()
        }
        Message::InvertSelection => {
            let vis: BTreeSet<usize> = app.visible_indices().into_iter().collect();
            let inverted: BTreeSet<usize> =
                vis.difference(&app.selected).copied().collect();
            let n = inverted.len();
            app.selected = inverted;
            app.cursor = app.selected.iter().next().copied();
            app.status = format!("{n} selected");
            Task::none()
        }

        Message::PatternDialog => {
            app.close_menus();
            app.dialog_input.clear();
            app.dialog_error = None;
            app.dialog = Some(Dialog::SelectPattern);
            focus_and_select_dialog_input()
        }
        Message::PreferencesDialog => {
            app.close_menus();
            app.dialog_input2 = app.config.prefs.terminal.command.clone();
            app.dialog = Some(Dialog::Preferences);
            Task::none()
        }
        Message::EditBookmarksDialog => {
            app.close_menus();
            app.dialog = Some(Dialog::EditBookmarks);
            Task::none()
        }
        Message::ShortcutsDialog => {
            app.close_menus();
            app.dialog = Some(Dialog::Shortcuts);
            Task::none()
        }

        Message::CutSelection => {
            let paths = app.selected_paths();
            if paths.is_empty() {
                app.status = "nothing selected".into();
                return Task::none();
            }
            app.cut_set = paths.iter().cloned().collect();
            app.clip = Some((paths, true));
            app.status = format!("cut {} item(s)", app.cut_set.len());
            Task::none()
        }
        Message::CopySelection => {
            let paths = app.selected_paths();
            if paths.is_empty() {
                app.status = "nothing selected".into();
                return Task::none();
            }
            // Anything cut earlier is no longer waiting to move.
            app.cut_set.clear();
            app.clip = Some((paths.clone(), false));
            app.status = format!("copied {} item(s)", paths.len());
            // Also offered as plain text, so a path can be pasted into a
            // terminal or an editor.
            clipboard_text_task(&paths)
        }
        Message::Paste => {
            let Some((paths, cut)) = app.clip.clone() else {
                app.status = "clipboard is empty".into();
                return Task::none();
            };
            if cut {
                app.clip = None;
                app.cut_set.clear();
            }
            let dest = app.current_dir.clone();
            app.close_menus();
            transfer(app, paths, dest, cut)
        }
        Message::PasteIntoFolder => {
            // Requires exactly one selected entry that is a folder.
            let paths = app.selected_paths();
            if paths.len() != 1 {
                app.status = "select exactly one folder to paste into".into();
                return Task::none();
            }
            let target = paths[0].clone();
            if !target.is_dir() {
                app.status = "not a folder".into();
                return Task::none();
            }
            let Some((clip_paths, cut)) = app.clip.clone() else {
                app.status = "clipboard is empty".into();
                return Task::none();
            };
            if cut {
                app.clip = None;
                app.cut_set.clear();
            }
            app.close_menus();
            transfer(app, clip_paths, target, cut)
        }

        Message::OpFinished(res) => op_finished(app, res),

        Message::JobFinished { job, kind, result } => {
            let end = match &result {
                Ok(outcome) if outcome.error.is_some() => {
                    JobEnd::Failed(outcome.error.clone().unwrap_or_default())
                }
                Ok(outcome) if outcome.cancelled => JobEnd::Cancelled,
                Ok(_) => JobEnd::Done,
                Err(e) => JobEnd::Failed(e.clone()),
            };
            app.finish_job(job, end);
            match kind {
                Finished::Op => op_finished(app, result),
                Finished::Undo => undo_finished(app, result),
                Finished::Redo => redo_finished(app, result),
            }
        }
        Message::JobTick => {
            let now = std::time::Instant::now();
            for job in &mut app.jobs {
                job.poll(now);
            }
            app.jobs.retain(|job| !job.has_lingered(now));
            Task::none()
        }
        Message::JobCancel(id) => {
            if let Some(job) = app.jobs.iter_mut().find(|j| j.id == id && j.is_running()) {
                job.handle.cancel();
                job.cancelling = true;
            }
            Task::none()
        }
        Message::JobDismiss(id) => {
            app.jobs.retain(|job| job.id != id);
            Task::none()
        }
        Message::Undo => match app.undo_stack.pop() {
            Some(op) => {
                app.undo_in_flight = Some(op.clone());
                let (id, job) = app.begin_job("Undoing".into());
                Task::perform(ops::apply_inverse(op, job), finished_as(id, Finished::Undo))
            }
            None => {
                app.status = "nothing to undo".into();
                Task::none()
            }
        },
        Message::Redo => match app.redo_stack.pop() {
            Some(op) => {
                app.redo_in_flight = Some(op.clone());
                let (id, job) = app.begin_job("Redoing".into());
                Task::perform(ops::apply_inverse(op, job), finished_as(id, Finished::Redo))
            }
            None => {
                app.status = "nothing to redo".into();
                Task::none()
            }
        },
        Message::TrashSelection => {
            // From inside the trash view, "delete" can only mean permanent.
            if app.in_trash_view() {
                return update(app, Message::DeleteSelection);
            }
            let paths = app.selected_paths();
            if paths.is_empty() {
                app.status = "nothing selected".into();
                return Task::none();
            }
            if app.config.prefs.behavior.confirm_delete {
                app.dialog = Some(Dialog::Confirm {
                    kind: ConfirmKind::Trash(paths),
                });
                Task::none()
            } else {
                start_trash(app, paths)
            }
        }
        Message::DeleteSelection => {
            let paths = app.selected_paths();
            if paths.is_empty() {
                app.status = "nothing selected".into();
                return Task::none();
            }
            // Permanent deletion always confirms — it is unrecoverable.
            app.dialog = Some(Dialog::Confirm {
                kind: ConfirmKind::Delete(paths),
            });
            Task::none()
        }
        Message::ConfirmTrash(paths) => {
            app.dialog = None;
            start_trash(app, paths)
        }
        Message::ConfirmDelete(paths) => {
            app.dialog = None;
            start_delete(app, paths)
        }
        Message::EmptyTrash => {
            app.close_menus();
            let count = app.trash_count;
            if count == 0 {
                app.status = "trash is already empty".into();
                return Task::none();
            }
            app.dialog_error = None;
            app.dialog = Some(Dialog::Confirm {
                kind: ConfirmKind::EmptyTrash { count },
            });
            Task::none()
        }
        Message::ConfirmEmptyTrash => {
            app.dialog = None;
            start_job(app, "Emptying trash".into(), ops::empty_trash)
        }
        Message::RestoreSelection => {
            if !app.in_trash_view() {
                app.status = "restore only works inside the trash".into();
                return Task::none();
            }
            let paths = app.selected_paths();
            if paths.is_empty() {
                app.status = "nothing selected".into();
                return Task::none();
            }
            start_restore(app, paths)
        }

        Message::NewFolder => {
            app.close_menus();
            if app.in_trash_view() {
                app.status = "nothing can be created inside the trash".into();
                return Task::none();
            }
            app.dialog_input = "New Folder".into();
            app.dialog_error = None;
            app.dialog = Some(Dialog::NewFolder);
            focus_and_select_dialog_input()
        }
        Message::NewFile => {
            app.close_menus();
            if app.in_trash_view() {
                app.status = "nothing can be created inside the trash".into();
                return Task::none();
            }
            app.dialog_input.clear();
            app.dialog_error = None;
            app.dialog = Some(Dialog::NewFile);
            text_input::focus(dialog::input_id())
        }
        Message::NewFromTemplate => {
            app.close_menus();
            if app.in_trash_view() {
                app.status = "nothing can be created inside the trash".into();
                return Task::none();
            }
            let items = ops::list_templates();
            app.dialog = Some(Dialog::Templates { items });
            Task::none()
        }
        Message::InstantiateTemplate(tpl) => {
            app.dialog = None;
            let dest = app.current_dir.clone();
            Task::perform(
                ops::create_from_template(tpl, dest),
                Message::OpFinished,
            )
        }
        Message::RenameSelection => {
            let Some(path) = app.selected_paths().first().cloned() else {
                app.status = "select exactly one item to rename".into();
                return Task::none();
            };
            app.close_menus();
            let original = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            app.dialog_input = original.clone();
            app.dialog_error = None;
            app.dialog = Some(Dialog::Rename { path, original });
            focus_and_select_dialog_input()
        }
        Message::ApplyRename(new_name) => {
            let Some(Dialog::Rename { path, .. }) = app.dialog.clone() else {
                return Task::none();
            };
            match validate_new_name(&new_name, &path) {
                Ok(()) => {
                    app.dialog = None;
                    Task::perform(
                        ops::rename_to(path, new_name),
                        Message::OpFinished,
                    )
                }
                Err(e) => {
                    app.dialog_error = Some(e);
                    Task::none()
                }
            }
        }

        Message::ShowProperties(targets) => {
            app.close_menus();
            app.dialog_error = None;
            // Nothing selected: describe the folder being viewed.
            let targets = if targets.is_empty() {
                vec![app.current_dir.to_path_buf()]
            } else {
                targets
            };
            let (dialog, stats_task) = build_properties_dialog(app, targets);
            app.dialog = Some(dialog);
            stats_task
        }
        Message::PropsStats(path, bytes, count) => {
            // Only a result belonging to the dialog still open is used.
            if let Some(Dialog::Properties { targets, stats, .. }) = app.dialog.as_mut() {
                if targets.first() == Some(&path) {
                    *stats = Some((bytes, count));
                }
            }
            Task::none()
        }
        Message::PermToggle(bit) => {
            if let Some(Dialog::Properties {
                single: Some(s),
                mode_draft,
                ..
            }) = app.dialog.as_mut()
            {
                let base = mode_draft.unwrap_or(s.mode);
                *mode_draft = Some(base ^ bit);
            }
            Task::none()
        }
        Message::PermReset => {
            if let Some(Dialog::Properties { mode_draft, .. }) = app.dialog.as_mut() {
                *mode_draft = None;
            }
            Task::none()
        }
        Message::PermApply => {
            let Some(Dialog::Properties {
                targets,
                mode_draft,
                ..
            }) = app.dialog.clone()
            else {
                return Task::none();
            };
            let (Some(path), Some(mode)) = (targets.first().cloned(), mode_draft) else {
                return Task::none();
            };
            Task::perform(
                async move { ops::set_permissions(path, mode).await },
                Message::PermApplied,
            )
        }
        Message::PermApplied(res) => {
            match res {
                Ok(()) => {
                    // Stay open on the new state so more changes can be made.
                    if let Some(Dialog::Properties {
                        single,
                        mode_draft,
                        ..
                    }) = app.dialog.as_mut()
                    {
                        if let (Some(s), Some(mode)) = (single, mode_draft.take()) {
                            s.mode = mode;
                        }
                    }
                    app.status = "permissions updated".into();
                    app.refresh();
                }
                Err(e) => {
                    app.dialog_error = Some(format!("Could not change permissions: {e}"))
                }
            }
            Task::none()
        }

        Message::OpenWithDialog => {
            let Some(path) = app.selected_paths().first().cloned() else {
                app.status = "select a file to open with a custom command".into();
                return Task::none();
            };
            app.close_menus();
            app.dialog_input2.clear();
            app.dialog_check = false;
            app.dialog_error = None;
            app.dialog = Some(Dialog::OpenWith { path });
            text_input::focus(dialog::input2_id())
        }
        Message::ApplyOpenWith => {
            let Some(Dialog::OpenWith { path }) = app.dialog.clone() else {
                return Task::none();
            };
            let cmd = app.dialog_input2.trim().to_string();
            if cmd.is_empty() {
                app.dialog_error = Some("Please enter a command.".into());
                return Task::none();
            }
            app.dialog = None;

            // Optionally persist as the default action for this type.
            let save_task = if app.dialog_check {
                let pattern = default_pattern_for(&path);
                app.config
                    .actions
                    .retain(|a| a.pattern != pattern);
                app.config.actions.push(crate::config::Action {
                    pattern: pattern.clone(),
                    command: Some(cmd.clone()),
                    commands: Vec::new(),
                });
                app.status = format!("remembered for {pattern}");
                save_config(app)
            } else {
                Task::none()
            };

            let run_task = Task::perform(
                async move {
                    LaunchOutcome::from(
                        crate::launch::run_open_with(&cmd, &path).await,
                    )
                },
                Message::LaunchDone,
            );
            Task::batch([run_task, save_task])
        }

        Message::OpenTerminalHere => {
            app.close_menus();
            let dir = app.current_dir.clone();
            let term = app.config.prefs.terminal.command.clone();
            Task::perform(
                async move {
                    LaunchOutcome::from(
                        crate::launch::open_terminal_at(&dir, &term).await,
                    )
                },
                Message::LaunchDone,
            )
        }
        Message::OpenTerminalIn(dir) => {
            app.close_menus();
            let term = app.config.prefs.terminal.command.clone();
            Task::perform(
                async move {
                    LaunchOutcome::from(
                        crate::launch::open_terminal_at(&dir, &term).await,
                    )
                },
                Message::LaunchDone,
            )
        }
        Message::CopyPaths(paths) => {
            app.close_menus();
            if paths.is_empty() {
                app.status = "nothing to copy".into();
                return Task::none();
            }
            app.status = if paths.len() == 1 {
                format!("copied path: {}", paths[0].display())
            } else {
                format!("copied {} paths", paths.len())
            };
            clipboard_text_task(&paths)
        }
        Message::OpenDocs => {
            app.close_menus();
            Task::perform(
                async {
                    LaunchOutcome::from(crate::launch::open_url("https://github.com/dcosnet/runar#readme").await)
                },
                Message::LaunchDone,
            )
        }
        Message::NewWindow => {
            app.close_menus();
            match std::env::current_exe() {
                Ok(exe) => match std::process::Command::new(exe)
                    .arg(app.current_dir.clone())
                    .spawn()
                {
                    Ok(_) => app.status = "opened new window".into(),
                    Err(e) => app.status = format!("new window failed: {e}"),
                },
                Err(e) => app.status = format!("new window failed: {e}"),
            }
            Task::none()
        }
        Message::CloseWindow => iced::exit(),

        Message::SetViewMode(m) => {
            app.config.prefs.view.mode = m;
            app.close_menus();
            save_config(app)
        }
        Message::SetSortBy(by) => {
            app.config.prefs.view.sort_by = by;
            app.close_menus();
            app.apply_sort();
            save_config(app)
        }
        Message::ToggleSortDirection => {
            app.config.prefs.view.ascending = !app.config.prefs.view.ascending;
            app.close_menus();
            app.apply_sort();
            save_config(app)
        }
        Message::ToggleFoldersFirst => {
            app.config.prefs.view.folders_first = !app.config.prefs.view.folders_first;
            app.close_menus();
            app.apply_sort();
            save_config(app)
        }
        Message::ZoomIn => {
            app.config.prefs.view.zoom =
                crate::config::prefs::clamp_zoom(app.config.prefs.view.zoom * 1.15);
            Task::none()
        }
        Message::ZoomOut => {
            app.config.prefs.view.zoom =
                crate::config::prefs::clamp_zoom(app.config.prefs.view.zoom / 1.15);
            Task::none()
        }
        Message::ZoomReset => {
            app.config.prefs.view.zoom = 1.0;
            Task::none()
        }
        Message::ToggleSidebar => {
            app.config.prefs.view.sidebar_visible = !app.config.prefs.view.sidebar_visible;
            app.close_menus();
            save_config(app)
        }
        Message::ToggleStatusbar => {
            app.config.prefs.view.statusbar_visible =
                !app.config.prefs.view.statusbar_visible;
            app.close_menus();
            save_config(app)
        }
        Message::ToggleConfirmDelete => {
            app.config.prefs.behavior.confirm_delete =
                !app.config.prefs.behavior.confirm_delete;
            save_config(app)
        }

        Message::LaunchDone(outcome) => {
            match outcome {
                LaunchOutcome::Spawned(msg) => app.status = msg,
                LaunchOutcome::NoHandler => {
                    app.status = "no handler for this file".into()
                }
                LaunchOutcome::Failed(e) => {
                    app.status = format!("launch error: {e}")
                }
            }
            Task::none()
        }

        Message::ConfigSaved(res) => {
            match res {
                Ok(()) => log::debug!("config saved"),
                Err(e) => app.status = format!("save failed: {e}"),
            }
            Task::none()
        }

        Message::MenuToggled(kind) => {
            if app.open_menu == Some(kind) {
                app.close_menus();
            } else {
                app.context_menu = None;
                app.context_opened_on = None;
                app.open_menu = Some(kind);
                // Opened with the mouse: nothing is highlighted until an
                // arrow key is pressed.
                app.menu_highlight = None;
            }
            Task::none()
        }
        Message::MenuItemChosen(action) => {
            app.close_menus();
            update(app, *action)
        }
        Message::CloseMenus => {
            app.close_menus();
            Task::none()
        }
        Message::EntryRightClicked(i) => {
            if i < app.entries.len() {
                // Select the row too (matches Thunar / PCManFM behavior)
                // so subsequent keyboard actions apply to it. Ctrl+right-
                // click adds to the selection instead.
                if app.current_mods.control() {
                    app.selected.insert(i);
                } else {
                    app.selected.clear();
                    app.selected.insert(i);
                }
                app.cursor = Some(i);
                app.anchor = Some(i);
                app.open_menu = None;
                app.context_menu = Some(ContextMenu::Row(i));
                app.note_context_opened();
            }
            Task::none()
        }

        Message::DialogInput(s) => {
            app.dialog_input = s;
            // The message refers to text that has now changed.
            app.dialog_error = None;
            Task::none()
        }
        Message::DialogInput2(s) => {
            app.dialog_input2 = s;
            // Live-update the terminal preference while typing in the
            // Preferences dialog.
            if matches!(app.dialog, Some(Dialog::Preferences)) {
                app.config.prefs.terminal.command = app.dialog_input2.clone();
            }
            Task::none()
        }
        Message::DialogCheck(b) => {
            app.dialog_check = b;
            Task::none()
        }
        Message::DialogSubmitted => dialog_submitted(app),
        Message::CloseDialog => {
            app.dialog_error = None;
            // The rename box sits on top of the bookmark editor; leaving
            // it returns there rather than closing both.
            app.dialog = if matches!(app.dialog, Some(Dialog::RenameBookmark { .. })) {
                Some(Dialog::EditBookmarks)
            } else {
                None
            };
            Task::none()
        }

        Message::ShowAbout => {
            app.close_menus();
            app.show_about = true;
            Task::none()
        }
        Message::CloseAbout => {
            app.show_about = false;
            Task::none()
        }
        Message::ToggleHiddenFiles => {
            app.config.prefs.view.show_hidden = !app.config.prefs.view.show_hidden;
            app.close_menus();
            let visible = app.visible_indices().len();
            if app.scanning {
                app.status = format!("scanning {}...", app.current_dir.display());
            } else {
                app.status =
                    format!("{} items • {}", visible, app.current_dir.display());
            }
            save_config(app)
        }
        Message::Noop => Task::none(),

        // --- Drag-and-drop ---
        Message::GlobalMousePressed(pos) => {
            app.drag_press_pos = Some(pos);
            // A click below the menubar and the menu line leaves the menu.
            if app.menu_open() && pos.y > MENU_AREA_HEIGHT {
                app.close_menus();
            }
            Task::none()
        }
        Message::GlobalRightPressed => {
            app.right_presses = app.right_presses.wrapping_add(1);
            // The click that opened a right-click menu is not a click
            // outside it; any later right-click is.
            if app.menu_open()
                && app.context_opened_on != Some(app.right_presses.wrapping_sub(1))
            {
                app.close_menus();
            }
            Task::none()
        }
        Message::GridRowMouseMoved(_pos) => {
            if app.drag_source.is_none() {
                if let Some(idx) = app.drag_candidate_idx {
                    if let Some(entry) = app.entries.get(idx).cloned() {
                        if matches!(
                            entry.kind,
                            EntryKind::Directory | EntryKind::AppDir { .. }
                        ) {
                            app.drag_source = Some(entry.path.clone());
                            app.status = format!(
                                "dragging {}… drop on a bookmark slot",
                                entry.path.display()
                            );
                        }
                    }
                }
            }
            Task::none()
        }
        Message::DragEnteredBookmark(idx) => {
            if app.drag_source.is_some() {
                app.drag_hover_bookmark = Some(idx);
            }
            Task::none()
        }
        Message::DragEnteredBookmarkAppendZone => {
            if app.drag_source.is_some() {
                app.drag_hover_bookmark = Some(app.bookmarks().len());
            }
            Task::none()
        }
        Message::DragExitedBookmark(idx) => {
            // Guarded clear: on_exit of the row the cursor left may be
            // delivered after on_enter of the row it moved to (both derive
            // from the same mouse-move event). Only clear the hover if it
            // still refers to the row that reported the exit, so we never
            // erase the newly-entered drop target.
            if app.drag_source.is_some() && app.drag_hover_bookmark == Some(idx) {
                app.drag_hover_bookmark = None;
            }
            Task::none()
        }
        Message::DragExitedBookmarkAppendZone => {
            if app.drag_source.is_some()
                && app.drag_hover_bookmark == Some(app.bookmarks().len())
            {
                app.drag_hover_bookmark = None;
            }
            Task::none()
        }
        Message::GlobalMouseReleased => {
            if let Some(path) = app.drag_source.take() {
                if let Some(idx) = app.drag_hover_bookmark {
                    app.config.insert_bookmark_at(path.clone(), idx);
                    let cfg = app.config.clone();
                    app.status =
                        format!("bookmarked {} at position {}", path.display(), idx);
                    app.drag_hover_bookmark = None;
                    app.drag_candidate_idx = None;
                    app.drag_press_pos = None;
                    return Task::perform(
                        async move { cfg.save().map_err(|e| e.to_string()) },
                        Message::ConfigSaved,
                    );
                } else {
                    app.status = "drag cancelled (dropped outside bookmarks)".into();
                    app.drag_hover_bookmark = None;
                    app.drag_candidate_idx = None;
                    app.drag_press_pos = None;
                }
            } else {
                app.drag_candidate_idx = None;
                app.drag_press_pos = None;
            }
            Task::none()
        }
    }
}

impl App {
    /// Close the menu line, whatever menu is on it.
    fn close_menus(&mut self) {
        self.open_menu = None;
        self.context_menu = None;
        self.context_opened_on = None;
        self.menu_highlight = None;
    }

    /// A menu is on the line.
    fn menu_open(&self) -> bool {
        self.open_menu.is_some() || self.context_menu.is_some()
    }

    /// The entries of the menu currently on the line.
    fn strip_entries(&self) -> Vec<MenuEntry> {
        menubar::open_items(self)
            .or_else(|| context_menu::open_items(self))
            .unwrap_or_default()
    }

    /// A right-click menu just opened from a click of its own, whose own
    /// message is still to arrive.
    fn note_context_opened(&mut self) {
        self.menu_highlight = None;
        self.context_opened_on = Some(self.right_presses);
    }

    /// Register a job for a long operation, and hand out the handle the
    /// operation reports through.
    fn begin_job(&mut self, title: String) -> (u64, JobHandle) {
        let id = self.next_job_id;
        self.next_job_id = self.next_job_id.wrapping_add(1);
        let job = Job::new(id, title);
        let handle = job.handle.clone();
        self.jobs.push(job);
        (id, handle)
    }

    /// A job ended. If it was over before it was ever put on screen it is
    /// dropped unseen; otherwise its result is left to linger a while.
    fn finish_job(&mut self, id: u64, end: JobEnd) {
        if self.jobs.iter().any(|job| job.id == id && job.is_unseen()) {
            self.jobs.retain(|job| job.id != id);
        } else if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            job.finish(end);
        }
    }
}

/// Wrap a job's result so it is routed back to its row, and to the stack
/// it belongs to.
fn finished_as(id: u64, kind: Finished) -> impl Fn(OpResult) -> Message {
    move |result| Message::JobFinished {
        job: id,
        kind,
        result,
    }
}

/// Run a long file operation as a job, with a progress row if it lasts.
fn start_job<F>(
    app: &mut App,
    title: String,
    start: impl FnOnce(JobHandle) -> F,
) -> Task<Message>
where
    F: Future<Output = OpResult> + Send + 'static,
{
    let (id, handle) = app.begin_job(title);
    Task::perform(start(handle), finished_as(id, Finished::Op))
}

/// Paste: copy or move `paths` into `dest`, with progress.
fn transfer(app: &mut App, paths: Vec<PathBuf>, dest: PathBuf, cut: bool) -> Task<Message> {
    let title = format!(
        "{} {} item(s) to {}",
        if cut { "Moving" } else { "Copying" },
        paths.len(),
        dest.display()
    );
    start_job(app, title, move |job| {
        let run: Pin<Box<dyn Future<Output = OpResult> + Send>> = if cut {
            Box::pin(ops::move_into(paths, dest, job))
        } else {
            Box::pin(ops::copy_into(paths, dest, job))
        };
        run
    })
}

fn start_trash(app: &mut App, paths: Vec<PathBuf>) -> Task<Message> {
    let title = format!("Moving {} item(s) to trash", paths.len());
    start_job(app, title, |job| ops::trash_paths(paths, job))
}

fn start_delete(app: &mut App, paths: Vec<PathBuf>) -> Task<Message> {
    let title = format!("Deleting {} item(s)", paths.len());
    start_job(app, title, |job| ops::delete_paths(paths, job))
}

fn start_restore(app: &mut App, paths: Vec<PathBuf>) -> Task<Message> {
    let title = format!("Restoring {} item(s)", paths.len());
    start_job(app, title, |job| ops::restore_from_trash(paths, job))
}

/// Ctrl+Tab / Ctrl+Shift+Tab: the next or previous tab, wrapping round.
fn step_tab(app: &mut App, delta: i32) -> Task<Message> {
    let count = app.tabs.len() as i32;
    if count > 1 {
        let next = (app.active_tab as i32 + delta).rem_euclid(count) as usize;
        app.activate_tab(next, true);
    }
    Task::none()
}

/// The result of an ordinary operation: message in the status bar, undo
/// record on the stack, listing refreshed.
fn op_finished(app: &mut App, res: Result<OpOutcome, String>) -> Task<Message> {
    app.close_menus();
    match res {
        Ok(outcome) => {
            let ops::OpOutcome {
                summary,
                record,
                touched_cwd,
                ..
            } = outcome;
            app.status = summary;
            app.redo_stack.clear();
            if let Some(rec) = record {
                app.undo_stack.push(rec);
            }
            if touched_cwd {
                app.refresh();
            }
        }
        Err(e) => app.status = format!("error: {e}"),
    }
    trash_count_task()
}

fn undo_finished(app: &mut App, res: Result<OpOutcome, String>) -> Task<Message> {
    match res {
        Ok(outcome) => {
            app.undo_in_flight = None;
            app.status = format!("undo: {}", outcome.summary);
            if let Some(rec) = outcome.record {
                app.redo_stack.push(rec);
            }
            if outcome.touched_cwd {
                app.refresh();
            }
        }
        Err(e) => {
            app.status = format!("undo failed: {e}");
            // The inverse did nothing, so the operation stays on its stack.
            if let Some(op) = app.undo_in_flight.take() {
                app.undo_stack.push(op);
            }
        }
    }
    trash_count_task()
}

fn redo_finished(app: &mut App, res: Result<OpOutcome, String>) -> Task<Message> {
    match res {
        Ok(outcome) => {
            app.redo_in_flight = None;
            app.status = format!("redo: {}", outcome.summary);
            if let Some(rec) = outcome.record {
                app.undo_stack.push(rec);
            }
            if outcome.touched_cwd {
                app.refresh();
            }
        }
        Err(e) => {
            app.status = format!("redo failed: {e}");
            if let Some(op) = app.redo_in_flight.take() {
                app.redo_stack.push(op);
            }
        }
    }
    trash_count_task()
}

/// Focus the dialog's primary input and select its contents, so typing
/// replaces a pre-filled suggestion (Thunar-style "New Folder").
fn focus_and_select_dialog_input() -> Task<Message> {
    Task::batch([
        text_input::focus(dialog::input_id()),
        text_input::select_all(dialog::input_id()),
    ])
}

/// Count the trash off the UI thread and report via `TrashCount`.
pub fn trash_count_task() -> Task<Message> {
    Task::perform(
        async move { tokio::task::spawn_blocking(ops::trash_count_sync).await.unwrap_or(0) },
        Message::TrashCount,
    )
}

/// Persist the config asynchronously; report via `ConfigSaved`.
fn save_config(app: &App) -> Task<Message> {
    let cfg = app.config.clone();
    Task::perform(
        async move { cfg.save().map_err(|e| e.to_string()) },
        Message::ConfigSaved,
    )
}

/// Write the selected paths to the system clipboard as plain text so
/// they can be pasted into terminals and editors (internal file paste
/// uses `App.clip` instead).
fn clipboard_text_task(paths: &[PathBuf]) -> Task<Message> {
    let text = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    iced::clipboard::write(text)
}

/// Validate a name typed into a dialog: non-empty, no path separators,
/// and not clobbering a sibling.
fn validate_new_name(name: &str, existing: &Path) -> Result<(), String> {
    if name.is_empty() {
        return Err("name cannot be empty".into());
    }
    if name.contains('/') {
        return Err("name cannot contain '/'".into());
    }
    if name == "." || name == ".." {
        return Err("'.' and '..' are not valid names".into());
    }
    let sibling = existing.parent().unwrap_or(Path::new("/")).join(name);
    if sibling != existing && sibling.exists() {
        return Err(format!("“{name}” already exists"));
    }
    Ok(())
}

/// The default actions.toml pattern for "remember this command":
/// extension → MIME essence → exact filename.
fn default_pattern_for(path: &Path) -> String {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if !ext.is_empty() {
            return ext.to_string();
        }
    }
    if let Some(m) = mime_guess::from_path(path).first() {
        return m.essence_str().to_string();
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Build the Properties dialog for one or many targets. Returns the
/// dialog plus a background task that totals the contents, when there is
/// anything to walk (a folder, or several targets).
fn build_properties_dialog(app: &App, targets: Vec<PathBuf>) -> (Dialog, Task<Message>) {
    let single = if targets.len() == 1 {
        // The already-scanned entry when the target is on screen; a fresh
        // stat otherwise (e.g. for the current directory).
        Some(
            app.entries()
                .iter()
                .find(|e| e.path == targets[0])
                .map(prop_single_from_entry)
                .unwrap_or_else(|| stat_prop_single(&targets[0])),
        )
    } else {
        None
    };

    // Walking a folder tree can take a while on slow media, so the totals
    // are summed off the UI thread and delivered later.
    let needs_stats = targets.len() > 1 || single.as_ref().is_some_and(|s| s.is_dir);
    let stats_task = if needs_stats {
        let key = targets[0].clone();
        let walk = targets.clone();
        Task::perform(
            async move {
                let (bytes, count) = tokio::task::spawn_blocking(move || {
                    walk.iter().fold((0u64, 0usize), |(b, c), p| {
                        let (pb, pc) = ops::recursive_stats_sync(p);
                        (b + pb, c + pc)
                    })
                })
                .await
                .unwrap_or((0, 0));
                Message::PropsStats(key, bytes, count)
            },
            |m| m,
        )
    } else {
        Task::none()
    };

    (
        Dialog::Properties {
            targets,
            single,
            stats: None,
            mode_draft: None,
        },
        stats_task,
    )
}

/// Build a `PropSingle` from an already-scanned `FileEntry` (no I/O).
fn prop_single_from_entry(e: &FileEntry) -> PropSingle {
    let is_dir = is_folder_kind(&e.kind);
    PropSingle {
        name: e.name.clone(),
        kind_label: match &e.kind {
            EntryKind::Directory => "Folder".to_string(),
            EntryKind::AppDir { .. } => "AppDir".to_string(),
            EntryKind::File => "File".to_string(),
            EntryKind::Symlink { .. } => "Symbolic link".to_string(),
        },
        location: e
            .path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/")),
        size: e.size,
        is_dir,
        modified: e.modified,
        accessed: e.accessed,
        mode: e.mode,
        mime: e.mime_type.clone(),
        link_target: match &e.kind {
            EntryKind::Symlink { target } => target.clone(),
            _ => None,
        },
    }
}

/// Stat one path for the Properties dialog (sync, cheap).
fn stat_prop_single(path: &Path) -> PropSingle {
    let link_meta = std::fs::symlink_metadata(path).ok();
    let is_symlink = link_meta
        .as_ref()
        .is_some_and(|m| m.file_type().is_symlink());
    let meta = if is_symlink {
        std::fs::metadata(path).ok().or(link_meta)
    } else {
        link_meta
    };

    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
    let kind_label = if is_symlink {
        "Symbolic link".to_string()
    } else if is_dir {
        "Folder".to_string()
    } else {
        "File".to_string()
    };

    PropSingle {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        kind_label,
        location: path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/")),
        size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
        is_dir,
        modified: meta.as_ref().and_then(|m| m.modified().ok()),
        accessed: meta.as_ref().and_then(|m| m.accessed().ok()),
        mode: meta
            .as_ref()
            .map(|m| {
                use std::os::unix::fs::PermissionsExt;
                m.permissions().mode()
            })
            .unwrap_or(0),
        mime: if is_dir {
            None
        } else {
            mime_guess::from_path(path)
                .first()
                .map(|m| m.essence_str().to_string())
        },
        link_target: if is_symlink {
            std::fs::read_link(path).ok()
        } else {
            None
        },
    }
}

/// Enter pressed in the dialog's primary input — dispatch on dialog kind.
fn dialog_submitted(app: &mut App) -> Task<Message> {
    let Some(dialog) = app.dialog.clone() else {
        return Task::none();
    };
    let input = app.dialog_input.trim().to_string();

    match dialog {
        Dialog::Rename { .. } => update(app, Message::ApplyRename(input)),
        Dialog::NewFolder => create_new_item(app, input, false),
        Dialog::NewFile => create_new_item(app, input, true),
        Dialog::OpenWith { .. } => update(app, Message::ApplyOpenWith),
        Dialog::SelectPattern => {
            let vis = app.visible_indices();
            let matched: BTreeSet<usize> = vis
                .into_iter()
                .filter(|i| {
                    app.entries
                        .get(*i)
                        .is_some_and(|e| wildcard_match(&input, &e.name))
                })
                .collect();
            let n = matched.len();
            app.selected = matched;
            app.cursor = app.selected.iter().next().copied();
            app.anchor = app.cursor;
            app.dialog = None;
            app.status = format!("{n} item(s) match “{input}”");
            Task::none()
        }
        Dialog::RenameBookmark { index } => {
            // Back to the editor it was opened from.
            app.dialog = Some(Dialog::EditBookmarks);
            if input.is_empty() {
                app.config.bookmarks.set_label(index, None);
                app.status = "bookmark label reset".into();
            } else {
                app.config.bookmarks.set_label(index, Some(input.clone()));
                app.status = format!("bookmark labelled “{input}”");
            }
            save_config(app)
        }
        // Dialogs without a primary input have nothing to submit.
        _ => Task::none(),
    }
}

/// Create a folder or an empty file from the New Folder / New File
/// dialog. Validation problems go into the dialog, where they can be
/// seen, rather than the status bar hidden behind it.
fn create_new_item(app: &mut App, name: String, file: bool) -> Task<Message> {
    let what = if file { "file" } else { "folder" };
    if let Err(error) = check_new_item_name(&app.current_dir, &name, what) {
        app.dialog_error = Some(error);
        return Task::none();
    }
    app.dialog = None;
    let dest = app.current_dir.clone();
    if file {
        Task::perform(ops::create_file(dest, name), Message::OpFinished)
    } else {
        Task::perform(ops::create_dir(dest, name), Message::OpFinished)
    }
}

/// Validate a name typed into New Folder / New File.
fn check_new_item_name(dir: &Path, input: &str, what: &str) -> Result<(), String> {
    if input.is_empty() {
        return Err(format!("Please enter a {what} name."));
    }
    if input.contains('/') {
        return Err("A name cannot contain “/”.".into());
    }
    if input == "." || input == ".." {
        return Err("“.” and “..” are not valid names.".into());
    }
    // `unique_sibling` deviates from the plain name exactly when the name
    // is taken (including by a dangling symlink).
    if ops::unique_sibling(dir, input) != dir.join(input) {
        return Err(format!("“{input}” already exists here."));
    }
    Ok(())
}

/// Interpret a raw key-press against current app state.
///
/// Returns a `Task` because some keys (Enter on a File, Enter on an
/// AppDir) trigger async launches.
fn handle_key(
    app: &mut App,
    key: iced::keyboard::Key,
    modifiers: iced::keyboard::Modifiers,
) -> Task<Message> {
    use iced::keyboard::key::Named;

    let shift = modifiers.shift();
    let ctrl = modifiers.control();
    let alt = modifiers.alt();

    // Case-insensitive: with Shift held, the reported character is often
    // uppercase ("N" for Ctrl+Shift+N), so plain `==` breaks combos.
    let is_char =
        |c: &str| matches!(&key, iced::keyboard::Key::Character(k) if k.eq_ignore_ascii_case(c));

    // Ctrl+R reloads the current directory (advertised in the View menu).
    if modifiers.control() && !modifiers.alt() && matches!(&key, iced::keyboard::Key::Character(c) if c.eq_ignore_ascii_case("r")) {
        return update(app, Message::Reload);
    }

    // Escape closes things in priority order: About → dialog → context
    // menu / menubar dropdown → pathbar edit mode. Each guard returns
    // early.
    if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::Escape)) {
        if app.show_about {
            return update(app, Message::CloseAbout);
        }
        if app.dialog.is_some() {
            return update(app, Message::CloseDialog);
        }
        if app.context_menu.is_some() || app.open_menu.is_some() {
            return update(app, Message::CloseMenus);
        }
        app.pathbar_editing = false;
        return Task::none();
    }

    // While a dialog (or About) is open, every other key belongs to it.
    // Shortcuts must not act on the window hidden behind the overlay.
    if app.dialog.is_some() || app.show_about {
        return Task::none();
    }

    // Shift+F10 opens the right-click menu for the selection — for the
    // folder itself when nothing is selected — as in GTK applications.
    if !ctrl && !alt && shift && matches!(key.as_ref(), iced::keyboard::Key::Named(Named::F10)) {
        return update(
            app,
            match app.selected() {
                Some(i) => Message::EntryRightClicked(i),
                None => Message::BackgroundRightClicked,
            },
        );
    }

    // A menu is open: the arrow keys, Home/End and Enter belong to it.
    if app.menu_open() {
        if let Some(task) = menu_key(app, &key) {
            return task;
        }
    } else if !ctrl && !alt && matches!(key.as_ref(), iced::keyboard::Key::Named(Named::F10)) {
        // F10 opens the first menu, as it does in GTK applications.
        app.context_menu = None;
        app.context_opened_on = None;
        app.open_menu = Some(MenuKind::File);
        jump_highlight(app, false);
        return Task::none();
    }

    // Ctrl+L toggles edit mode (matches Nautilus / most file managers).
    if ctrl && is_char("l") {
        toggle_pathbar_edit(app);
        return Task::none();
    }

    // Ctrl+H toggles hidden-files visibility (matches Thunar / PCManFM).
    if ctrl && is_char("h") {
        return update(app, Message::ToggleHiddenFiles);
    }

    // Plain "/" enters edit mode (ROX/PCManFM convention). Only when
    // not already editing — pressing / while editing lets the text
    // input receive the character normally.
    if !app.pathbar_editing && !ctrl && !alt && is_char("/") {
        toggle_pathbar_edit(app);
        return Task::none();
    }

    // Everything below is a shortcut; suppress while editing the pathbar
    // so J/K/H/L/Backspace and friends don't hijack text input.
    if app.pathbar_editing {
        return Task::none();
    }

    // --- Ctrl/Alt shortcut map ---
    if ctrl && !alt {
        // Tabs.
        if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::Tab)) {
            return update(app, if shift { Message::PrevTab } else { Message::NextTab });
        }
        // Undo / redo.
        if is_char("z") {
            return if shift {
                update(app, Message::Redo)
            } else {
                update(app, Message::Undo)
            };
        }
        if is_char("y") {
            return update(app, Message::Redo);
        }
        // Clipboard.
        if is_char("x") {
            return update(app, Message::CutSelection);
        }
        if is_char("c") {
            return update(app, Message::CopySelection);
        }
        if is_char("v") {
            return update(app, Message::Paste);
        }
        // Selection.
        if is_char("a") {
            return update(app, Message::SelectAll);
        }
        if is_char("i") {
            return update(app, Message::InvertSelection);
        }
        if is_char("s") {
            return update(app, Message::PatternDialog);
        }
        // View mode / zoom.
        if is_char("1") {
            return update(app, Message::SetViewMode(ViewMode::Icons));
        }
        if is_char("2") {
            return update(app, Message::SetViewMode(ViewMode::Detailed));
        }
        if is_char("=") || is_char("+") {
            return update(app, Message::ZoomIn);
        }
        if is_char("-") {
            return update(app, Message::ZoomOut);
        }
        if is_char("0") {
            return update(app, Message::ZoomReset);
        }
        // New folder / new tab / new window / close.
        if shift && is_char("n") {
            return update(app, Message::NewFolder);
        }
        if shift && is_char("t") {
            return update(app, Message::OpenTerminalHere);
        }
        if is_char("t") {
            return update(app, Message::NewTab);
        }
        if is_char("n") {
            return update(app, Message::NewWindow);
        }
        // Ctrl+W closes the tab, and the window when it is the last one.
        if shift && is_char("w") {
            return update(app, Message::CloseWindow);
        }
        if is_char("w") {
            return update(app, Message::CloseCurrentTab);
        }
        if is_char("q") {
            return update(app, Message::CloseWindow);
        }
        if is_char("d") {
            return update(app, Message::AddBookmarkFor(app.current_dir.clone()));
        }
    }

    // Ctrl+Alt+N: new file (kept out of the Ctrl-only block above).
    if ctrl && alt && is_char("n") {
        return update(app, Message::NewFile);
    }

    // Alt navigation.
    if alt && !ctrl {
        if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::ArrowLeft)) {
            return update(app, Message::GoBack);
        }
        if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::ArrowRight)) {
            return update(app, Message::GoForward);
        }
        if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::ArrowUp)) {
            return update(app, Message::GoUp);
        }
        if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::Home)) || is_char("h") {
            return update(app, Message::GoHome);
        }
        if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::Enter)) {
            return update(app, Message::ShowProperties(app.selected_paths()));
        }
    }

    // Function keys & friends.
    match key.as_ref() {
        iced::keyboard::Key::Named(Named::F1) => {
            return update(app, Message::ShortcutsDialog);
        }
        iced::keyboard::Key::Named(Named::F2) => {
            return update(app, Message::RenameSelection);
        }
        iced::keyboard::Key::Named(Named::F9) => {
            return update(app, Message::ToggleSidebar);
        }
        iced::keyboard::Key::Named(Named::Delete) => {
            return if shift {
                update(app, Message::DeleteSelection)
            } else {
                update(app, Message::TrashSelection)
            };
        }
        _ => {}
    }

    // --- Plain-key navigation ---
    if ctrl || alt {
        return Task::none();
    }
    if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::ArrowUp)) {
        move_selection(app, -1, shift);
        return Task::none();
    }
    if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::ArrowDown)) {
        move_selection(app, 1, shift);
        return Task::none();
    }
    let is_char = |c: &str| matches!(&key, iced::keyboard::Key::Character(k) if k == c);
    if is_char("k") || is_char("K") {
        move_selection(app, -1, shift);
        return Task::none();
    }
    if is_char("j") || is_char("J") {
        move_selection(app, 1, shift);
        return Task::none();
    }
    if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::Backspace)) {
        return update(app, Message::GoUp);
    }
    if is_char("h") && !shift {
        return update(app, Message::GoUp);
    }
    // Enter / L activates the current selection. No-op if nothing is
    // selected.
    if matches!(key.as_ref(), iced::keyboard::Key::Named(Named::Enter)) {
        return activate_selected(app, shift);
    }
    if is_char("l") && !shift {
        return activate_selected(app, shift);
    }

    Task::none()
}

/// Keys for the open menu line: Left/Right and Home/End move the
/// highlight along it, Enter picks the highlighted entry, and Up/Down
/// step between the menubar's menus. Returns `None` for keys that are not
/// the menu's, so they are handled as usual.
fn menu_key(app: &mut App, key: &iced::keyboard::Key) -> Option<Task<Message>> {
    use iced::keyboard::key::Named;
    let named = match key {
        iced::keyboard::Key::Named(named) => *named,
        _ => return None,
    };
    match named {
        Named::ArrowLeft => step_highlight(app, -1),
        Named::ArrowRight => step_highlight(app, 1),
        Named::Home => jump_highlight(app, false),
        Named::End => jump_highlight(app, true),
        Named::ArrowDown => step_menu(app, 1),
        Named::ArrowUp => step_menu(app, -1),
        Named::Enter => {
            let entries = app.strip_entries();
            let picked = app
                .menu_highlight
                .and_then(|i| entries.into_iter().nth(i));
            if let Some(entry) = picked {
                return Some(update(app, Message::MenuItemChosen(Box::new(entry.message))));
            }
        }
        _ => return None,
    }
    Some(Task::none())
}

/// Move the keyboard highlight to the next entry the keyboard can land
/// on (skipping separators and grayed entries), wrapping round the ends.
/// With nothing highlighted yet, start from the first (or the last).
fn step_highlight(app: &mut App, delta: i32) {
    let stops = menu::focusable(&app.strip_entries());
    let next = match stops.len() {
        0 => None,
        n => {
            let at = app
                .menu_highlight
                .and_then(|current| stops.iter().position(|i| *i == current))
                .map(|pos| pos as i32)
                .unwrap_or(if delta > 0 { -1 } else { n as i32 });
            stops[(at + delta).rem_euclid(n as i32) as usize].into()
        }
    };
    app.menu_highlight = next;
}

/// Put the keyboard highlight on the first (or the last) landable entry.
fn jump_highlight(app: &mut App, last: bool) {
    let stops = menu::focusable(&app.strip_entries());
    app.menu_highlight = if last {
        stops.last().copied()
    } else {
        stops.first().copied()
    };
}

/// Up/Down on an open menubar menu step to the menu before or after it,
/// as in a classic menubar. On a right-click menu there is nothing to
/// step to.
fn step_menu(app: &mut App, delta: i32) {
    let Some(current) = app.open_menu else {
        return;
    };
    let all = MenuKind::ALL;
    let at = all.iter().position(|k| *k == current).unwrap_or(0) as i32;
    let next = all[(at + delta).rem_euclid(all.len() as i32) as usize];
    app.open_menu = Some(next);
    jump_highlight(app, false);
}

/// Activate the currently-selected entry, if any. Factored out so both
/// the Enter and `L` key paths share the same logic.
fn activate_selected(app: &mut App, shift: bool) -> Task<Message> {
    match app.cursor {
        Some(i) => update(app, Message::EntryActivated(i, shift)),
        None => Task::none(),
    }
}

/// Toggle pathbar between breadcrumb and text-input modes. When entering
/// edit mode, pre-fill the input with the current directory's path so
/// the user can edit it in place.
fn toggle_pathbar_edit(app: &mut App) {
    app.pathbar_editing = !app.pathbar_editing;
    if app.pathbar_editing {
        app.pathbar_input = app.current_dir.display().to_string();
    }
}

/// Move the grid selection by `delta` rows (negative = up, positive =
/// down). When `extend`, grows the selection from the anchor instead of
/// replacing it (Shift+Arrow behavior).
fn move_selection(app: &mut App, delta: i32, extend: bool) {
    let vis = app.visible_indices();
    if vis.is_empty() {
        return;
    }
    // Position within the visible list.
    let cur_vis = app
        .cursor
        .and_then(|c| vis.iter().position(|v| *v == c));
    let next_vis = match cur_vis {
        Some(p) => ((p as i32) + delta).clamp(0, vis.len() as i32 - 1) as usize,
        None => {
            if delta > 0 {
                0
            } else {
                vis.len() - 1
            }
        }
    };
    let next = vis[next_vis];

    if extend {
        let anchor = app.anchor.or(app.cursor).unwrap_or(next);
        app.select_range(anchor, next);
    } else {
        app.selected.clear();
        app.selected.insert(next);
        app.anchor = Some(next);
    }
    app.cursor = Some(next);
}

/// Double-click / Enter on an entry. Branches on kind:
///   * Directory     → navigate into it
///   * AppDir        → spawn launcher (unless Shift is held, then navigate)
///   * File          → launch via actions.toml, the built-in MIME table,
///                     or direct execution if the file is executable
///                     (no xdg by design)
///   * Symlink       → resolve, then re-dispatch
fn activate_entry(app: &mut App, entry: FileEntry, shift: bool) -> Task<Message> {
    match entry.kind {
        EntryKind::Directory => {
            app.navigate(entry.path);
            Task::none()
        }
        EntryKind::AppDir { .. } if shift => {
            // Shift+Double-Click enters the directory normally, per spec.
            app.navigate(entry.path);
            Task::none()
        }
        EntryKind::AppDir { .. } => {
            let path = entry.path.clone();
            let kind = entry.kind.clone();
            let config = app.config.clone();
            Task::perform(
                async move {
                    LaunchOutcome::from(
                        crate::launch::launch(&path, &kind, &config).await,
                    )
                },
                Message::LaunchDone,
            )
        }
        EntryKind::File => {
            let path = entry.path.clone();
            let kind = entry.kind.clone();
            let config = app.config.clone();
            Task::perform(
                async move {
                    LaunchOutcome::from(
                        crate::launch::launch(&path, &kind, &config).await,
                    )
                },
                Message::LaunchDone,
            )
        }
        EntryKind::Symlink { .. } => {
            // Resolve and re-dispatch. We don't follow chains here; if the
            // target is itself a symlink, the next activation will resolve
            // again. UI feedback for dangling links could be nicer.
            match std::fs::canonicalize(&entry.path) {
                Ok(real) => {
                    if real.is_dir() {
                        app.navigate(real);
                        Task::none()
                    } else {
                        let config = app.config.clone();
                        Task::perform(
                            async move {
                                LaunchOutcome::from(
                                    crate::launch::launch(&real, &EntryKind::File, &config)
                                        .await,
                                )
                            },
                            Message::LaunchDone,
                        )
                    }
                }
                Err(e) => {
                    app.status = format!("dangling symlink: {e}");
                    Task::none()
                }
            }
        }
    }
}

/// Apply a `WatchEvent` to the entry list incrementally.
///
/// Each event touches exactly one entry: created/modified/renamed-to
/// entries are re-stat'd on a background task (`build_file_entry`) and
/// upserted via `Message::UpsertEntry`; removed/renamed-from entries are
/// dropped in place. The earlier design triggered a full rescan on every
/// Created event, which had two problems: the rescan appended to the
/// existing list (duplicating every entry), and busy directories (a
/// browser writing downloads, /tmp churn) caused continuous
/// rescan-plus-watcher-restart storms.
///
/// We do a linear scan to find entries because directory entry counts in
/// normal use are modest (hundreds, not millions).
fn handle_watch_event(app: &mut App, event: WatchEvent) -> Task<Message> {
    // The watcher is non-recursive, so all event paths should live
    // directly inside the watched directory. Checking the parent guards
    // against upserting a path from elsewhere (e.g. a rename whose
    // destination is in another directory — that's a "moved away", not a
    // new entry for this listing).
    let dir = app.current_dir.clone();
    let in_dir = |p: &Path| p.parent() == Some(dir.as_path());

    match event {
        WatchEvent::Created(path) => {
            // Stat just the new entry and upsert it. A full rescan per
            // Created event caused rescan storms in busy directories (a
            // browser writing downloads, /tmp churn).
            if in_dir(&path) {
                app.status = format!("+ {} created", path.display());
                return refresh_entry(path);
            }
            Task::none()
        }
        WatchEvent::Removed(path) => {
            if in_dir(&path) && app.entries.iter().any(|e| e.path == path) {
                remove_entry_by_path(app, &path);
                app.status = format!("- {} removed", path.display());
            }
            Task::none()
        }
        WatchEvent::Modified(path) => {
            // Re-stat so size/modified columns reflect the new contents.
            // Only for entries we already list — Modified events for
            // unlisted paths shouldn't conjure entries out of nowhere.
            if in_dir(&path) && app.entries.iter().any(|e| e.path == path) {
                app.status = format!("~ {} modified", path.display());
                return refresh_entry(path);
            }
            Task::none()
        }
        WatchEvent::Renamed { from, to } => {
            // A rename within this directory renames the row in place so
            // it stays selected, then re-stats it for fresh metadata (the
            // upsert replaces it by path and re-sorts).
            if in_dir(&from) && in_dir(&to) {
                if let Some(entry) = app.entries.iter_mut().find(|e| e.path == from) {
                    entry.path = to.clone();
                    entry.name = to
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    entry.hidden = entry.name.starts_with('.');
                }
            } else if in_dir(&from) {
                remove_entry_by_path(app, &from);
            }
            if in_dir(&to) {
                app.status = format!("{} → {}", from.display(), to.display());
                return refresh_entry(to);
            }
            Task::none()
        }
        WatchEvent::WatchError(msg) => {
            app.status = format!("watch error: {msg}");
            Task::none()
        }
    }
}

/// Drop the entry at `path`. Removing a row shifts every index after it,
/// so the selection and cursor are remapped by path instead of clamped —
/// clamping moved the highlight onto whatever slid under the old index.
fn remove_entry_by_path(app: &mut App, path: &Path) {
    let selected_paths = app.selected_paths();
    let cursor_path = app
        .cursor
        .and_then(|c| app.entries.get(c).map(|e| e.path.clone()));
    app.entries.retain(|e| e.path != path);
    app.selected = indices_of_paths(&app.entries, &selected_paths);
    app.cursor = cursor_path
        .filter(|p| p != path)
        .and_then(|p| app.entries.iter().position(|e| e.path == p));
    if app.cursor.is_some() {
        app.anchor = app.cursor;
    }
}

/// Stat `path` on a background task and emit `UpsertEntry` with the
/// fresh metadata, or `EntryGone` when the path no longer exists (moved
/// out of the folder, or deleted before the stat ran). Other stat errors
/// are dropped; the next event or a reload reconciles the view.
fn refresh_entry(path: PathBuf) -> Task<Message> {
    Task::perform(
        async move {
            match crate::vfs::build_file_entry(&path).await {
                Ok(entry) => Message::UpsertEntry(entry),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Message::EntryGone(path),
                Err(_) => Message::Noop,
            }
        },
        |msg| msg,
    )
}

/// Insert `entry` into the listing, or replace the entry with the same
/// path in place, then re-apply the view's sort (which remaps the
/// selection and cursor by path). Idempotent — a file created mid-scan
/// can arrive twice, once via inotify and once via the scan stream.
/// Entries from outside the current directory (a stat that finished
/// after the user navigated away) are dropped.
fn upsert_entry(app: &mut App, entry: FileEntry) {
    if entry.path.parent() != Some(app.current_dir.as_path()) {
        return;
    }
    if let Some(existing) = app.entries.iter_mut().find(|e| e.path == entry.path) {
        *existing = entry;
    } else {
        app.entries.push(entry);
    }
    app.apply_sort();
}

/// Expand a leading `~` or `~/…` in pathbar input to `$HOME`. The
/// `~user` form is left untouched — resolving other users' homes would
/// require parsing /etc/passwd, which isn't worth it for a pathbar
/// convenience. Returns the input unchanged when `$HOME` is unset.
fn expand_tilde(input: &str) -> String {
    let home = match std::env::var_os("HOME") {
        Some(h) => PathBuf::from(h),
        None => return input.to_string(),
    };
    if input == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        let mut p = home;
        p.push(rest);
        return p.to_string_lossy().into_owned();
    }
    input.to_string()
}

/// Case-insensitive fnmatch-style wildcard matcher supporting `*` (any
/// run of characters) and `?` (any single character). Used by "Select
/// by Pattern". Iterative with star backtracking.
fn wildcard_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern
        .chars()
        .flat_map(|c| c.to_lowercase())
        .collect();
    let n: Vec<char> = name.chars().flat_map(|c| c.to_lowercase()).collect();

    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);

    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

// ---------- View ------------------------------------------------------------

pub fn view(app: &App) -> Element<'_, Message> {
    // Modal dialogs take over the whole window when open.
    if let Some(dialog) = app.dialog() {
        return dialog::view(app, dialog);
    }

    // About dialog takes over the whole window when open.
    if app.show_about {
        return about::view(app);
    }

    let mut main_col = column![menubar::view(app)].spacing(0);

    // The menu line, only while a menu is open. A right-click menu names
    // what it refers to at the start of the line.
    if app.menu_open() {
        let entries = app.strip_entries();
        let lead = if app.open_menu.is_some() {
            None
        } else {
            context_menu::lead(app)
        };
        main_col = main_col.push(menu::ticker(
            &entries,
            app.menu_highlight(),
            lead.as_deref(),
            app.window_size().width,
        ));
    }

    main_col = main_col.push(tabs::view(app)).push(pathbar::view(app));

    let mut body = row![].spacing(0).height(Length::Fill);
    if app.sidebar_visible() {
        body = body.push(sidebar::view(app));
    }
    body = body.push(grid::view(app));
    main_col = main_col.push(body);

    // Progress of file operations that have lasted long enough to show.
    if app.jobs().iter().any(Job::is_shown) {
        main_col = main_col.push(jobs::strip(app.jobs()));
    }

    if app.statusbar_visible() {
        main_col = main_col.push(status_bar(app));
    }

    main_col.spacing(0).height(Length::Fill).into()
}

/// Height of the menubar row (its buttons plus the bar's own padding).
const MENUBAR_HEIGHT: f32 = 29.0;
/// Height of the menu line beneath it while a menu is open.
const MENU_LINE_HEIGHT: f32 = 31.0;
/// A click lower than this is a click outside the menubar and the menu
/// line, and leaves the menu.
const MENU_AREA_HEIGHT: f32 = MENUBAR_HEIGHT + MENU_LINE_HEIGHT;

/// Bottom bar: status text on the left, selection count on the right.
fn status_bar(app: &App) -> Element<'_, Message> {
    let sel_n = app.selection().len();
    let total = app.visible_indices().len();
    let sel_info = if sel_n > 0 {
        format!("{sel_n} of {total} selected")
    } else {
        String::new()
    };

    container(
        row![
            text(app.status()).size(12).color(Color::from_rgb(0.5, 0.5, 0.5)),
            text(sel_info).size(12).color(Color::from_rgb(0.45, 0.45, 0.5)),
        ]
        .align_y(Alignment::Center)
        .spacing(8),
    )
    .padding([4, 10])
    .style(|_: &Theme| container::Style {
        background: Some(Color::from_rgb(0.12, 0.12, 0.13).into()),
        border: iced::Border {
            color: Color::from_rgb(0.25, 0.25, 0.27),
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    })
    .width(Length::Fill)
    .into()
}

// ---------- Subscription ----------------------------------------------------

pub fn subscription(app: &App) -> Subscription<Message> {
    let dir = app.current_dir.clone();
    let scan_id = app.scan_id;

    // Scan: one-shot per (dir, scan_id). The closure captures the dir at
    // subscription creation time; bumping scan_id drops the old sub and
    // starts a new one with the new dir. Every message is tagged with the
    // dir so update() can drop stale events that were already in flight
    // when the user navigated away.
    let scan_sub = Subscription::run_with_id(
        ("scan", scan_id),
        stream::channel(256, move |mut tx| {
            let dir = dir.clone();
            async move {
                let (vfs_tx, mut vfs_rx) =
                    tokio::sync::mpsc::unbounded_channel::<ScanEvent>();
                let scan_dir = dir.clone();
                tokio::spawn(async move {
                    scan_directory(scan_dir, vfs_tx).await;
                });
                while let Some(event) = vfs_rx.recv().await {
                    // iced's futures::mpsc::Sender uses an async `send`.
                    if tx.send(Message::ScanEvent(scan_id, event)).await.is_err() {
                        break; // UI dropped the receiver — pane closed.
                    }
                }
            }
        }),
    );

    // Watch: same lifecycle as scan — restarts when scan_id bumps.
    let watch_dir = app.current_dir.clone();
    let watch_sub = Subscription::run_with_id(
        ("watch", scan_id),
        stream::channel(64, move |mut tx| {
            let dir = watch_dir.clone();
            async move {
                let (vfs_tx, mut vfs_rx) =
                    tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
                let _watcher = match watch_directory(&dir, vfs_tx) {
                    Ok(w) => w,
                    Err(e) => {
                        log::warn!("watcher failed for {}: {e}", dir.display());
                        return;
                    }
                };
                while let Some(event) = vfs_rx.recv().await {
                    if tx.send(Message::WatchEvent(scan_id, event)).await.is_err() {
                        break;
                    }
                }
            }
        }),
    );

    // Mount polling: every 5 seconds. Cheap (one /proc/mounts read) and
    // catches USB insertions without a udev dependency.
    let mount_sub =
        time::every(Duration::from_secs(5)).map(|_| Message::PollMounts);

    // Global mouse + modifier events for drag-and-drop and
    // modifier-aware clicks.
    let mouse_sub = iced::event::listen_with(mouse_event_filter);

    // Window resize: recomputes the icon-view column count.
    let resize_sub = iced::window::resize_events()
        .map(|(_id, size)| Message::WindowResized(size));

    let mut subs = vec![scan_sub, watch_sub, mount_sub, mouse_sub, resize_sub];

    // Progress readings while any job exists. Only polled while there is
    // something to read, so an idle window gets no wake-ups from this.
    if app.has_jobs() {
        subs.push(
            time::every(Duration::from_millis(120)).map(|_| Message::JobTick),
        );
    }

    Subscription::batch(subs)
}

/// Filter function for the global event subscription. Emits
/// `GlobalMousePressed(pos)` on left-button press, `GlobalRightPressed`
/// on right-button press, `GlobalMouseReleased` on left-button release,
/// `ModsChanged` whenever the keyboard modifier state changes (so mouse
/// clicks can be Ctrl/Shift-modified — iced 0.13's mouse_area doesn't
/// report modifiers itself), and every key press.
///
/// Where the pointer was at the last `CursorMoved` event. The event
/// filter below is a plain function, so this is how it attaches a
/// position to a button press (the press event itself carries none).
static POINTER: std::sync::Mutex<iced::Point> = std::sync::Mutex::new(iced::Point::ORIGIN);

fn mouse_event_filter(
    event: iced::Event,
    _status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    use iced::mouse::Button;
    use iced::Event;
    match event {
        // Tracked silently: emitting a message per pointer movement would
        // rebuild the whole view on every step of the mouse.
        Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
            *POINTER.lock().unwrap() = position;
            None
        }
        Event::Mouse(iced::mouse::Event::ButtonPressed(Button::Left)) => {
            Some(Message::GlobalMousePressed(*POINTER.lock().unwrap()))
        }
        Event::Mouse(iced::mouse::Event::ButtonPressed(Button::Right)) => {
            Some(Message::GlobalRightPressed)
        }
        Event::Mouse(iced::mouse::Event::ButtonReleased(Button::Left)) => {
            Some(Message::GlobalMouseReleased)
        }
        // Every key press, including ones a text input consumed. A
        // focused input swallows Escape (to unfocus), and `on_key_press`
        // would never forward it — leaving dialogs unclosable from the
        // keyboard. `handle_key` acts on captured keys only for Escape;
        // while a dialog is open or the pathbar is being edited it
        // ignores everything else.
        Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, .. }) => {
            Some(Message::KeyPressed(key, modifiers))
        }
        Event::Keyboard(iced::keyboard::Event::ModifiersChanged(m)) => {
            Some(Message::ModsChanged(m))
        }
        _ => None,
    }
}

// ---------- Helpers shared by subviews --------------------------------------

/// Build the small square "icon button" used in the pathbar (up, edit, etc.).
pub(crate) fn icon_button(
    icon: crate::icons::Icon,
    msg: Message,
) -> button::Button<'static, Message> {
    button(icon.widget(14.0))
        .padding(4)
        .style(button::secondary)
        .on_press(msg)
}

/// Default font (no custom font loading yet — keeps the binary smaller).
#[allow(dead_code)]
pub(crate) const DEFAULT_FONT: Font = Font::DEFAULT;

/// Format a `SystemTime` for display in the grid. Returns "?" on failure.
///
/// Thin wrapper around `crate::date::format_date`, which uses Howard
/// Hinnant's `civil_from_days` algorithm for exact leap-year-correct
/// date math without pulling in `chrono`.
pub(crate) fn format_modified(t: Option<std::time::SystemTime>) -> String {
    crate::date::format_date(t)
}

/// Human-readable file size (1.2 KB, 3.4 MB, etc.). Directories report 0.
pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit_idx = 0;
    while value >= 1024.0 && unit_idx < UNITS.len() - 1 {
        value /= 1024.0;
        unit_idx += 1;
    }
    if unit_idx == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{:.1} {}", value, UNITS[unit_idx])
    }
}

// ---------- Tests -----------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_basics() {
        assert!(wildcard_match("*.txt", "notes.txt"));
        assert!(wildcard_match("*.txt", "NOTES.TXT")); // case-insensitive
        assert!(!wildcard_match("*.txt", "notes.md"));
        assert!(wildcard_match("photo??", "photo12"));
        assert!(!wildcard_match("photo??", "photo1"));
        assert!(wildcard_match("*", ".hidden"));
        assert!(wildcard_match("exact", "exact"));
        assert!(!wildcard_match("exact", "exac"));
        assert!(wildcard_match("a*b*c", "aXXXbYYYc"));
        assert!(!wildcard_match("a*b*c", "aXXXb"));
        assert!(wildcard_match("", ""));
        assert!(!wildcard_match("", "x"));
        // Backtracking: greedy * must give back characters.
        assert!(wildcard_match("*ab", "aaab"));
        assert!(wildcard_match("a*b", "ab"));
    }

    /// Removes a test's scratch directory when dropped, however the test
    /// ends — a failing assertion never reaches a tidy-up line at the end.
    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A throwaway App on a scratch directory. Reads the real config and
    /// mount table, writes nothing outside the scratch directory.
    fn test_app() -> (App, PathBuf, Cleanup) {
        let dir = std::env::temp_dir().join(format!(
            "runar-ui-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (App::new(dir.clone()), dir.clone(), Cleanup(dir))
    }

    fn entry(dir: &Path, name: &str, is_dir: bool) -> FileEntry {
        FileEntry {
            path: dir.join(name),
            name: name.to_string(),
            kind: if is_dir {
                EntryKind::Directory
            } else {
                EntryKind::File
            },
            size: 0,
            modified: None,
            accessed: None,
            mode: 0o644,
            readable: true,
            writable: true,
            executable: false,
            mime_type: None,
            hidden: false,
        }
    }

    fn names(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn descending_sort_still_puts_folders_first() {
        let (mut app, dir, _cleanup) = test_app();
        app.entries = vec![
            entry(&dir, "zebra.txt", false),
            entry(&dir, "alpha", true),
            entry(&dir, "beta.txt", false),
        ];
        app.config.prefs.view.sort_by = SortBy::Name;
        app.config.prefs.view.folders_first = true;
        app.config.prefs.view.ascending = false;
        app.apply_sort();
        let order: Vec<&str> = app.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(order, ["alpha", "zebra.txt", "beta.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn selection_follows_its_files_through_a_sort() {
        let (mut app, dir, _cleanup) = test_app();
        app.entries = vec![
            entry(&dir, "b.txt", false),
            entry(&dir, "a.txt", false),
            entry(&dir, "c.txt", false),
        ];
        app.selected = BTreeSet::from([0, 1]); // b.txt and a.txt
        app.cursor = Some(0); // b.txt
        app.config.prefs.view.sort_by = SortBy::Name;
        app.config.prefs.view.ascending = true;
        app.apply_sort();
        assert_eq!(names(&app.selected_paths()), ["a.txt", "b.txt"]);
        assert_eq!(app.cursor, Some(1)); // b.txt, now row 1
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_row_keeps_the_selection_on_the_same_files() {
        let (mut app, dir, _cleanup) = test_app();
        app.entries = vec![
            entry(&dir, "a", false),
            entry(&dir, "b", false),
            entry(&dir, "c", false),
        ];
        app.selected = BTreeSet::from([0, 2]); // a and c
        app.cursor = Some(2); // c
        let _ = handle_watch_event(&mut app, WatchEvent::Removed(dir.join("a")));
        // Index 2 no longer exists and index 0 is now "b" — neither must
        // end up selected.
        assert_eq!(names(&app.selected_paths()), ["c"]);
        assert_eq!(app.cursor, Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn range_selection_skips_hidden_rows() {
        let (mut app, dir, _cleanup) = test_app();
        app.entries = vec![
            entry(&dir, "a", false),
            entry(&dir, ".hidden", false),
            entry(&dir, "b", false),
            entry(&dir, "c", false),
        ];
        app.entries[1].hidden = true;
        app.anchor = Some(0);
        app.selected = BTreeSet::from([0]);

        app.select_range(0, 3);
        assert_eq!(names(&app.selected_paths()), ["a", "b", "c"]);

        // Backwards too.
        app.selected.clear();
        app.select_range(3, 0);
        assert_eq!(names(&app.selected_paths()), ["a", "b", "c"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tabs_each_keep_their_folder_history_and_selection() {
        let (mut app, dir, _cleanup) = test_app();
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();

        // The first tab has gone somewhere and come back, so it has a
        // history, and a file in it is selected with the cursor on it.
        app.navigate(other.clone());
        app.navigate(dir.clone());
        assert!(app.can_go_back());
        app.entries = vec![entry(&dir, "a.txt", false), entry(&dir, "b.txt", false)];
        app.selected = BTreeSet::from([1]);
        app.cursor = Some(1);

        // A second tab opens beside the first, on another folder, empty.
        app.open_tab(other.clone(), 0);
        assert_eq!(app.tab_count(), 2);
        assert_eq!(app.active_tab(), 1);
        assert_eq!(app.current_dir(), other.as_path());
        assert!(app.selected.is_empty());
        assert!(!app.can_go_back());

        // Back in the first tab, its selection, cursor and history are
        // what they were.
        app.activate_tab(0, true);
        assert_eq!(app.active_tab(), 0);
        assert_eq!(app.current_dir(), dir.as_path());
        assert_eq!(app.pending_reselect, vec![dir.join("b.txt")]);
        assert_eq!(app.pending_cursor, Some(dir.join("b.txt")));
        assert!(app.can_go_back());
        assert!(app.selected.is_empty(), "the listing has to arrive first");

        // Closing the active tab moves to the tab on its right…
        assert!(app.close_tab(0));
        assert_eq!(app.active_tab(), 0);
        assert_eq!(app.current_dir(), other.as_path());
        // …and closing the last one says so (the caller closes the window).
        assert!(!app.close_tab(0));
        assert_eq!(app.tab_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_a_tab_left_of_the_active_one_keeps_the_view() {
        let (mut app, dir, _cleanup) = test_app();
        app.open_tab(dir.join("two"), 0);
        app.open_tab(dir.join("three"), 1);
        assert_eq!(app.active_tab(), 2);

        assert!(app.close_tab(0));
        assert_eq!(app.active_tab(), 1);
        assert_eq!(app.current_dir(), dir.join("three"));
        assert_eq!(app.tab_count(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_titles_tell_duplicate_folder_names_apart() {
        let (mut app, dir, _cleanup) = test_app();
        let a = dir.join("one/src");
        let b = dir.join("two/src");
        for d in [&a, &b] {
            std::fs::create_dir_all(d).unwrap();
        }
        app.open_tab(a, 0);
        app.open_tab(b, 1);
        let titles = app.tab_titles();
        assert_eq!(titles[1], "one/src");
        assert_eq!(titles[2], "two/src");
        // A name only one tab has stays bare.
        assert_eq!(titles[0], dir.file_name().unwrap().to_string_lossy());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arrow_keys_walk_the_menu_line() {
        let (mut app, _dir, _cleanup) = test_app();
        app.open_menu = Some(MenuKind::View);
        assert_eq!(app.menu_highlight(), None);

        // First press lands on the first entry…
        step_highlight(&mut app, 1);
        assert_eq!(app.menu_highlight(), Some(0));
        // …the next on the one after it, stepping over the separator…
        step_highlight(&mut app, 1);
        assert_eq!(app.menu_highlight(), Some(2));
        // …and left goes back, then wraps round to the end.
        step_highlight(&mut app, -1);
        assert_eq!(app.menu_highlight(), Some(0));
        step_highlight(&mut app, -1);
        let last = app.strip_entries().len() - 1;
        assert_eq!(app.menu_highlight(), Some(last));

        // Home / End jump.
        jump_highlight(&mut app, false);
        assert_eq!(app.menu_highlight(), Some(0));
        jump_highlight(&mut app, true);
        assert_eq!(app.menu_highlight(), Some(last));

        // Up/Down step between the menubar's menus and start at their
        // first entry.
        step_menu(&mut app, 1);
        assert_eq!(app.open_menu(), Some(MenuKind::Go));
        assert_eq!(app.menu_highlight(), Some(0));
        // Three menus back from Go wraps round to File.
        step_menu(&mut app, -3);
        assert_eq!(app.open_menu(), Some(MenuKind::File));
        assert_eq!(app.menu_highlight(), Some(0));
    }

    #[test]
    fn highlight_skips_grayed_entries() {
        let (mut app, _dir, _cleanup) = test_app();
        // Nothing selected and an empty clipboard: several File entries
        // are grayed out and must be stepped over.
        app.open_menu = Some(MenuKind::File);
        jump_highlight(&mut app, true);
        let entries = app.strip_entries();
        let stop = app.menu_highlight().unwrap();
        assert!(!entries[stop].disabled && !entries[stop].is_separator);
        // "Close Tab" is grayed (one tab) but "Close Window" after it is not.
        assert!(entries[stop - 1].disabled);
        assert_eq!(entries[stop].label, "Close Window");
    }

    #[test]
    fn menu_line_closes_on_a_click_below_it() {
        let (mut app, _dir, _cleanup) = test_app();
        app.open_menu = Some(MenuKind::File);

        // A click inside the menubar or on the menu line stays.
        let _ = update(&mut app, Message::GlobalMousePressed(iced::Point::new(40.0, 10.0)));
        assert!(app.menu_open());
        let _ = update(
            &mut app,
            Message::GlobalMousePressed(iced::Point::new(40.0, MENU_AREA_HEIGHT - 1.0)),
        );
        assert!(app.menu_open());
        // One lower down leaves the menu.
        let _ = update(&mut app, Message::GlobalMousePressed(iced::Point::new(400.0, 300.0)));
        assert!(!app.menu_open());
    }

    #[test]
    fn right_click_menu_is_not_closed_by_its_own_click() {
        let (mut app, dir, _cleanup) = test_app();
        app.entries = vec![entry(&dir, "a.txt", false)];

        // The widget's message opens the menu…
        let _ = update(&mut app, Message::EntryRightClicked(0));
        assert_eq!(app.context_menu(), Some(ContextMenu::Row(0)));
        // …and the click's own message, arriving after it, leaves it open.
        let _ = update(&mut app, Message::GlobalRightPressed);
        assert_eq!(app.context_menu(), Some(ContextMenu::Row(0)));
        // A second right-click elsewhere is a click outside: it closes.
        let _ = update(&mut app, Message::GlobalRightPressed);
        assert!(!app.menu_open());
    }

    #[test]
    fn new_item_name_validation() {
        let (app, dir, _cleanup) = test_app();
        std::fs::write(dir.join("taken.txt"), b"x").unwrap();
        assert!(check_new_item_name(&dir, "fresh.txt", "folder").is_ok());
        assert!(check_new_item_name(&dir, "", "folder").is_err());
        assert!(check_new_item_name(&dir, "a/b", "folder").is_err());
        assert!(check_new_item_name(&dir, "..", "folder").is_err());
        assert!(check_new_item_name(&dir, "taken.txt", "folder").is_err());
        let _ = std::fs::remove_dir_all(&dir);
        // (app only exists to mirror real usage; nothing else to assert)
        drop(app);
    }

    #[test]
    fn default_pattern_prefers_extension() {
        assert_eq!(default_pattern_for(Path::new("/tmp/x.md")), "md");
        assert_eq!(default_pattern_for(Path::new("/tmp/Makefile")), "Makefile");
        // Files with unknown extension fall back to MIME then name —
        // Makefile has no extension, mime_guess gives nothing, so name.
    }

    #[test]
    fn validate_names() {
        assert!(validate_new_name("ok.txt", Path::new("/tmp/ok.txt")).is_ok());
        assert!(validate_new_name("", Path::new("/tmp/x")).is_err());
        assert!(validate_new_name("a/b", Path::new("/tmp/x")).is_err());
        assert!(validate_new_name("..", Path::new("/tmp/x")).is_err());
    }

    // ---- Ported from the 2026-07/08 MASTERSONGIT line -------------------

    #[test]
    fn expand_tilde_expands_home_prefix() {
        match std::env::var("HOME") {
            Ok(home) => {
                assert_eq!(expand_tilde("~"), home);
                assert_eq!(expand_tilde("~/Downloads"), format!("{home}/Downloads"));
                // Non-tilde and ~user forms pass through untouched.
                assert_eq!(expand_tilde("/etc"), "/etc");
                assert_eq!(expand_tilde("~other/x"), "~other/x");
                assert_eq!(expand_tilde("relative/path"), "relative/path");
            }
            Err(_) => assert_eq!(expand_tilde("~/Downloads"), "~/Downloads"),
        }
    }

    #[test]
    fn pathbar_submit_trims_whitespace_and_expands_tilde() {
        let (mut app, dir, _c) = test_app();
        let _ = update(&mut app, Message::PathBarEdit(format!("  {}  ", dir.display())));
        let _ = update(&mut app, Message::PathBarSubmit);
        assert_eq!(app.current_dir, dir);
        assert!(!app.pathbar_editing);

        if let Ok(home) = std::env::var("HOME") {
            if Path::new(&home).is_dir() {
                let _ = update(&mut app, Message::PathBarEdit("~".into()));
                let _ = update(&mut app, Message::PathBarSubmit);
                assert_eq!(app.current_dir, PathBuf::from(&home));
            }
        }
    }

    #[test]
    fn pathbar_submit_empty_or_missing_path_stays_put() {
        let (mut app, dir, _c) = test_app();
        let _ = update(&mut app, Message::PathBarEdit("   ".into()));
        let _ = update(&mut app, Message::PathBarSubmit);
        assert_eq!(app.current_dir, dir);
        assert!(!app.pathbar_editing);

        let bogus = dir.join("does-not-exist");
        let _ = update(&mut app, Message::PathBarEdit(bogus.display().to_string()));
        let _ = update(&mut app, Message::PathBarSubmit);
        assert!(app.status.contains("no such directory"), "status: {}", app.status);
        assert_eq!(app.current_dir, dir);
    }

    #[test]
    fn ctrl_r_reloads_current_directory() {
        use iced::keyboard::{Key, Modifiers};
        let (mut app, _dir, _c) = test_app();
        let before = app.scan_id;
        let _ = update(
            &mut app,
            Message::KeyPressed(Key::Character("r".into()), Modifiers::CTRL),
        );
        assert_ne!(app.scan_id, before, "Ctrl+R must start a new scan");
    }

    #[test]
    fn drag_hover_exit_is_guarded_by_row_index() {
        let (mut app, dir, _c) = test_app();
        app.drag_source = Some(dir.join("proj"));
        // Enter bookmark 1, then the (out-of-order) exit of bookmark 0
        // arrives — the hover on 1 must survive.
        let _ = update(&mut app, Message::DragEnteredBookmark(1));
        let _ = update(&mut app, Message::DragExitedBookmark(0));
        assert_eq!(app.drag_hover_bookmark, Some(1));
        let _ = update(&mut app, Message::DragExitedBookmark(1));
        assert_eq!(app.drag_hover_bookmark, None);
    }

    #[test]
    fn entry_gone_drops_a_listed_row_only() {
        let (mut app, dir, _c) = test_app();
        app.entries = vec![entry(&dir, "a.txt", false), entry(&dir, "b.txt", false)];
        let _ = update(&mut app, Message::EntryGone(dir.join("a.txt")));
        let names: Vec<_> = app.entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, vec!["b.txt".to_string()]);
        // Unknown paths are ignored.
        let _ = update(&mut app, Message::EntryGone(dir.join("zzz")));
        assert_eq!(app.entries.len(), 1);
    }

    #[test]
    fn upsert_replaces_existing_entry_and_keeps_selection() {
        let (mut app, dir, _c) = test_app();
        app.entries = vec![entry(&dir, "b.txt", false), entry(&dir, "c.txt", false)];
        app.selected.insert(1); // c.txt
        app.cursor = Some(1);

        // New file sorts before the selection: the highlight follows c.txt.
        let _ = update(&mut app, Message::UpsertEntry(entry(&dir, "a.txt", false)));
        assert_eq!(names(&app.entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>()),
                   ["a.txt", "b.txt", "c.txt"]);
        assert!(app.selected.contains(&2));
        assert_eq!(app.cursor, Some(2));

        // Upserting the same path again replaces it, never duplicates.
        let mut again = entry(&dir, "a.txt", false);
        again.size = 99;
        let _ = update(&mut app, Message::UpsertEntry(again));
        assert_eq!(app.entries.len(), 3);
        assert_eq!(app.entries[0].size, 99);

        // An entry from another directory (stat finished after navigating
        // away) is ignored.
        let _ = update(&mut app, Message::UpsertEntry(entry(Path::new("/elsewhere"), "x", false)));
        assert_eq!(app.entries.len(), 3);
    }

    #[test]
    fn watch_events_ignore_paths_outside_current_dir() {
        let (mut app, dir, _c) = test_app();
        app.entries = vec![entry(&dir, "a", false)];
        let outside = PathBuf::from("/tmp/runar-elsewhere/a");
        let _ = handle_watch_event(&mut app, WatchEvent::Removed(outside.clone()));
        assert_eq!(app.entries.len(), 1);
        let _ = handle_watch_event(&mut app, WatchEvent::Modified(outside));
        assert_eq!(app.entries.len(), 1);
    }

    #[test]
    fn watch_rename_in_place_keeps_selection() {
        let (mut app, dir, _c) = test_app();
        app.entries = vec![entry(&dir, "a", false), entry(&dir, "b", false)];
        app.selected.insert(0);
        app.cursor = Some(0);
        let _ = handle_watch_event(
            &mut app,
            WatchEvent::Renamed { from: dir.join("a"), to: dir.join("z") },
        );
        assert_eq!(app.entries[0].name, "z");
        assert!(app.selected.contains(&0));
    }
}
