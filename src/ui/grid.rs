//! Main content area — the file pane.
//!
//! Two layout modes (View menu / Ctrl+1, Ctrl+2):
//!
//!   * **Detailed list** — one row per entry with icon, name, size,
//!     modified, and type columns.
//!   * **Icons** — a wrapped grid of icon + label cells. iced 0.13 has
//!     no flow/grid widget (it landed in 0.14), so the column count is
//!     computed from the tracked window width and entries are chunked
//!     into fixed-width rows manually.
//!
//! Both modes scale with the View → Zoom level (Ctrl+=/-/0).
//!
//! ## Click handling
//!
//! iced 0.13's `button`/`mouse_area` widgets expose only `on_press`, not
//! native double-click or modifier-aware events. Rows emit
//! `EntryClicked(usize)` on every press; `ui::update` performs
//! double-click detection (second press on the same row within ~350ms)
//! and modifier interpretation (Ctrl toggles, Shift extends) using the
//! globally-tracked modifier state from `App.current_mods`.
//!
//! The empty area below/right of the rows is itself a `mouse_area` whose
//! right-press opens the background context menu (New / Paste / Sort…).
//!
//! ## Performance: full layout, no virtualization
//!
//! iced 0.13's stock `scrollable` lays out all children and clips the
//! result — it does not skip layout for off-screen rows. This module
//! builds one `mouse_area` widget per entry on every render, regardless
//! of how many entries are visible. Directories in the low-thousands
//! perform fine; the 10k+ case (e.g. `/usr/bin` on a developer
//! workstation) incurs noticeable layout cost on every scroll.
//!
//! Remediation options:
//!   1. Wait for iced to ship a virtualized list widget.
//!   2. Build a custom widget on top of `iced::advanced` that lays out
//!      only the visible window of rows.
//!   3. Page the entry list — keep ~500 entries in memory, load more on
//!      scroll-to-bottom.
//!
//! Option 3 is the cheapest stopgap and is tracked in the README roadmap.

use super::{format_modified, format_size, Message};
use crate::config::prefs::ViewMode;
use crate::icons::Icon;
use crate::vfs::{EntryKind, FileEntry};
use iced::widget::{column, container, mouse_area, row, scrollable, text};
use iced::{Alignment, Color, Element, Length};

/// Sidebar width, subtracted when computing icon-view columns.
const SIDEBAR_WIDTH: f32 = 180.0;

pub fn view<'a>(app: &'a super::App) -> Element<'a, Message> {
    match app.view_mode() {
        ViewMode::Detailed => detailed_view(app),
        ViewMode::Icons => icons_view(app),
    }
}

// --- Detailed list -------------------------------------------------------------

fn detailed_view<'a>(app: &'a super::App) -> Element<'a, Message> {
    let zoom = app.zoom();
    let mut list = column![].spacing(0);

    // Optional header row.
    let header = row![
        text("").width(Length::Fixed(24.0 * zoom)), // icon column
        text("Name").width(Length::Fill).size(scale(11.0, zoom)),
        text("Size")
            .width(Length::Fixed(72.0 * zoom))
            .size(scale(11.0, zoom)),
        text("Modified")
            .width(Length::Fixed(96.0 * zoom))
            .size(scale(11.0, zoom)),
        text("Type")
            .width(Length::Fixed(96.0 * zoom))
            .size(scale(11.0, zoom)),
    ]
    .spacing(8)
    .padding([4, 8])
    .align_y(Alignment::Center);
    list = list.push(header);

    list = list.push(divider());

    let entries = app.entries();
    if entries.is_empty() {
        list = list.push(empty_hint(app));
    } else {
        // Filter hidden (dotfile) entries when `show_hidden` is false.
        // We iterate the full entries slice with `enumerate()` so the
        // row index passed to `EntryClicked(i)` still refers to the
        // original `entries` vec — selection / activation indexing stays
        // correct regardless of the visibility filter.
        let show_hidden = app.show_hidden();
        let mut visible_count = 0usize;
        for (i, entry) in entries.iter().enumerate() {
            if !show_hidden && entry.hidden {
                continue;
            }
            visible_count += 1;
            list = list.push(entry_row(app, i, entry, zoom));
        }
        // Edge case: the directory has entries but they're all hidden and
        // the user has hidden-files hidden. Show "(empty)" rather than a
        // blank grid so the user knows the dir isn't unreadable.
        if visible_count == 0 {
            list = list.push(empty_hint(app));
        }
    }

    wrap_in_background(list)
}

fn entry_row<'a>(
    app: &'a super::App,
    i: usize,
    entry: &'a FileEntry,
    zoom: f32,
) -> Element<'a, Message> {
    let selected = app.selection().contains(&i);
    let icon = entry_icon(&entry.kind);
    let name_color = name_color_for(entry, app.is_cut(&entry.path));
    let size = size_label_for(entry);
    let modified = format_modified(entry.modified);
    let kind_label = kind_label_for(entry);

    let row_content = row![
        container(icon.widget(14.0 * zoom))
            .width(Length::Fixed(24.0 * zoom))
            .align_x(iced::alignment::Horizontal::Center),
        text(entry.name.clone())
            .size(scale(13.0, zoom))
            .color(name_color)
            .width(Length::Fill),
        text(size)
            .size(scale(11.0, zoom))
            .color(Color::from_rgb(0.6, 0.6, 0.65))
            .width(Length::Fixed(72.0 * zoom)),
        text(modified)
            .size(scale(11.0, zoom))
            .color(Color::from_rgb(0.6, 0.6, 0.65))
            .width(Length::Fixed(96.0 * zoom)),
        text(kind_label)
            .size(scale(11.0, zoom))
            .color(Color::from_rgb(0.6, 0.6, 0.65))
            .width(Length::Fixed(96.0 * zoom)),
    ]
    .spacing(8)
    .padding([3, 8])
    .align_y(Alignment::Center);

    // `mouse_area` captures both left-click (selection / drag start) and
    // right-click (context menu). Visual styling is applied via the
    // wrapping container.
    let styled = container(row_content)
        .width(Length::Fill)
        .style(move |_: &iced::Theme| container::Style {
            background: Some(row_background_color(selected).into()),
            ..Default::default()
        });

    mouse_area(styled)
        .on_press(Message::EntryClicked(i))
        .on_right_press(Message::EntryRightClicked(i))
        .on_move(Message::GridRowMouseMoved)
        .into()
}

// --- Icon view ------------------------------------------------------------------

fn icons_view<'a>(app: &'a super::App) -> Element<'a, Message> {
    let zoom = app.zoom();
    let cell_w = (96.0 * zoom).max(72.0);
    // Tall enough for the icon plus a label wrapped to three lines.
    let cell_h = (108.0 * zoom).max(84.0);
    let icon_size = (36.0 * zoom).clamp(16.0, 72.0);

    // Column count from the tracked window width minus the sidebar and
    // scroll-bar slack.
    let grid_width = (app.window_size().width - SIDEBAR_WIDTH - 24.0).max(cell_w);
    let columns = ((grid_width / cell_w) as usize).max(1);

    let mut list = column![].spacing(6).padding([10, 8]);

    let entries = app.entries();
    let show_hidden = app.show_hidden();

    let visible: Vec<(usize, &FileEntry)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| show_hidden || !e.hidden)
        .collect();

    if visible.is_empty() {
        list = list.push(empty_hint(app));
    } else {
        for chunk in visible.chunks(columns) {
            let mut r = row![].spacing(4).align_y(Alignment::Start);
            for (i, entry) in chunk {
                r = r.push(icon_cell(app, *i, entry, cell_w, cell_h, icon_size, zoom));
            }
            // Pad the last row so cells stay left-aligned and equal-sized.
            for _ in chunk.len()..columns {
                r = r.push(container(space_placeholder(cell_w)));
            }
            list = list.push(r);
        }
    }

    wrap_in_background(list)
}

/// A zero-visual placeholder used to pad the final icon row.
fn space_placeholder(w: f32) -> iced::widget::Space {
    iced::widget::Space::new(Length::Fixed(w), Length::Shrink)
}

fn icon_cell<'a>(
    app: &'a super::App,
    i: usize,
    entry: &'a FileEntry,
    cell_w: f32,
    cell_h: f32,
    icon_size: f32,
    zoom: f32,
) -> Element<'a, Message> {
    let selected = app.selection().contains(&i);
    let icon = entry_icon(&entry.kind);
    let name_color = name_color_for(entry, app.is_cut(&entry.path));

    let content = column![
        container(icon.widget(icon_size))
            .width(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center),
        container(
            text(entry.name.clone())
                .size(scale(12.0, zoom))
                .color(name_color)
                .width(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .wrapping(iced::widget::text::Wrapping::Word),
        )
        .width(Length::Fill)
        .align_x(iced::alignment::Horizontal::Center),
    ]
    .spacing(4)
    .align_x(Alignment::Center)
    .width(Length::Fill);

    let styled = container(content)
        .width(Length::Fixed(cell_w))
        .height(Length::Fixed(cell_h))
        .padding([6, 4])
        .style(move |_: &iced::Theme| container::Style {
            background: Some(cell_background_color(selected).into()),
            border: if selected {
                iced::Border {
                    color: Color::from_rgb(0.35, 0.55, 0.85),
                    width: 1.0,
                    radius: 4.0.into(),
                }
            } else {
                iced::Border::default()
            },
            ..Default::default()
        });

    mouse_area(styled)
        .on_press(Message::EntryClicked(i))
        .on_right_press(Message::EntryRightClicked(i))
        .on_move(Message::GridRowMouseMoved)
        .into()
}

/// Wrap the entry list in the scrollable background pane whose empty
/// areas right-click into the background context menu.
fn wrap_in_background(
    list: iced::widget::Column<'_, Message>,
) -> Element<'_, Message> {
    let scroll = scrollable(list).width(Length::Fill).height(Length::Fill);
    // Rows are nested mouse_areas and capture their own presses first,
    // so these two only fire on empty pane space.
    let pane = mouse_area(scroll)
        .on_press(Message::BackgroundClicked)
        .on_right_press(Message::BackgroundRightClicked);
    container(pane)
    .width(Length::Fill)
    .height(Length::Fill)
    .style(|_: &iced::Theme| container::Style {
        background: Some(Color::from_rgb(0.09, 0.09, 0.10).into()),
        ..Default::default()
    })
    .into()
}

fn empty_hint(app: &super::App) -> Element<'static, Message> {
    let empty = if app.scanning() {
        "reading directory…"
    } else {
        "(empty)"
    };
    container(text(empty).size(12).color(Color::from_rgb(0.5, 0.5, 0.55)))
        .padding([20, 12])
        .width(Length::Fill)
        .into()
}

/// Scale a font size by the zoom factor, rounding to 0.5.
fn scale(base: f32, zoom: f32) -> f32 {
    (base * zoom * 2.0).round() / 2.0
}

/// Dim for entries that were Cut (they are about to move away), muted
/// gray for hidden (dotfile) entries, near-white otherwise.
fn name_color_for(entry: &FileEntry, cut: bool) -> Color {
    if cut {
        Color::from_rgb(0.42, 0.42, 0.47)
    } else if entry.hidden {
        Color::from_rgb(0.55, 0.55, 0.6)
    } else {
        Color::from_rgb(0.92, 0.92, 0.93)
    }
}

/// Em-dash for directories and AppDirs (no meaningful file size);
/// human-readable size for files.
fn size_label_for(entry: &FileEntry) -> String {
    match entry.kind {
        EntryKind::Directory | EntryKind::AppDir { .. } => "—".to_string(),
        _ => format_size(entry.size),
    }
}

/// Type column text: "Folder", "AppDir", the file's MIME type, or a
/// symlink-target annotation.
fn kind_label_for(entry: &FileEntry) -> String {
    match &entry.kind {
        EntryKind::Directory => "Folder".to_string(),
        EntryKind::AppDir { .. } => "AppDir".to_string(),
        EntryKind::File => entry.mime_type.clone().unwrap_or_else(|| "file".into()),
        EntryKind::Symlink { target } => match target {
            Some(t) => format!("→ {}", t.display()),
            None => "symlink".into(),
        },
    }
}

/// Selected-row highlight color vs. default row background.
fn row_background_color(selected: bool) -> Color {
    if selected {
        Color::from_rgb(0.18, 0.32, 0.55)
    } else {
        Color::from_rgb(0.11, 0.11, 0.12)
    }
}

/// Icon cells use a subtler fill + border treatment than list rows.
fn cell_background_color(selected: bool) -> Color {
    if selected {
        Color::from_rgba(0.18, 0.32, 0.55, 0.45)
    } else {
        Color::from_rgba(0.13, 0.13, 0.15, 0.6)
    }
}

fn divider() -> Element<'static, Message> {
    container(text(""))
        .height(Length::Fixed(1.0))
        .width(Length::Fill)
        .style(|_: &iced::Theme| container::Style {
            background: Some(Color::from_rgb(0.22, 0.22, 0.25).into()),
            ..Default::default()
        })
        .into()
}

fn entry_icon(kind: &EntryKind) -> Icon {
    match kind {
        EntryKind::Directory => Icon::Folder,
        EntryKind::AppDir { .. } => Icon::AppDir,
        EntryKind::File => Icon::File,
        EntryKind::Symlink { .. } => Icon::Symlink,
    }
}
