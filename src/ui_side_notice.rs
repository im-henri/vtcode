//! A compact, modeless notice for exceptional workbench events. Producers own
//! their lifecycle; this component has no timer, worker, or logging subscription.
use crate::app::{App, NotifyLevel};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

pub(crate) struct Action {
    pub label: &'static str,
    pub command: &'static str,
}

pub(crate) struct Notice {
    pub title: &'static str,
    pub message: String,
    pub level: NotifyLevel,
    pub actions: &'static [Action],
}

struct Entry {
    id: &'static str,
    notice: Notice,
    dismissed: bool,
    wrap_message: bool,
    progress: Option<Progress>,
}

#[derive(Clone, Copy)]
enum Progress {
    Percent(u8),
    Indeterminate,
}

/// One exceptional notice at a time. Updating the same producer's notice keeps
/// dismissal intact; an explicit `show` starts a new incident or reveals it.
/// Ordinary notifications continue to use the status bar and history.
#[derive(Default)]
pub(crate) struct State {
    entry: Option<Entry>,
    pub area: Option<Rect>,
    close: Rect,
    actions: Vec<(Rect, &'static str)>,
}

impl State {
    pub(crate) fn visible(&self) -> bool {
        self.entry.as_ref().is_some_and(|entry| !entry.dismissed)
    }

    pub(crate) fn publish(&mut self, id: &'static str, notice: Notice) {
        // Until the next paint, the old card still covers this footprint.
        // Disable its stale actions without letting clicks reach the editor.
        let occupied = self.area.filter(|_| self.visible());
        let dismissed = self
            .entry
            .as_ref()
            .is_some_and(|entry| entry.id == id && entry.dismissed);
        self.entry = Some(Entry {
            id,
            notice,
            dismissed,
            wrap_message: false,
            progress: None,
        });
        self.invalidate_layout();
        self.area = occupied;
    }

    pub(crate) fn show(&mut self, id: &'static str, notice: Notice) {
        self.publish(id, notice);
        self.entry.as_mut().unwrap().dismissed = false;
    }

    pub(crate) fn show_details(&mut self, id: &'static str, notice: Notice) {
        self.show(id, notice);
        self.entry.as_mut().unwrap().wrap_message = true;
    }

    /// Add a progress bar to the current notice, until it is next updated.
    pub(crate) fn set_progress(&mut self, percent: u8) {
        if let Some(entry) = &mut self.entry {
            entry.progress = Some(Progress::Percent(percent.min(100)));
        }
    }

    pub(crate) fn set_indeterminate_progress(&mut self) {
        if let Some(entry) = &mut self.entry {
            entry.progress = Some(Progress::Indeterminate);
        }
    }

    fn covers(&self, point: Position) -> bool {
        self.visible() && self.area.is_some_and(|area| area.contains(point))
    }

    pub(crate) fn dismiss(&mut self, id: &'static str) {
        if let Some(entry) = &mut self.entry
            && entry.id == id
        {
            entry.dismissed = true;
            self.invalidate_layout();
        }
    }

    pub(crate) fn remove(&mut self, id: &'static str) {
        if self.entry.as_ref().is_some_and(|entry| entry.id == id) {
            self.entry = None;
            self.invalidate_layout();
        }
    }

    fn invalidate_layout(&mut self) {
        self.area = None;
        self.close = Rect::default();
        self.actions.clear();
    }
}

/// A window that doesn't show the notices must not hit them either.
pub(crate) fn hide_hits(app: &mut App) {
    app.window_launch_notice.invalidate_layout();
    app.side_notice.invalidate_layout();
    app.workspaces.notice.invalidate_layout();
}

pub(crate) fn visible(app: &App) -> bool {
    app.window_launch_notice.visible()
        || app.side_notice.visible()
        || app.workspaces.notice.visible()
}

pub(crate) fn covers(app: &App, point: Position) -> bool {
    app.window_launch_notice.covers(point)
        || app.side_notice.covers(point)
        || app.workspaces.notice.covers(point)
}

fn obscured(app: &App) -> bool {
    crate::ui_modal::active(app).is_some()
        || app.palette.active
        || app.quick_open_active
        || app.change_dir_active
        || app.menu_open
        || app.context_menu_active
        || app.tab_context_active
        || app.explorer_context_active
        || app.sc_context_active
        || app.desks.popup.mode.is_some()
        || app.workspaces.popup.open
        || crate::ui_logs::dropdown_open(app)
        || crate::ui_quick_picker::active(app).is_some()
}

pub(crate) fn draw(frame: &mut Frame, app: &mut App) {
    hide_hits(app);
    if !visible(app) || obscured(app) {
        return;
    }
    let screen = frame.area();
    let mut bottom = app
        .status_bar_area
        .map_or(screen.bottom().saturating_sub(1), |area| {
            area.y.min(screen.bottom())
        });
    // Output follows the newest entries at the bottom of its panel. Keep
    // those entries and the panel controls accessible while a notice is open.
    if app.show_panel
        && app.panel_tab == 2
        && let Some(panel) = app.panel_area
    {
        bottom = bottom.min(panel.y);
    }
    let mut notices = [
        std::mem::take(&mut app.window_launch_notice),
        std::mem::take(&mut app.side_notice),
        std::mem::take(&mut app.workspaces.notice),
    ];
    for notice in &mut notices {
        draw_card(frame, app, notice, bottom);
        bottom = notice.area.map_or(bottom, |area| area.y);
    }
    [
        app.window_launch_notice,
        app.side_notice,
        app.workspaces.notice,
    ] = notices;
}

fn draw_card(frame: &mut Frame, app: &mut App, state: &mut State, bottom: u16) {
    let Some(entry) = state.entry.as_ref().filter(|entry| !entry.dismissed) else {
        return;
    };
    let screen = frame.area();
    // The borders, title and actions, and the progress bar if there is one.
    let fixed = 4 + u16::from(entry.progress.is_some());
    if screen.width < 16 || bottom.saturating_sub(screen.y) < fixed + 2 {
        return;
    }
    let notice = &entry.notice;
    let width = screen
        .width
        .saturating_sub(2)
        .min(if entry.wrap_message { 72 } else { 52 });
    let message_width = width.saturating_sub(4);
    let mut message = if entry.wrap_message {
        App::wrap_setting_text_for_width(&notice.message, message_width as usize)
    } else {
        vec![crate::ui_pickers::truncate_to_width(
            &notice.message,
            message_width as usize,
        )]
    };
    message.truncate(bottom.saturating_sub(screen.y + fixed).min(10) as usize);
    let rows = message.len().max(1) as u16;
    let height = rows + fixed;
    let area = Rect::new(screen.x + 1, bottom - height, width, height);
    let bg = app.colors.ui.bg_notification;
    let fg = app
        .colors
        .ui
        .readable_foreground(app.colors.ui.fg_notification, bg, 4.5);
    let dim = app.colors.ui.description_color(bg);
    let style = Style::default().bg(bg).fg(fg);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(app.colors.ui.border_notification.unwrap_or(bg)))
        .style(style);
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let level = match notice.level {
        NotifyLevel::Info => 0,
        NotifyLevel::Warning => 1,
        NotifyLevel::Error => 2,
    };
    let icon = match notice.level {
        NotifyLevel::Info => "i",
        NotifyLevel::Warning => "!",
        NotifyLevel::Error => "!",
    };
    frame.render_widget(
        Paragraph::new(icon).style(style.fg(app.colors.ui.notification_icon_color(level, bg))),
        Rect::new(inner.x, inner.y, 1, 1),
    );
    frame.render_widget(
        Paragraph::new(crate::ui_pickers::truncate_to_width(
            notice.title,
            inner.width.saturating_sub(5) as usize,
        ))
        .style(style.add_modifier(Modifier::BOLD)),
        Rect::new(inner.x + 2, inner.y, inner.width.saturating_sub(5), 1),
    );
    let close = Rect::new(inner.right() - 2, inner.y, 2, 1);
    let point = (app.mouse_col, app.mouse_row).into();
    let hover = app.colors.ui.toolbar_hover.over(bg).unwrap_or(bg);
    frame.render_widget(
        Paragraph::new("× ").style(style.fg(dim).bg(if close.contains(point) {
            hover
        } else {
            bg
        })),
        close,
    );
    frame.render_widget(
        Paragraph::new(message.join("\n")).style(style.fg(dim)),
        Rect::new(inner.x + 2, inner.y + 1, message_width, rows),
    );
    let link = app
        .colors
        .ui
        .readable_foreground(app.colors.fg_accent_blue, bg, 4.5);
    if let Some(progress) = entry.progress {
        let width = message_width - 1;
        let area = Rect::new(inner.x + 2, inner.y + 1 + rows, width, 1);
        match progress {
            Progress::Percent(percent) => {
                let filled = width as usize * percent as usize / 100;
                let bar = Line::from(vec![
                    Span::styled("━".repeat(filled), style.fg(link)),
                    Span::styled("─".repeat(width as usize - filled), style.fg(dim)),
                ]);
                frame.render_widget(Paragraph::new(bar), area);
            }
            Progress::Indeterminate => crate::ui_loading::draw_header(frame, app, area),
        }
    }
    let mut actions = Vec::new();
    let mut x = inner.x + 2;
    for action in notice.actions {
        let width = action.label.width().min(u16::MAX as usize) as u16;
        if x.saturating_add(width) > inner.right() {
            break;
        }
        let hit = Rect::new(x, inner.bottom() - 1, width, 1);
        frame.render_widget(
            Paragraph::new(action.label).style(style.fg(link).bg(if hit.contains(point) {
                hover
            } else {
                bg
            })),
            hit,
        );
        actions.push((hit, action.command));
        x = x.saturating_add(width + 2);
    }
    state.actions = actions;
    state.area = Some(area);
    state.close = close;
}

pub(crate) fn handle_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    if !visible(app) || obscured(app) {
        return false;
    }
    let point = (mouse.column, mouse.row).into();
    let inside = covers(app, point);
    if mouse.kind == MouseEventKind::Moved {
        app.mouse_hover_changed |= inside || covers(app, (app.mouse_col, app.mouse_row).into());
    }
    if !inside {
        return false;
    }
    app.mouse_col = mouse.column;
    app.mouse_row = mouse.row;
    if let MouseEventKind::Down(button) = mouse.kind {
        // Own the entire gesture, even if closing the notice or opening Output
        // changes the layout before its drag/release arrives.
        crate::ui_panels::capture_pointer(app, button);
        if button == MouseButton::Left {
            let state = [
                &mut app.window_launch_notice,
                &mut app.side_notice,
                &mut app.workspaces.notice,
            ]
            .into_iter()
            .find(|state| state.covers(point))
            .unwrap();
            if state.close.contains(point) {
                let id = state.entry.as_ref().unwrap().id;
                state.dismiss(id);
            } else if let Some(command) = state
                .actions
                .iter()
                .find(|(hit, _)| hit.contains(point))
                .map(|(_, command)| *command)
            {
                app.execute_palette_command(command);
            }
        }
    }
    true
}

#[cfg(test)]
#[path = "ui_side_notice_tests.rs"]
mod tests;
