//! Modal dialogs — Properties, Rename, New Folder / New File, Open With,
//! Preferences, Keyboard Shortcuts, Edit Bookmarks, Select by Pattern,
//! confirmations, and the template picker.
//!
//! iced 0.13 has no native modal, so (like the About dialog) each dialog
//! is a full-window dimmed overlay with a centered panel. Dialogs with
//! text inputs do NOT close on outside clicks — a stray click while
//! typing shouldn't destroy your input; Escape / Cancel / submit close
//! them. Non-input dialogs close on outside click as well.

use super::Message;
use crate::icons::Icon;
use iced::widget::{button, checkbox, column, container, row, scrollable, text, text_input, Space};
use iced::{Alignment, Color, Element, Length};
use std::path::PathBuf;
use std::time::SystemTime;

/// Which dialog is open (if any). Owned by `App.dialog`.
#[derive(Debug, Clone)]
pub enum Dialog {
    /// Properties for one path (full detail) or many (aggregate).
    Properties {
        targets: Vec<PathBuf>,
        /// Pre-statted single-target details. `None` for multi-selection.
        single: Option<PropSingle>,
        /// Async-computed (bytes, item count): a single folder's
        /// contents, or the whole multi-selection. `None` while computing.
        stats: Option<(u64, usize)>,
        /// Permission bits being edited; `None` = unmodified. Only for
        /// single targets.
        mode_draft: Option<u32>,
    },
    Rename { path: PathBuf, original: String },
    NewFolder,
    NewFile,
    OpenWith { path: PathBuf },
    Shortcuts,
    Preferences,
    EditBookmarks,
    RenameBookmark { index: usize },
    SelectPattern,
    Confirm { kind: ConfirmKind },
    Templates { items: Vec<(String, PathBuf)> },
}

/// What a confirmation dialog will do when accepted.
#[derive(Debug, Clone)]
pub enum ConfirmKind {
    /// Move to trash.
    Trash(Vec<PathBuf>),
    /// Permanently delete.
    Delete(Vec<PathBuf>),
    /// Empty the whole trash. Carries the item count shown when asked.
    EmptyTrash { count: usize },
}

/// Snapshot of one target's metadata, taken when the Properties dialog
/// opens (sync stat in `update`, never in `view`).
#[derive(Debug, Clone)]
pub struct PropSingle {
    pub name: String,
    pub kind_label: String,
    pub location: PathBuf,
    pub size: u64,
    pub is_dir: bool,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub mode: u32,
    pub mime: Option<String>,
    /// For symlinks: where the link points.
    pub link_target: Option<PathBuf>,
}

/// Shared text-input id for the dialog's primary input, so `update` can
/// focus it when a dialog opens.
pub fn input_id() -> iced::widget::text_input::Id {
    iced::widget::text_input::Id::new("dialog-input")
}

/// Second input (Open With command / terminal preference).
pub fn input2_id() -> iced::widget::text_input::Id {
    iced::widget::text_input::Id::new("dialog-input-2")
}

// --- Public view --------------------------------------------------------------

/// Render the open dialog as a full-window overlay.
pub fn view<'a>(app: &'a super::App, dialog: &'a Dialog) -> Element<'a, Message> {
    let (title, body, width, close_on_outside): (String, Element<Message>, u16, bool) = match dialog {
        Dialog::Properties {
            targets,
            single,
            stats,
            mode_draft,
        } => properties_body(targets, single, stats, *mode_draft),

        Dialog::Rename { original, .. } => (
            "Rename".into(),
            rename_body(app, original),
            420,
            false,
        ),

        Dialog::NewFolder => (
            "New Folder".into(),
            simple_input_body(app, "folder name…", "Create Folder"),
            420,
            false,
        ),

        Dialog::NewFile => (
            "New File".into(),
            simple_input_body(app, "file name…", "Create File"),
            420,
            false,
        ),

        Dialog::OpenWith { path } => (
            "Open With".into(),
            open_with_body(app, path),
            480,
            false,
        ),

        Dialog::Shortcuts => ("Keyboard Shortcuts".into(), shortcuts_body(), 560, true),

        Dialog::Preferences => ("Preferences".into(), preferences_body(app), 520, false),

        Dialog::EditBookmarks => ("Edit Bookmarks".into(), edit_bookmarks_body(app), 560, true),

        Dialog::RenameBookmark { index } => (
            "Rename Bookmark".into(),
            rename_bookmark_body(app, *index),
            420,
            false,
        ),

        Dialog::SelectPattern => (
            "Select by Pattern".into(),
            select_pattern_body(app),
            420,
            false,
        ),

        Dialog::Confirm { kind } => (
            "Confirm".into(),
            confirm_body(kind),
            440,
            false,
        ),

        Dialog::Templates { items } => (
            "New from Template".into(),
            templates_body(items),
            440,
            true,
        ),
    };

    let mut content = column![
        text(title)
            .size(16)
            .font(iced::Font {
                weight: iced::font::Weight::Bold,
                ..iced::Font::DEFAULT
            })
            .color(Color::from_rgb(0.95, 0.95, 0.95)),
    ]
    .spacing(6)
    .width(Length::Fill);

    // Validation problems ("name already exists", …) are shown here: the
    // dialog covers the whole window, so the status bar can't be read
    // while it's open.
    if let Some(error) = app.dialog_error() {
        content = content.push(
            text(error.to_string())
                .size(12)
                .color(Color::from_rgb(0.96, 0.5, 0.5))
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::Word),
        );
    }
    let content = content.push(Space::new(0, 12)).push(body);

    // The panel hugs its content; past max_height the scrollable takes
    // over. (A Fill-height scrollable stretched every dialog to the cap.)
    let panel = container(
        scrollable(content)
            .width(Length::Fill)
            .height(Length::Shrink),
    )
    .width(width)
    .max_height(600)
        .padding([20, 24])
        .style(|_: &iced::Theme| container::Style {
            background: Some(Color::from_rgb(0.13, 0.13, 0.15).into()),
            border: iced::Border {
                color: Color::from_rgb(0.32, 0.32, 0.36),
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        });

    let centered = container(panel)
        .center(Length::Fill)
        .style(|_: &iced::Theme| container::Style {
            background: Some(Color::from_rgba(0.0, 0.0, 0.0, 0.6).into()),
            ..Default::default()
        });

    if close_on_outside {
        // The dimmed background is itself a button: clicking outside the
        // panel closes the dialog. Interactive children consume their own
        // clicks first.
        button(centered)
            .padding(0)
            .style(|_t: &iced::Theme, _s: button::Status| button::Style {
                background: Some(Color::TRANSPARENT.into()),
                border: iced::Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .on_press(Message::CloseDialog)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    } else {
        container(centered)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

// --- Shared pieces ------------------------------------------------------------

fn label(s: &str) -> iced::widget::Text<'static> {
    text(s.to_string())
        .size(11)
        .color(Color::from_rgb(0.55, 0.55, 0.6))
}

fn value(s: &str) -> iced::widget::Text<'static> {
    text(s.to_string())
        .size(13)
        .color(Color::from_rgb(0.92, 0.92, 0.93))
}

fn field(name: &str, val: &str) -> Element<'static, Message> {
    row![label(name), Space::new(Length::Fill, 0), value(val)]
        .align_y(Alignment::Center)
        .spacing(8)
        .into()
}

fn primary_btn(label: &str, msg: Message) -> button::Button<'static, Message> {
    button(text(label.to_string()).size(13))
        .padding([6, 16])
        .style(button::primary)
        .on_press(msg)
}

fn secondary_btn(label: &str, msg: Message) -> button::Button<'static, Message> {
    button(text(label.to_string()).size(13))
        .padding([6, 16])
        .style(button::secondary)
        .on_press(msg)
}

fn danger_btn(label: &str, msg: Message) -> button::Button<'static, Message> {
    button(text(label.to_string()).size(13))
        .padding([6, 16])
        .style(move |theme: &iced::Theme, status: button::Status| {
            let mut style = button::secondary(theme, status);
            style.background = Some(Color::from_rgb(0.70, 0.22, 0.22).into());
            style
        })
        .on_press(msg)
}

/// The dialog's primary text input bound to `app.dialog_input()`.
fn main_input<'a>(app: &'a super::App, placeholder: &'a str) -> text_input::TextInput<'a, Message> {
    text_input(placeholder, app.dialog_input())
        .on_input(Message::DialogInput)
        .on_submit(Message::DialogSubmitted)
        .size(14)
        .id(input_id())
}

/// OK/Cancel button row for simple dialogs.
fn ok_cancel(ok_label: &str) -> Element<'static, Message> {
    row![
        Space::new(Length::Fill, 0),
        secondary_btn("Cancel", Message::CloseDialog),
        primary_btn(ok_label, Message::DialogSubmitted),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

// --- Properties ----------------------------------------------------------------

fn properties_body<'a>(
    targets: &'a [PathBuf],
    single: &'a Option<PropSingle>,
    stats: &'a Option<(u64, usize)>,
    mode_draft: Option<u32>,
) -> (String, Element<'a, Message>, u16, bool) {
    let Some(p) = single else {
        // Multi-selection aggregate. Folder sizes arrive asynchronously
        // through the same `stats` slot the single-folder case uses.
        let targets_n = targets.len();
        let location = common_parent(targets);
        let contents = match stats {
            Some((bytes, count)) => {
                format!("{count} items, {}", super::format_size(*bytes))
            }
            None => "computing…".to_string(),
        };
        let body = column![
            field("Selection", &format!("{targets_n} items")),
            field("Location", &location),
            field("Total contents", &contents),
            Space::new(0, 12),
            secondary_btn("Close", Message::CloseDialog),
        ]
        .spacing(8);
        return ("Properties".into(), body.into(), 440, true);
    };

    let mut general = column![].spacing(8);
    general = general.push(field("Name", &p.name));
    general = general.push(field("Kind", &p.kind_label));
    if let Some(m) = &p.mime {
        general = general.push(field("MIME type", m));
    }
    general = general.push(field("Location", &p.location.display().to_string()));
    if let Some(t) = &p.link_target {
        general = general.push(field("Link target", &t.display().to_string()));
    }
    if p.is_dir {
        match stats {
            Some((bytes, count)) => {
                general = general.push(field(
                    "Contents",
                    &format!("{count} items, {}", super::format_size(*bytes)),
                ));
            }
            None => {
                general = general.push(value("computing size…"));
            }
        }
    } else {
        general = general.push(field("Size", &super::format_size(p.size)));
    }
    general = general.push(field(
        "Modified",
        &crate::date::format_datetime(p.modified),
    ));
    general = general.push(field(
        "Accessed",
        &crate::date::format_datetime(p.accessed),
    ));

    let mode = mode_draft.unwrap_or(p.mode);
    let mut perms = column![].spacing(6);
    perms = perms.push(label("Permissions"));
    perms = perms.push(permission_table(mode, p.is_dir));

    let symbolic = symbolic_mode(mode, p.is_dir);
    let octal = format!("{:o}", mode & 0o777);
    perms = perms.push(field("Mode", &format!("{symbolic}  ({octal})")));

    let mut body = column![].spacing(10);
    body = body.push(general);
    body = body.push(separator_line());
    body = body.push(perms);
    if mode_draft.is_some() && mode_draft != Some(p.mode) {
        body = body.push(row![
            Space::new(Length::Fill, 0),
            secondary_btn("Reset", Message::PermReset),
            primary_btn("Apply Permissions", Message::PermApply),
        ]
        .spacing(8));
    }
    body = body.push(row![
        Space::new(Length::Fill, 0),
        secondary_btn("Close", Message::CloseDialog),
    ]
    .spacing(8));

    (
        format!("Properties — {}", p.name),
        body.into(),
        480,
        true,
    )
}

/// Display label for where a multi-selection lives: the shared parent
/// folder, or a dash when the targets are spread over several.
fn common_parent(targets: &[PathBuf]) -> String {
    let Some(first) = targets.first().and_then(|t| t.parent().map(|p| p.to_path_buf())) else {
        return "—".into();
    };
    if targets.iter().all(|t| t.parent() == Some(first.as_path())) {
        first.display().to_string()
    } else {
        "—".into()
    }
}

/// The 3×4 owner/group/other × read/write/execute checkbox table.
fn permission_table(mode: u32, _is_dir: bool) -> Element<'static, Message> {
    const ROWS: [(&str, u32, u32, u32); 3] = [
        ("Owner", 0o400, 0o200, 0o100),
        ("Group", 0o040, 0o020, 0o010),
        ("Others", 0o004, 0o002, 0o001),
    ];

    let header = row![
        text("").size(12).width(Length::Fixed(64.0)),
        label("Read").size(12).width(Length::Fixed(80.0)),
        label("Write").size(12).width(Length::Fixed(80.0)),
        label("Execute").size(12),
    ]
    .spacing(4);

    let mut col = column![].spacing(4);
    col = col.push(header);

    for (row_name, rb, wb, xb) in ROWS {
        let r = row![
            value(row_name).width(Length::Fixed(64.0)),
            checkbox("", mode & rb != 0).on_toggle(move |_| Message::PermToggle(rb))
                .width(Length::Fixed(80.0)),
            checkbox("", mode & wb != 0).on_toggle(move |_| Message::PermToggle(wb))
                .width(Length::Fixed(80.0)),
            checkbox("", mode & xb != 0).on_toggle(move |_| Message::PermToggle(xb)),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        col = col.push(r);
    }
    col.into()
}

/// `-rw-r--r--` style representation.
fn symbolic_mode(mode: u32, is_dir: bool) -> String {
    let mut s = String::new();
    s.push(if is_dir { 'd' } else { '-' });
    for (r, w, x) in [(0o400, 0o200, 0o100), (0o040, 0o020, 0o010), (0o004, 0o002, 0o001)] {
        s.push(if mode & r != 0 { 'r' } else { '-' });
        s.push(if mode & w != 0 { 'w' } else { '-' });
        s.push(if mode & x != 0 { 'x' } else { '-' });
    }
    s
}

fn separator_line() -> Element<'static, Message> {
    container(Space::new(Length::Fill, 1))
        .padding([4, 0])
        .style(|_: &iced::Theme| container::Style {
            background: Some(Color::from_rgb(0.28, 0.28, 0.32).into()),
            ..Default::default()
        })
        .into()
}

// --- Rename / New Folder / New File ---------------------------------------------

fn rename_body<'a>(app: &'a super::App, original: &'a str) -> Element<'a, Message> {
    column![
        field("Current name", original),
        main_input(app, "new name…"),
        Space::new(0, 4),
        ok_cancel("Rename"),
    ]
    .spacing(10)
    .into()
}

fn simple_input_body<'a>(
    app: &'a super::App,
    placeholder: &'a str,
    ok_label: &str,
) -> Element<'a, Message> {
    column![main_input(app, placeholder), ok_cancel(ok_label)].spacing(10).into()
}

// --- Open With -------------------------------------------------------------------

fn open_with_body<'a>(app: &'a super::App, path: &'a std::path::Path) -> Element<'a, Message> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cmd_input = text_input("command, e.g. vim {}", app.dialog_input2())
        .on_input(Message::DialogInput2)
        .on_submit(Message::DialogSubmitted)
        .size(14)
        .id(input2_id());

    column![
        field("File", &name),
        label("Command — each {} is replaced with the file's path"),
        cmd_input,
        checkbox(
            "Remember this command for files of this type",
            app.dialog_check(),
        )
        .on_toggle(Message::DialogCheck),
        Space::new(0, 4),
        ok_cancel("Open"),
    ]
    .spacing(10)
    .into()
}

// --- Shortcuts --------------------------------------------------------------------

/// (shortcut, description) pairs shown in the Shortcuts dialog and kept
/// in sync with `handle_key` in ui/mod.rs.
pub const SHORTCUTS: &[(&str, &str)] = &[
    ("Enter / L", "Open selection (Shift+Enter: enter AppDir as folder)"),
    ("F10", "Open the File menu from the keyboard"),
    ("Shift+F10", "Open the right-click menu for the selection"),
    ("Left / Right, Home / End", "Move along the open menu line"),
    ("Up / Down", "Previous / next menubar menu"),
    ("Enter (in a menu)", "Pick the highlighted entry"),
    ("Ctrl+T", "New tab"),
    ("Ctrl+W", "Close tab (the window when it is the last tab)"),
    ("Ctrl+Tab / Ctrl+Shift+Tab", "Next tab / previous tab"),
    ("Arrow Up/Down, J/K", "Move selection (Shift+arrows: extend selection)"),
    ("H / Backspace / Alt+Up", "Go to parent folder"),
    ("Alt+Left / Alt+Right", "Go back / forward"),
    ("Alt+Home", "Go to home folder"),
    ("/ or Ctrl+L", "Edit location"),
    ("Ctrl+R", "Reload current folder"),
    ("Ctrl+H", "Show/hide hidden files"),
    ("Ctrl+1 / Ctrl+2", "Icon view / detailed list"),
    ("Ctrl+= / Ctrl+- / Ctrl+0", "Zoom in / out / reset"),
    ("Ctrl+X / Ctrl+C / Ctrl+V", "Cut / copy / paste"),
    ("Ctrl+A / Ctrl+I", "Select all / invert selection"),
    ("Ctrl+S", "Select by pattern"),
    ("F2", "Rename selection"),
    ("Delete / Shift+Delete", "Move to trash / delete permanently"),
    ("Alt+Enter", "Properties"),
    ("Ctrl+Z / Ctrl+Shift+Z", "Undo / redo"),
    ("Ctrl+Shift+N / Ctrl+Alt+N", "New folder / new file"),
    ("Ctrl+Shift+T", "Open terminal here"),
    ("Ctrl+D", "Bookmark current folder"),
    ("Ctrl+N", "New window"),
    ("Ctrl+Shift+W / Ctrl+Q", "Close window / quit"),
    ("F9", "Show/hide sidebar"),
    ("F1", "Keyboard shortcuts"),
    ("Escape", "Close dialog / menu / location edit"),
];

fn shortcuts_body() -> Element<'static, Message> {
    let mut col = column![].spacing(4);
    for (key, desc) in SHORTCUTS {
        col = col.push(
            row![
                value(key).width(Length::Fixed(200.0)),
                text(desc.to_string())
                    .size(12)
                    .color(Color::from_rgb(0.75, 0.75, 0.78)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }
    col = col.push(Space::new(0, 8));
    col = col.push(row![
        Space::new(Length::Fill, 0),
        secondary_btn("Close", Message::CloseDialog),
    ]);
    col.into()
}

// --- Preferences --------------------------------------------------------------------

fn preferences_body<'a>(app: &'a super::App) -> Element<'a, Message> {
    let v = &app.config().prefs.view;

    let mut col = column![].spacing(10);
    col = col.push(label("View"));
    col = col.push(
        checkbox("Show hidden files", app.show_hidden())
            .on_toggle(|_| Message::ToggleHiddenFiles),
    );
    col = col.push(
        checkbox("Folders before files", v.folders_first)
            .on_toggle(|_| Message::ToggleFoldersFirst),
    );
    col = col.push(
        checkbox("Sort ascending", v.ascending)
            .on_toggle(|_| Message::ToggleSortDirection),
    );
    col = col.push(row![
        label("Sort by:"),
        Space::new(Length::Fill, 0),
        sort_cycle_btn(v.sort_by),
    ]
    .spacing(8));
    col = col.push(row![
        label("Default view:"),
        Space::new(Length::Fill, 0),
        view_cycle_btn(v.mode),
    ]
    .spacing(8));

    col = col.push(separator_line());
    col = col.push(label("Behavior"));
    col = col.push(
        checkbox(
            "Confirm before moving files to the trash",
            app.config().prefs.behavior.confirm_delete,
        )
        .on_toggle(|_| Message::ToggleConfirmDelete),
    );

    col = col.push(separator_line());
    col = col.push(label("Terminal"));
    col = col.push(
        text_input("terminal command, or \"auto\"", app.dialog_input2())
            .on_input(Message::DialogInput2)
            .size(14)
            .id(input2_id()),
    );
    col = col.push(label(
        "\"auto\" uses $TERMINAL, else rs-mrxvt, mrxvt, urxvt, ghostty, …",
    ));

    col = col.push(Space::new(0, 6));
    col = col.push(row![
        Space::new(Length::Fill, 0),
        secondary_btn("Close", Message::CloseDialog),
    ]);
    col.into()
}

/// Button that cycles Name → Size → Type → Modified → Name.
fn sort_cycle_btn(cur: crate::config::prefs::SortBy) -> button::Button<'static, Message> {
    let next = match cur {
        crate::config::prefs::SortBy::Name => crate::config::prefs::SortBy::Size,
        crate::config::prefs::SortBy::Size => crate::config::prefs::SortBy::Type,
        crate::config::prefs::SortBy::Type => crate::config::prefs::SortBy::Modified,
        crate::config::prefs::SortBy::Modified => crate::config::prefs::SortBy::Name,
    };
    secondary_btn(&format!("{} >", cur.label()), Message::SetSortBy(next))
}

/// Button that cycles Icons → Detailed → Icons.
fn view_cycle_btn(cur: crate::config::prefs::ViewMode) -> button::Button<'static, Message> {
    let next = match cur {
        crate::config::prefs::ViewMode::Icons => crate::config::prefs::ViewMode::Detailed,
        crate::config::prefs::ViewMode::Detailed => crate::config::prefs::ViewMode::Icons,
    };
    secondary_btn(&format!("{} >", cur.label()), Message::SetViewMode(next))
}

// --- Edit Bookmarks --------------------------------------------------------------------

fn edit_bookmarks_body<'a>(app: &'a super::App) -> Element<'a, Message> {
    let bookmarks = app.bookmarks();
    let mut col = column![].spacing(4);

    if bookmarks.is_empty() {
        col = col.push(value("(no bookmarks yet — Ctrl+D adds the current folder)"));
    }

    for (idx, entry) in bookmarks.iter().enumerate() {
        let shown = entry
            .label
            .clone()
            .unwrap_or_else(|| {
                entry
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
                    .unwrap_or_default()
            });
        let path_s = entry.path.display().to_string();

        let r = row![
            Icon::Bookmark.widget(14.0),
            column![value(&shown), label(&path_s)].spacing(0),
            Space::new(Length::Fill, 0),
            small_btn("Up", Message::BookmarkMove(idx, -1)),
            small_btn("Down", Message::BookmarkMove(idx, 1)),
            small_btn("Rename", Message::BookmarkRenameDialog(idx)),
            small_btn("Remove", Message::BookmarkRemove(idx)),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        col = col.push(r);
    }

    col = col.push(Space::new(0, 8));
    col = col.push(row![
        secondary_btn("Add Current Folder", Message::AddBookmarkFor(PathBuf::from(
            app.current_dir()
        ))),
        Space::new(Length::Fill, 0),
        secondary_btn("Close", Message::CloseDialog),
    ]);
    col.into()
}

fn small_btn(label: &str, msg: Message) -> button::Button<'static, Message> {
    button(text(label.to_string()).size(12))
        .padding([3, 8])
        .style(button::secondary)
        .on_press(msg)
}

fn rename_bookmark_body<'a>(app: &'a super::App, index: usize) -> Element<'a, Message> {
    let current = app
        .bookmarks()
        .get(index)
        .map(|e| {
            e.label
                .clone()
                .or_else(|| {
                    e.path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_default()
        })
        .unwrap_or_default();
    column![
        field("Bookmark label", &current),
        main_input(app, "label…"),
        Space::new(0, 4),
        ok_cancel("Rename"),
    ]
    .spacing(10)
    .into()
}

// --- Select by Pattern --------------------------------------------------------------------

fn select_pattern_body<'a>(app: &'a super::App) -> Element<'a, Message> {
    column![
        label("Wildcards: * (any run), ? (any single char) — e.g. *.txt, photo??"),
        main_input(app, "pattern…"),
        Space::new(0, 4),
        ok_cancel("Select"),
    ]
    .spacing(10)
    .into()
}

// --- Confirmations --------------------------------------------------------------------

fn confirm_body(kind: &ConfirmKind) -> Element<'static, Message> {
    let (question, action_label, action, danger): (
        String,
        &str,
        Message,
        bool,
    ) = match kind {
        ConfirmKind::Trash(paths) => (
            if paths.len() == 1 {
                let name = paths[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("Move “{name}” to the trash?")
            } else {
                format!("Move {} items to the trash?", paths.len())
            },
            "Move to Trash",
            Message::ConfirmTrash(paths.clone()),
            false,
        ),
        ConfirmKind::Delete(paths) => (
            if paths.len() == 1 {
                let name = paths[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("Permanently delete “{name}”?\n\nThis cannot be undone.")
            } else {
                format!(
                    "Permanently delete {} items?\n\nThis cannot be undone.",
                    paths.len()
                )
            },
            "Delete",
            Message::ConfirmDelete(paths.clone()),
            true,
        ),
        ConfirmKind::EmptyTrash { count } => (
            format!(
                "Permanently delete all {count} item(s) in the trash?\n\nThis cannot be undone."
            ),
            "Empty Trash",
            Message::ConfirmEmptyTrash,
            true,
        ),
    };

    let mut col = column![].spacing(12);
    for line in question.split('\n') {
        col = col.push(value(line));
    }
    col = col.push(row![
        Space::new(Length::Fill, 0),
        secondary_btn("Cancel", Message::CloseDialog),
        if danger {
            danger_btn(action_label, action)
        } else {
            primary_btn(action_label, action)
        },
    ]
    .spacing(8));
    col.into()
}

// --- Templates --------------------------------------------------------------------

fn templates_body(items: &[(String, PathBuf)]) -> Element<'static, Message> {
    let mut col = column![].spacing(4);
    if items.is_empty() {
        let hint = format!(
            "(no templates yet — put files in {})",
            crate::ops::templates_dir().display()
        );
        col = col.push(value(&hint));
    }
    for (name, path) in items {
        col = col.push(
            button(
                row![Icon::File.widget(14.0), value(name)]
                    .spacing(8)
                    .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .width(Length::Fill)
            .style(button::secondary)
            .on_press(Message::InstantiateTemplate(path.clone())),
        );
    }
    col = col.push(Space::new(0, 8));
    col = col.push(row![
        Space::new(Length::Fill, 0),
        secondary_btn("Close", Message::CloseDialog),
    ]);
    col.into()
}
