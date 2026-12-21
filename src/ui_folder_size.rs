//! A nonmodal card for a folder size calculation: running totals with a
//! Cancel button, then the result until the user closes it.
use crate::{
    app::App,
    folder_size::{Outcome, describe_counts, format_total},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    widgets::{Block, Borders, Clear, Paragraph},
};

pub(crate) fn draw(f: &mut Frame, app: &mut App) {
    // Stack above a deletion card rather than covering it.
    let floor = app
        .file_deletion
        .as_ref()
        .and_then(|deletion| deletion.area)
        .map(|area| area.y);
    let Some(scan) = &mut app.folder_size else {
        return;
    };
    scan.area = None;
    scan.button = None;
    scan.last_draw = std::time::Instant::now();
    let screen = f.area();
    let bottom = floor.unwrap_or(screen.bottom().saturating_sub(1));
    if screen.width < 16 || bottom < 5 {
        return;
    }
    let width = screen.width.saturating_sub(2).min(66);
    let height = bottom.saturating_sub(1).min(7);
    let area = Rect::new(
        screen.right().saturating_sub(width + 1),
        bottom.saturating_sub(height),
        width,
        height,
    );
    let bg = app.colors.ui.bg_panel;
    let fg = app.colors.ui.workbench_text_color(bg);
    let dim = app.colors.ui.description_color(bg);
    let summary = scan.counters.snapshot();
    let elapsed = scan
        .finished
        .as_ref()
        .map_or_else(|| scan.started.elapsed(), |(elapsed, _)| *elapsed);
    let seconds = format!("{:.1} s", elapsed.as_secs_f64());
    let (heading, total, detail) = match &scan.finished {
        None => (
            " Calculating folder size… ",
            format_total(summary.bytes),
            format!("{} so far · {seconds}", describe_counts(&summary)),
        ),
        Some((_, Outcome::Complete)) => {
            let on_disk = crate::ui_folder_browser::format_size(summary.allocated);
            (
                " Folder size ",
                format_total(summary.bytes),
                format!(
                    "{on_disk} on disk · {} · {seconds}",
                    describe_counts(&summary)
                ),
            )
        }
        Some((_, Outcome::Cancelled)) => (
            " Folder size cancelled ",
            format!(
                "At least {}",
                crate::ui_folder_browser::format_size(summary.bytes)
            ),
            format!("{} counted before cancelling", describe_counts(&summary)),
        ),
        Some((_, Outcome::Failed(error))) => (
            " Folder size failed ",
            error.clone(),
            format!("{} counted · {seconds}", describe_counts(&summary)),
        ),
    };
    let note = match &scan.finished {
        None => "Cancel stops the calculation.".to_owned(),
        Some(_) if summary.unreadable > 0 => format!(
            "{} folders could not be read and are not counted.",
            crate::folder_size::group(summary.unreadable)
        ),
        Some(_) if summary.skipped > 0 => format!(
            "{} linked or mounted folders were not entered.",
            crate::folder_size::group(summary.skipped)
        ),
        Some(_) => String::new(),
    };
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .title(heading)
            .style(Style::default().bg(bg).fg(fg)),
        area,
    );
    let inner = Rect::new(area.x + 1, area.y + 1, width - 2, height - 2);
    let lines = [
        (scan.label.as_str(), dim, false),
        (total.as_str(), fg, true),
        (detail.as_str(), fg, false),
        (note.as_str(), dim, false),
    ];
    // The bottom row belongs to the button.
    for (row, (text, color, bold)) in lines
        .iter()
        .take(inner.height.saturating_sub(1) as usize)
        .enumerate()
    {
        let text = crate::ui_pickers::truncate_to_width(text, inner.width as usize);
        let mut style = Style::default().fg(*color).bg(bg);
        if *bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        f.render_widget(
            Paragraph::new(text).style(style),
            Rect::new(inner.x, inner.y + row as u16, inner.width, 1),
        );
    }
    let label = if scan.finished.is_some() {
        " Close "
    } else {
        " Cancel "
    };
    let button = Rect::new(
        inner.right().saturating_sub(label.chars().count() as u16),
        inner.bottom() - 1,
        (label.chars().count() as u16).min(inner.width),
        1,
    );
    f.render_widget(
        Paragraph::new(label).style(
            crate::ui_widgets::action_button_style(
                &app.colors,
                bg,
                false,
                button.contains((app.mouse_col, app.mouse_row).into()),
                true,
            )
            .add_modifier(Modifier::BOLD),
        ),
        button,
    );
    scan.area = Some(area);
    scan.button = Some(button);
}

pub(crate) fn handle_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    // Modal/palette/menu surfaces above the card keep their input ownership.
    if crate::ui_modal::active(app).is_some()
        || app.palette.active
        || app.menu_open
        || app.context_menu_active
        || app.explorer_context_active
        || app.sc_context_active
    {
        return false;
    }
    let Some(scan) = &app.folder_size else {
        return false;
    };
    if !scan
        .area
        .is_some_and(|area| area.contains((mouse.column, mouse.row).into()))
    {
        return false;
    }
    app.mouse_col = mouse.column;
    app.mouse_row = mouse.row;
    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
        && scan
            .button
            .is_some_and(|area| area.contains((mouse.column, mouse.row).into()))
    {
        if scan.finished.is_some() {
            app.close_folder_size();
        } else {
            app.cancel_folder_size();
        }
    }
    true
}
