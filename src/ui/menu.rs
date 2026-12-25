//! The menu line.
//!
//! runar has no drop-down menus. Choosing a menu on the menubar — or
//! right-clicking something — puts that menu's entries on one horizontal
//! line directly beneath the menubar: the "ticker" menu used by Scitano
//! and runar's sibling apps. A line too long for the window scrolls
//! sideways inside itself.
//!
//! The line is also where the keyboard drives the menus: Left and Right
//! move a highlight along it, Enter picks the highlighted entry, and Up
//! and Down step between the menubar's menus. While the keyboard highlight
//! is active the line shows a window of entries around it, so the
//! highlight stays on screen however narrow the window is.
//!
//! Menus never push content sideways: the line is a row of its own in the
//! main column, and everything beneath it moves down by one line while a
//! menu is open.

use super::Message;
use iced::widget::{button, container, row, scrollable, text, Space};
use iced::{Alignment, Color, Element, Length, Theme};

/// Background of the line; a shade lighter than the menubar above it.
const STRIP_BG: Color = Color::from_rgb(0.115, 0.115, 0.125);
/// Entry text.
const TEXT: Color = Color::from_rgb(0.88, 0.88, 0.9);
/// Shortcut hints, the way Scitano colors its hotkey entries.
const HINT: Color = Color::from_rgb(0.86, 0.76, 0.42);
/// Entries that can't apply right now.
const DISABLED: Color = Color::from_rgb(0.42, 0.42, 0.47);
/// Hovered or keyboard-highlighted entry.
const LIT: Color = Color::from_rgb(0.22, 0.38, 0.62);
/// The name of what a right-click menu refers to.
const LEAD: Color = Color::from_rgb(0.6, 0.6, 0.66);

/// A gap where a menu has a separator.
const SEPARATOR_WIDTH: f32 = 14.0;

/// One entry of a menu line.
#[derive(Debug, Clone)]
pub struct MenuEntry {
    pub label: String,
    pub message: Message,
    /// Shortcut hint shown after the label (e.g. "Ctrl+C").
    pub shortcut: Option<&'static str>,
    pub is_separator: bool,
    /// True if this entry is grayed out (it can't apply right now).
    pub disabled: bool,
    /// True for toggle entries currently in the "on" state.
    pub checked: bool,
}

impl MenuEntry {
    pub fn entry(label: impl Into<String>, message: Message) -> Self {
        Self {
            label: label.into(),
            message,
            shortcut: None,
            is_separator: false,
            disabled: false,
            checked: false,
        }
    }

    pub fn entry_with_shortcut(
        label: impl Into<String>,
        shortcut: &'static str,
        message: Message,
    ) -> Self {
        Self {
            shortcut: Some(shortcut),
            ..Self::entry(label, message)
        }
    }

    /// Toggle entry, marked when it is the active option.
    pub fn check_entry(
        label: impl Into<String>,
        shortcut: &'static str,
        checked: bool,
        message: Message,
    ) -> Self {
        Self {
            checked,
            ..Self::entry_with_shortcut(label, shortcut, message)
        }
    }

    pub fn disabled_entry(label: impl Into<String>) -> Self {
        Self {
            disabled: true,
            ..Self::entry(label, Message::Noop)
        }
    }

    pub fn disabled_entry_with_shortcut(
        label: impl Into<String>,
        shortcut: &'static str,
    ) -> Self {
        Self {
            disabled: true,
            ..Self::entry_with_shortcut(label, shortcut, Message::Noop)
        }
    }

    pub fn separator() -> Self {
        Self {
            is_separator: true,
            ..Self::entry(String::new(), Message::Noop)
        }
    }

    /// An entry the keyboard can land on.
    fn is_focusable(&self) -> bool {
        !self.is_separator && !self.disabled
    }
}

/// The indices the keyboard highlight may move through.
pub fn focusable(entries: &[MenuEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.is_focusable())
        .map(|(i, _)| i)
        .collect()
}

/// Draw a menu line.
///
/// `highlight` is the keyboard cursor's index into `entries` (the full
/// list — the line is drawn as a window around it). `lead` names what a
/// right-click menu refers to. `width` is the window's width in logical
/// pixels.
pub fn ticker(
    entries: &[MenuEntry],
    highlight: Option<usize>,
    lead: Option<&str>,
    width: f32,
) -> Element<'static, Message> {
    let lead_width = lead.map_or(0.0, |l| 18.0 + l.chars().count() as f32 * 6.8);
    let (start, end) = match highlight {
        Some(h) if h < entries.len() => window(entries, h, width, lead_width),
        _ => (0, entries.len()),
    };

    let mut line = row![].spacing(2).align_y(Alignment::Center);

    if let Some(lead) = lead {
        line = line
            .push(text(lead.to_string()).size(12).color(LEAD))
            .push(Space::with_width(SEPARATOR_WIDTH));
    }
    if start > 0 {
        line = line.push(more_before());
    }

    for (i, entry) in entries.iter().enumerate().take(end).skip(start) {
        if entry.is_separator {
            line = line.push(Space::with_width(SEPARATOR_WIDTH));
        } else if entry.disabled {
            line = line.push(dimmed_entry(entry));
        } else {
            line = line.push(live_entry(entry, highlight == Some(i)));
        }
    }

    if end < entries.len() {
        line = line.push(more_after());
    }

    // Sideways scrolling with no visible scrollbar: the line just slides.
    let scroller = scrollable(line).direction(scrollable::Direction::Horizontal(
        scrollable::Scrollbar::new()
                    .width(0)
                    // The thumb is sized separately from the track; left at
                    // its default it is drawn on top of the entries.
                    .scroller_width(0)
                    .margin(0),
    ));

    container(scroller)
        .width(Length::Fill)
        .padding([4, 12])
        .style(|_: &Theme| container::Style {
            background: Some(STRIP_BG.into()),
            ..Default::default()
        })
        .into()
}

/// Which part of the line to draw so that entry `h` is on screen and
/// comfortably inside it: as much as fits before `h` (up to a little less
/// than half the width), then as much as fits after it.
fn window(entries: &[MenuEntry], h: usize, width: f32, lead_width: f32) -> (usize, usize) {
    // Leave a margin for the strip's padding and the "…" markers.
    let budget = (width - lead_width - 40.0).max(160.0) * 0.95;
    let mut start = h;
    let mut used = entry_width(&entries[h]);
    while start > 0 {
        let w = entry_width(&entries[start - 1]);
        if used + w > budget * 0.45 {
            break;
        }
        start -= 1;
        used += w;
    }
    let mut end = h + 1;
    while end < entries.len() {
        let w = entry_width(&entries[end]);
        if used + w > budget {
            break;
        }
        end += 1;
        used += w;
    }
    (start, end)
}

/// Rough width of an entry, for deciding what fits on the line. Only has
/// to be approximate: the highlighted entry is kept well away from the
/// edges, so a wrong estimate doesn't push it off screen.
fn entry_width(entry: &MenuEntry) -> f32 {
    if entry.is_separator {
        return SEPARATOR_WIDTH + 2.0;
    }
    // Button padding, the check slot, and their spacing.
    let mut width = 20.0 + 14.0 + 6.0;
    width += entry.label.chars().count() as f32 * 5.7;
    if let Some(hint) = entry.shortcut.filter(|s| !s.is_empty()) {
        width += 6.0 + hint.chars().count() as f32 * 5.2;
    }
    width + 2.0
}

fn live_entry(entry: &MenuEntry, highlighted: bool) -> Element<'static, Message> {
    button(entry_content(entry, TEXT))
        .padding([3, 10])
        .style(move |_: &Theme, status: button::Status| {
            let lit = highlighted
                || matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: if lit { Some(LIT.into()) } else { None },
                text_color: TEXT,
                border: iced::Border::default(),
                ..button::Style::default()
            }
        })
        .on_press(Message::MenuItemChosen(Box::new(entry.message.clone())))
        .into()
}

fn dimmed_entry(entry: &MenuEntry) -> Element<'static, Message> {
    container(entry_content(entry, DISABLED))
        .padding([3, 10])
        .into()
}

fn entry_content(entry: &MenuEntry, color: Color) -> iced::widget::Row<'static, Message> {
    let mut content = row![check_mark(entry.checked), text(entry.label.clone()).size(12).color(color)]
        .spacing(6)
        .align_y(Alignment::Center);
    if let Some(hint) = entry.shortcut.filter(|s| !s.is_empty()) {
        content = content
            .push(Space::with_width(4.0))
            .push(text(hint.to_string()).size(11).color(if entry.disabled { DISABLED } else { HINT }));
    }
    content
}

/// The tick column of an entry: a filled square when the entry is the
/// active option, an empty slot otherwise. Drawn rather than typed — the
/// default font has no check-mark glyph.
fn check_mark(checked: bool) -> Element<'static, Message> {
    container(Space::new(Length::Fixed(10.0), Length::Fixed(10.0)))
        .width(Length::Fixed(14.0))
        .align_x(iced::alignment::Horizontal::Center)
        .style(move |_: &Theme| container::Style {
            background: if checked {
                Some(Color::from_rgb(0.55, 0.78, 1.0).into())
            } else {
                None
            },
            border: iced::Border {
                radius: 2.0.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

/// Entries continue off the left edge of the line.
fn more_before() -> Element<'static, Message> {
    text("…".to_string()).size(12).color(LEAD).into()
}

/// Entries continue off the right edge of the line.
fn more_after() -> Element<'static, Message> {
    text("…".to_string()).size(12).color(LEAD).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(labels: &[&str]) -> Vec<MenuEntry> {
        let mut v = Vec::new();
        for l in labels {
            if *l == "-" {
                v.push(MenuEntry::separator());
            } else {
                v.push(MenuEntry::entry_with_shortcut(*l, "Ctrl+Shift+K", Message::Noop));
            }
        }
        v
    }

    #[test]
    fn focusable_skips_separators_and_disabled() {
        let e = vec![
            MenuEntry::entry("a", Message::Noop),
            MenuEntry::separator(),
            MenuEntry::disabled_entry("b"),
            MenuEntry::check_entry("c", "", true, Message::Noop),
        ];
        assert_eq!(focusable(&e), vec![0, 3]);
    }

    #[test]
    fn window_always_contains_the_highlight() {
        // A long menu on a narrow window.
        let e = entries(&["Alpha", "-", "Beta", "Gamma one", "Delta x", "Epsilon", "Zeta", "Eta", "Theta", "Iota", "Kappa", "Lambda"]);
        for width in [400.0_f32, 800.0, 1400.0] {
            for h in 0..e.len() {
                let (start, end) = window(&e, h, width, 0.0);
                assert!(start <= h && h < end, "h={h} width={width} → {start}..{end}");
                // Entries before the highlight never take more than ~half
                // the line, so it can't be pushed off the left edge.
                let before: f32 = (start..h).map(|i| entry_width(&e[i])).sum();
                assert!(before <= (width - 40.0).max(160.0) * 0.95 * 0.45 + 1.0);
            }
        }
    }

    #[test]
    fn window_is_the_whole_line_when_it_fits() {
        let e = entries(&["Alpha", "Beta"]);
        assert_eq!(window(&e, 1, 1400.0, 0.0), (0, 2));
    }
}
