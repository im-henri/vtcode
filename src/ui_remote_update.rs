//! The tab of a server update: what it does, the SSH terminal for sign-in
//! and the server's output, and the choices at each step.
use crate::{
    app::App,
    app_remote_targets::Action,
    app_remote_update::Stage,
    remote::update::Step,
    ui_remote_targets::{button, line},
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    widgets::{Block, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

pub(crate) fn title(app: &App) -> String {
    app.remote_update.as_ref().map_or_else(
        || "SSH: Update".into(),
        |job| format!("SSH: Update {}", job.server.name),
    )
}

fn actions(stage: &Stage) -> &'static [(&'static str, Action)] {
    match stage {
        Stage::Updating | Stage::Sending => &[
            ("Cancel", Action::UpdateClose),
            ("Copy Log", Action::UpdateCopyLog),
        ],
        Stage::AskSend(_) => &[
            ("Send From This Computer", Action::UpdateSend),
            ("Try Again", Action::UpdateRetry),
            ("Copy Log", Action::UpdateCopyLog),
            ("Close", Action::UpdateClose),
        ],
        Stage::Done(_) => &[("Close", Action::UpdateClose)],
        Stage::Failed(_) => &[
            ("Try Again", Action::UpdateRetry),
            ("Copy Log", Action::UpdateCopyLog),
            ("Close", Action::UpdateClose),
        ],
    }
}

fn message(app: &App, focused: bool) -> (String, bool) {
    let job = app.remote_update.as_ref().unwrap();
    let (step, percent) = job.progress.get();
    let text = match &job.stage {
        Stage::Updating if job.input_error.is_some() => job.input_error.clone().unwrap(),
        Stage::Updating if job.input_sent => {
            "Input sent to SSH. Then the server runs vtcode --update…".into()
        }
        Stage::Updating if !focused => {
            "Running vtcode --update on the server · select this tab to sign in".into()
        }
        Stage::Updating => "Running vtcode --update on the server…".into(),
        Stage::AskSend(error) => format!(
            "{error}\nThe server may not reach GitHub. VTCode can download the release on this computer, check its signature and send it over SSH."
        ),
        Stage::Sending => match step {
            Step::Downloading => format!("Downloading the release on this computer · {percent}%"),
            Step::Sending => format!("Sending the release to the server · {percent}%"),
            Step::SendingFile => "Sending the release to the server…".into(),
            Step::Remote if percent == 100 => "Installing on the server…".into(),
            Step::Remote => "Connecting to the server…".into(),
        },
        Stage::Done(message) => message.clone(),
        Stage::Failed(error) => error.clone(),
    };
    let error = matches!(job.stage, Stage::AskSend(_) | Stage::Failed(_))
        || (job.running() && job.input_error.is_some());
    (text, error)
}

pub(crate) fn draw(f: &mut Frame, app: &mut App, area: Rect, focused: bool) {
    let style = Style::default()
        .fg(app.colors.fg_text)
        .bg(app.colors.bg_editor);
    f.render_widget(Paragraph::new("").style(style), area);
    let Some(job) = &app.remote_update else {
        return;
    };
    let content = area.inner(ratatui::layout::Margin::new(
        u16::from(area.width > 4) * 2,
        u16::from(area.height > 10),
    ));
    let running = job.running();
    let actions = actions(&job.stage);
    let needed: usize = actions.iter().map(|(label, _)| label.width() + 5).sum();
    let stacked = needed.saturating_sub(1) > content.width as usize;
    let footer_rows = if stacked { actions.len() as u16 } else { 1 };
    let footer_y = content.bottom().saturating_sub(footer_rows).max(content.y);
    let version = if job.server.version.is_empty() {
        "an older version".to_string()
    } else {
        job.server.version.clone()
    };
    line(
        f,
        content,
        content.y,
        format!(
            "Update {} · {version} → {}",
            job.server.name,
            crate::install::VERSION
        ),
        style.add_modifier(Modifier::BOLD),
    );
    let (text, error) = message(app, focused);
    let error_style = style.fg(app.colors.ui.error_text_color(style.bg.unwrap()));
    let lines = App::wrap_setting_text_for_width(&text, content.width.max(1) as usize);
    let message_rows = (lines.len() as u16).clamp(1, 4);
    if content.height > 3 {
        f.render_widget(
            Paragraph::new(text)
                .style(if error { error_style } else { style })
                .wrap(Wrap { trim: false }),
            Rect::new(
                content.x,
                content.y + 1,
                content.width,
                message_rows.min(content.height - 2),
            ),
        );
    }
    let mut terminal_y = content.y + 2 + message_rows;
    if running && terminal_y < footer_y {
        let help = "If SSH asks to sign in, type here, then Enter. Ctrl+V pastes; Esc cancels.";
        let hints = App::wrap_setting_text_for_width(help, content.width.max(1) as usize);
        let available = footer_y.saturating_sub(terminal_y + 3).max(1) as usize;
        for hint in hints.iter().take(available) {
            line(
                f,
                content,
                terminal_y,
                hint,
                style.fg(app.colors.ui.description_color(style.bg.unwrap())),
            );
            terminal_y += 1;
        }
        terminal_y += 1;
    }
    if footer_y > terminal_y + 1 {
        let area = Rect::new(
            content.x,
            terminal_y,
            content.width,
            footer_y - terminal_y - 1,
        );
        let terminal_bg = app.colors.ui.bg_terminal;
        let border = app
            .colors
            .ui
            .focus_border
            .border(terminal_bg)
            .unwrap_or(app.colors.fg_accent_blue);
        let block = Block::bordered()
            .title(if running && focused {
                " Server · type here "
            } else {
                " Server output "
            })
            .style(
                Style::default()
                    .fg(app.colors.ui.fg_terminal)
                    .bg(terminal_bg),
            )
            .border_style(
                Style::default()
                    .fg(if running && focused {
                        border
                    } else {
                        app.colors.fg_dim
                    })
                    .bg(terminal_bg),
            );
        let viewport = block.inner(area);
        f.render_widget(block, area);
        let job = app.remote_update.as_mut().unwrap();
        if !app.rendering_inactive_editor && !viewport.is_empty() {
            job.resize(viewport.width, viewport.height);
        }
        let first_row = (job.grid.cursor_row + 1).saturating_sub(viewport.height as usize);
        let first_column = (job.grid.cursor_col + 1).saturating_sub(viewport.width as usize);
        job.rows.paint_viewport(
            f.buffer_mut(),
            &job.grid,
            viewport,
            &app.colors.ui,
            first_row,
            first_column,
        );
        if focused && job.signing_in() && job.grid.cursor_visible && !viewport.is_empty() {
            f.set_cursor_position((
                viewport.x
                    + (job.grid.cursor_col - first_column).min(viewport.width as usize - 1) as u16,
                viewport.y
                    + (job.grid.cursor_row - first_row).min(viewport.height as usize - 1) as u16,
            ));
        }
    }
    let focus = app.remote_update.as_ref().map_or(0, |job| job.focus);
    let mut x = content.x;
    let mut y = footer_y;
    for (index, &(label, action)) in actions.iter().enumerate() {
        let width = (label.width() as u16 + 4).min(content.width);
        if y < content.bottom() {
            button(
                f,
                app,
                Rect::new(x, y, width, 1),
                label,
                action,
                index == 0 && !running,
                focused && !running && focus == index,
                true,
            );
        }
        if stacked {
            y = y.saturating_add(1);
        } else {
            x = x.saturating_add(width + 1);
        }
    }
}

/// Keys go to SSH while a command runs, and move between buttons after.
pub(crate) fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    let Some(job) = &mut app.remote_update else {
        return true;
    };
    if job.signing_in() {
        if (key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('v' | 'V')))
            || (key.modifiers.contains(KeyModifiers::SHIFT) && key.code == KeyCode::Insert)
        {
            match crate::clipboard::get_text() {
                Ok(text) => job.send_paste(&text),
                Err(error) => app.notify_warn(format!("Could not paste into SSH: {error}")),
            }
        } else {
            job.send_key(key);
        }
        return true;
    }
    if job.running() || key.kind == KeyEventKind::Repeat {
        return true;
    }
    let count = actions(&job.stage).len();
    match key.code {
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
            let reverse = key.code == KeyCode::BackTab
                || key.code == KeyCode::Left
                || key.modifiers.contains(KeyModifiers::SHIFT);
            job.focus = (job.focus.min(count - 1) + if reverse { count - 1 } else { 1 }) % count;
        }
        KeyCode::Enter => {
            let action = actions(&job.stage)[job.focus.min(count - 1)].1;
            crate::ui_remote_targets::activate(app, action);
        }
        _ => {}
    }
    true
}

pub(crate) fn paste(app: &mut App, text: &str) {
    if let Some(job) = &mut app.remote_update
        && job.signing_in()
    {
        job.send_paste(text);
    }
}
