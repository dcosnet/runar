//! The tab bar.
//!
//! One button per tab, in a line that scrolls sideways once there are too
//! many, and a `+` for a new one — the tab bar Scitano uses. Each tab is
//! its own folder with its own Back/Forward history and selection; that
//! state lives in `ui::Tab`, and this module only draws it.
//!
//! Click selects, middle-click closes, right-click opens the tab's menu.

use super::Message;
use crate::icons::Icon;
use iced::widget::tooltip::Position;
use iced::widget::{button, container, mouse_area, row, scrollable, text, tooltip};
use iced::{Alignment, Color, Element, Length, Theme};

const BAR_BG: Color = Color::from_rgb(0.10, 0.10, 0.11);
const ACTIVE_BG: Color = Color::from_rgb(0.20, 0.20, 0.23);
const HOVER_BG: Color = Color::from_rgb(0.15, 0.15, 0.17);
const ACTIVE_TEXT: Color = Color::from_rgb(0.93, 0.93, 0.95);
const IDLE_TEXT: Color = Color::from_rgb(0.62, 0.62, 0.68);

pub fn view(app: &super::App) -> Element<'static, Message> {
    let titles = app.tab_titles();
    let active = app.active_tab();
    let mut bar = row![].spacing(2).align_y(Alignment::Center);

    for (i, tab) in app.tabs().iter().enumerate() {
        let is_active = i == active;
        let title = titles.get(i).cloned().unwrap_or_default();

        let face = button(
            row![
                Icon::Folder.widget(12.0),
                text(title).size(12).color(if is_active {
                    ACTIVE_TEXT
                } else {
                    IDLE_TEXT
                }),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([4, 12])
        .style(move |_: &Theme, status: button::Status| tab_style(is_active, status))
        .on_press(Message::TabSelected(i));

        let hit = mouse_area(face)
            .on_right_press(Message::TabMenu(i))
            .on_middle_press(Message::TabClosed(i));

        // Titles are folder names only, so the full path is on hover.
        let path = tab.dir.display().to_string();
        bar = bar.push(tooltip(
            hit,
            container(text(path).size(11)).padding([4, 8]),
            Position::Bottom,
        ));
    }

    bar = bar.push(
        button(text("+").size(14).color(IDLE_TEXT))
            .padding([4, 10])
            .style(|_theme: &Theme, status: button::Status| tab_style(false, status))
            .on_press(Message::NewTab),
    );

    // Sideways scrolling with no visible scrollbar, like the menu line.
    let scroller = scrollable(bar).direction(scrollable::Direction::Horizontal(
        scrollable::Scrollbar::new()
                    .width(0)
                    // The thumb is sized separately from the track; left at
                    // its default it is drawn on top of the entries.
                    .scroller_width(0)
                    .margin(0),
    ));

    container(scroller)
        .width(Length::Fill)
        .padding([2, 6])
        .style(|_: &Theme| container::Style {
            background: Some(BAR_BG.into()),
            ..Default::default()
        })
        .into()
}

fn tab_style(active: bool, status: button::Status) -> button::Style {
    let background = if active {
        Some(ACTIVE_BG)
    } else if matches!(status, button::Status::Hovered) {
        Some(HOVER_BG)
    } else {
        None
    };
    button::Style {
        background: background.map(From::from),
        border: iced::Border::default(),
        ..button::Style::default()
    }
}
