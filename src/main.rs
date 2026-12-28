//! runar — a hybrid Thunar/PCManFM + ROX-Filer file manager.
//!
//! Copyright (C) 2026 Jeremy Anderson <jeremy@dcos.net>
//! Licensed under GPL-2.0-only. See LICENSE file for details.
//!
//! Design inspiration (no code copied):
//!   * Thunar (Xfce)         — dual-pane layout, breadcrumb pathbar
//!   * PCManFM                — lightweight GTK file manager
//!   * ROX-Filer              — AppDir paradigm, instant MIME action hooks
//!   * Puppy Linux / DSL      — ROX-Filer as desktop backbone
//!   * SliTaz                 — minimal-footprint philosophy
//!
//! iced-based UI shell around the VFS engine (`src/vfs`). The window shows
//! a pathbar, a stripped sidebar (Devices + default Locations + user
//! Bookmarks), and a file grid. All directory I/O happens on background
//! tokio tasks via iced subscriptions; the UI thread never blocks.
//!
//! Key bindings (see also Help → Keyboard Shortcuts in-app):
//!   * Arrow Up / Down  — move selection (Shift extends the selection)
//!   * J / K            — same (vim-style; Shift extends)
//!   * H / L            — go up / enter selection
//!   * Enter            — activate selection (open / launch / navigate)
//!   * Backspace / Alt+Up — go up one directory
//!   * Alt+Left / Alt+Right — go back / forward
//!   * Alt+Home         — go to home directory
//!   * /  or  Ctrl+L    — toggle pathbar edit mode
//!   * Ctrl+X / C / V   — cut / copy / paste
//!   * Ctrl+A / Ctrl+I  — select all / invert selection
//!   * Ctrl+S           — select by pattern
//!   * F2               — rename selection
//!   * Delete / Shift+Delete — move to trash / delete permanently
//!   * Alt+Enter        — properties
//!   * Ctrl+Z / Ctrl+Shift+Z — undo / redo
//!   * Ctrl+Shift+N / Ctrl+Alt+N — new folder / new file
//!   * Ctrl+Shift+T     — open terminal here
//!   * Ctrl+H           — show/hide hidden files
//!   * Ctrl+R           — reload current directory
//!   * Ctrl+D           — bookmark current directory
//!   * Ctrl+1 / Ctrl+2  — icon view / detailed list
//!   * Ctrl+= / - / 0   — zoom in / out / reset
//!   * F9               — show/hide sidebar
//!   * Ctrl+N / Ctrl+W  — new window / close window
//!   * F1               — keyboard shortcuts
//!   * Shift+Enter      — on an AppDir, enter it as a directory
//!   * Escape           — close dialog / menu / location edit
//!
//! Usage: runar [directory]   (defaults to current directory)

// Clippy's `doc_overindented_list_items` lint flags continuation lines
// in our doc comments (lines indented to align with a preceding bullet
// item's text) as misindented list items. They're not list items —
// they're prose continuations — but clippy can't tell the difference.
// Suppress crate-wide rather than littering `#[allow]` on every doc
// block.
#![allow(clippy::doc_overindented_list_items)]

mod config;
mod date;
mod icons;
mod launch;
mod mime;
mod mounts;
mod ops;
mod ui;
mod vfs;

use iced::{application, Subscription};
use std::path::PathBuf;
use ui::{App, Message};

fn main() -> iced::Result {
    env_logger::init();

    let initial_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));

    // Resolve to an absolute path without `..` or symlinks so breadcrumbs render cleanly.
    let initial_dir = std::fs::canonicalize(&initial_dir).unwrap_or(initial_dir);

    // The first arg to `application()` is the title — either a `&'static str`
    // or a `Fn(&State) -> String`. We use the closure form so the title
    // reflects the current directory.
    application(
        |app: &App| format!("runar — {}", app.current_dir().display()),
        ui::update,
        ui::view,
    )
    .theme(|_| iced::Theme::Dark)
    .subscription(subscription)
    .run_with(move || {
        (
            App::new(initial_dir),
            iced::Task::batch([
                // First trash count for the sidebar badge.
                ui::trash_count_task(),
                // The icon view lays its columns out from the window
                // width; waiting for a resize event would leave it
                // guessing until the window is first resized.
                iced::window::get_latest()
                    .and_then(iced::window::get_size)
                    .map(Message::WindowResized),
            ]),
        )
    })
}

/// Per-app subscription: the VFS/watch/mount/keyboard subscriptions
/// from `ui::subscription` are already batched there.
fn subscription(app: &App) -> Subscription<Message> {
    ui::subscription(app)
}
