//! Top pathbar — breadcrumb view, toggleable to a raw editable text input
//! via the edit button, `/` key, or `Ctrl+L` (handled in main.rs key bindings).
//!
//! In breadcrumb mode, each path segment is a clickable button that
//! navigates directly to that ancestor. The full path is always visible.

use super::{icon_button, Message};
use crate::icons::Icon;
use iced::widget::{button, row, text, text_input};
use iced::{Alignment, Color, Element, Length};
use std::path::PathBuf;

pub fn view<'a>(app: &'a super::App) -> Element<'a, Message> {
    let up = icon_button(Icon::Up, Message::GoUp);
    let back = nav_button(Icon::Left, Message::GoBack, app.can_go_back());
    let fwd = nav_button(Icon::Right, Message::GoForward, app.can_go_forward());
    let reload = icon_button(Icon::Reload, Message::Reload);
    let term = icon_button(Icon::Terminal, Message::OpenTerminalHere);

    let middle: Element<Message> = if app.pathbar_editing() {
        text_input("path…", app.pathbar_input())
            .on_submit(Message::PathBarSubmit)
            .on_input(Message::PathBarEdit)
            .size(14)
            .width(Length::Fill)
            .into()
    } else {
        breadcrumbs(app)
    };

    let edit_btn = icon_button(Icon::Edit, Message::PathBarToggleEdit);

    row![back, fwd, up, reload, term, middle, edit_btn]
        .spacing(4)
        .padding([6, 8])
        .align_y(Alignment::Center)
        .height(Length::Shrink)
        .into()
}

/// Icon nav button (back/forward). When there's nowhere to go it loses
/// its button chrome and can't be pressed, so it reads as inactive
/// without hiding the glyph.
fn nav_button(icon: Icon, msg: Message, enabled: bool) -> button::Button<'static, Message> {
    let btn = button(icon.widget(14.0)).padding(4);
    if enabled {
        btn.style(button::secondary).on_press(msg)
    } else {
        btn.style(|_theme: &iced::Theme, _status: button::Status| button::Style {
            text_color: Color::from_rgb(0.45, 0.45, 0.5),
            ..Default::default()
        })
    }
}

/// Render the current path as a series of clickable segments separated
/// by `/`. Clicking any segment navigates to that ancestor.
fn breadcrumbs<'a>(app: &'a super::App) -> Element<'a, Message> {
    let dir = app.current_dir();
    let segments = build_breadcrumb_segments(dir);

    let total = segments.len();
    let mut row_state = row![].spacing(2).align_y(Alignment::Center);
    for (i, (label, path)) in segments.into_iter().enumerate() {
        if i > 0 {
            row_state = row_state.push(
                text("/")
                    .size(13)
                    .color(Color::from_rgb(0.55, 0.55, 0.6)),
            );
        }
        let is_last = i == total - 1;
        let color = if is_last {
            Color::from_rgb(0.95, 0.95, 0.95)
        } else {
            Color::from_rgb(0.6, 0.7, 0.85)
        };
        let btn = button(
            text(label)
                .size(13)
                .color(color)
                .width(Length::Shrink),
        )
        .padding([2, 6])
        .style(if is_last {
            button::primary
        } else {
            button::secondary
        })
        .on_press(Message::PathBarSegment(path));
        row_state = row_state.push(btn);
    }

    row_state.width(Length::Fill).into()
}

/// Build the (label, target_path) pairs for the breadcrumb trail of `dir`.
///
/// Factored out of `breadcrumbs` so it can be unit-tested without
/// constructing a full `App`. The first segment is always the root `/`
/// with target `/`; subsequent segments are one per `Normal` or
/// `ParentDir` component of `dir`.
///
/// All emitted target paths are ABSOLUTE. This is the fix for the
/// historical bug where clicking a non-root breadcrumb (e.g. "really"
/// in /folder/really/deep) navigated to a relative path that failed
/// to scan. See `build_breadcrumb_segments_produces_absolute_paths`
/// in the tests below.
fn build_breadcrumb_segments(dir: &std::path::Path) -> Vec<(String, PathBuf)> {
    let mut segments: Vec<(String, PathBuf)> = Vec::new();

    // Always start with "/" as the root segment.
    segments.push(("/".to_string(), PathBuf::from("/")));

    // Accumulator for ancestor paths. MUST start as an absolute path
    // (PathBuf::from("/")) so each `push(name)` produces an absolute
    // path. Starting with an empty `PathBuf::new()` was the historical
    // bug — it accumulated *relative* paths like "folder/really", which
    // then resolved against the process's CWD instead of the filesystem
    // root when scanned.
    let mut acc = PathBuf::from("/");

    for component in dir.components() {
        use std::path::Component;
        match component {
            // RootDir is already represented by the initial "/" segment
            // and the leading "/" in `acc`. Skip so we don't double it.
            Component::RootDir => {}
            Component::Normal(name) => {
                acc.push(name);
                let label = name.to_string_lossy().into_owned();
                segments.push((label, acc.clone()));
            }
            Component::ParentDir => {
                acc.push("..");
                segments.push(("..".into(), acc.clone()));
            }
            _ => {}
        }
    }

    segments
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Regression test for the breadcrumb bug: clicking a parent segment
    /// (e.g. "really" in /folder/really/deep) must produce an ABSOLUTE
    /// path so `navigate()` can scan it. Previously the accumulator
    /// started as `PathBuf::new()` and produced relative paths like
    /// "folder/really", which then resolved against the process CWD
    /// and failed to load.
    #[test]
    fn build_breadcrumb_segments_produces_absolute_paths() {
        let dir = Path::new("/folder/really/deep");
        let segs = build_breadcrumb_segments(dir);

        // Expected: [("/", "/"), ("folder", "/folder"),
        //            ("really", "/folder/really"),
        //            ("deep", "/folder/really/deep")]
        assert_eq!(segs.len(), 4);

        assert_eq!(segs[0].0, "/");
        assert_eq!(segs[0].1, PathBuf::from("/"));

        assert_eq!(segs[1].0, "folder");
        assert_eq!(segs[1].1, PathBuf::from("/folder"));
        assert!(segs[1].1.is_absolute(), "must be absolute: {}", segs[1].1.display());

        assert_eq!(segs[2].0, "really");
        assert_eq!(segs[2].1, PathBuf::from("/folder/really"));
        assert!(segs[2].1.is_absolute(), "must be absolute: {}", segs[2].1.display());

        assert_eq!(segs[3].0, "deep");
        assert_eq!(segs[3].1, PathBuf::from("/folder/really/deep"));
        assert!(segs[3].1.is_absolute(), "must be absolute: {}", segs[3].1.display());
    }

    /// Root path produces a single-segment breadcrumb.
    #[test]
    fn build_breadcrumb_segments_root_only() {
        let segs = build_breadcrumb_segments(Path::new("/"));
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].0, "/");
        assert_eq!(segs[0].1, PathBuf::from("/"));
    }

    /// Single-level path: two segments (root + one).
    #[test]
    fn build_breadcrumb_segments_single_level() {
        let segs = build_breadcrumb_segments(Path::new("/home"));
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].0, "/");
        assert_eq!(segs[1].0, "home");
        assert_eq!(segs[1].1, PathBuf::from("/home"));
    }

    /// The last segment's path must equal the input dir, so clicking the
    /// "current" breadcrumb re-scans the same dir (no-op navigate).
    #[test]
    fn build_breadcrumb_segments_last_matches_input() {
        let dir = Path::new("/a/b/c/d");
        let segs = build_breadcrumb_segments(dir);
        assert_eq!(segs.last().unwrap().1, PathBuf::from("/a/b/c/d"));
    }
}
