use crate::{app::App, app_review_mode::ReviewView};
use ratatui::{
    Frame,
    layout::{Alignment, Position, Rect},
    style::{Modifier, Style},
    widgets::Paragraph,
};

#[cfg(test)]
#[path = "review_mode_tests.rs"]
mod tests;

fn tabs(area: Rect) -> impl Iterator<Item = (ReviewView, Rect)> {
    ReviewView::ALL
        .into_iter()
        .enumerate()
        .map(move |(index, view)| {
            let edge = |index: usize| area.x + (usize::from(area.width) * index / 3) as u16;
            let left = edge(index);
            (view, Rect::new(left, area.y, edge(index + 1) - left, 1))
        })
}

pub(crate) fn draw_sidebar_header(f: &mut Frame, app: &mut App, area: Rect) {
    let header = Rect::new(
        area.x + u16::from(app.sidebar_right),
        area.y,
        area.width.saturating_sub(1),
        1,
    );
    if let Some(mode) = &mut app.review_mode {
        mode.sidebar_header = Some(header);
    }
    let active = app.review_view();
    for (view, tab) in tabs(header) {
        let label = match (view, tab.width) {
            (ReviewView::Changes, 7..) => "Changes",
            (ReviewView::Changes, 4..) => "Diff",
            (ReviewView::Changes, _) => "Δ",
            (ReviewView::Files, 5..) => "Files",
            (ReviewView::Files, 4..) => "File",
            (ReviewView::Files, _) => "≡",
            (ReviewView::History, 7..) => "History",
            (ReviewView::History, 3..) => "Log",
            (ReviewView::History, _) => "◷",
        };
        let selected = active == Some(view);
        let mut style = app.colors.ui.toolbar_layer_style(
            app.colors.ui.sidebar_foreground,
            app.colors.bg_sidebar,
            tab.contains((app.mouse_col, app.mouse_row).into()),
            false,
            selected,
        );
        if selected {
            style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        }
        f.render_widget(
            Paragraph::new(label)
                .style(style)
                .alignment(Alignment::Center),
            tab,
        );
    }
}

pub(crate) fn view_at(app: &App, col: u16, row: u16) -> Option<ReviewView> {
    if !app.in_review_mode() || !app.sidebar_is_visible() {
        return None;
    }
    let header = app.review_mode.as_ref()?.sidebar_header?;
    let point = Position::new(col, row);
    tabs(header).find_map(|(view, area)| area.contains(point).then_some(view))
}

pub(crate) fn draw_empty_inspector(f: &mut Frame, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let style = Style::default()
        .bg(app.colors.bg_editor)
        .fg(app.colors.ui.description_color(app.colors.bg_editor));
    f.render_widget(Paragraph::new("").style(style), area);
    f.render_widget(
        Paragraph::new("Select a change, file, or commit")
            .style(style)
            .alignment(Alignment::Center),
        Rect::new(area.x, area.y + area.height / 3, area.width, 1),
    );
}
