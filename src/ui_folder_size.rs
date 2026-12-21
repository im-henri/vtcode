//! The Folder Size tab: the total, then one row per direct subfolder, largest
//! first, with its share of the total. Opening a row scans into that folder.
use crate::{
    app::{ActivePane, App},
    folder_size::{EntryKind, Hit, Outcome, Row, describe_counts, format_total, group},
    ui_folder_browser::format_size,
};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use std::time::{Duration, Instant};

/// Lines above the list: title, total, details, note, gap, column header.
const HEADER_ROWS: u16 = 6;
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

fn bar(fraction: f64, width: usize) -> String {
    const PARTS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let eighths = (fraction.clamp(0.0, 1.0) * width as f64 * 8.0).round() as usize;
    let mut text = "█".repeat(eighths / 8);
    if eighths % 8 != 0 {
        text.push(PARTS[eighths % 8]);
    }
    text
}

fn pad_left(text: &str, width: usize) -> String {
    format!("{text:>width$}")
}

pub(crate) fn draw_tab(f: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.folder_size_rows();
    let focused = app.active_pane == ActivePane::Editor;
    let mouse = (app.mouse_col, app.mouse_row);
    let colors = &app.colors;
    let bg = colors.bg_editor;
    let fg = colors.ui.workbench_text_color(bg);
    let dim = colors.ui.description_color(bg);
    let error = colors.ui.error_text_color(bg);
    let Some(scan) = app.folder_size.as_mut() else {
        return;
    };
    scan.last_draw = Instant::now();
    scan.area = Some(area);
    scan.hits.clear();
    f.render_widget(Block::default().style(Style::default().bg(bg)), area);
    if area.width < 20 || area.height < HEADER_ROWS + 1 {
        return;
    }
    let inner = Rect::new(area.x + 1, area.y, area.width - 2, area.height);
    let width = inner.width as usize;
    let line = |row: u16| Rect::new(inner.x, inner.y + row, inner.width, 1);
    let total = scan.progress.total();
    let elapsed = scan
        .finished
        .as_ref()
        .map_or_else(|| scan.started.elapsed(), |(elapsed, _)| *elapsed);
    let seconds = format!("{:.1} s", elapsed.as_secs_f64());

    // Title with the buttons on the right.
    let mut buttons = vec![(" Rescan ", Hit::Rescan)];
    if scan.running() {
        buttons.insert(0, (" Cancel ", Hit::Cancel));
    }
    let mut right = inner.right();
    for (label, hit) in buttons.iter().rev() {
        let label_width = label.chars().count() as u16;
        if right < inner.x + label_width + 12 {
            break;
        }
        right -= label_width;
        let rect = Rect::new(right, inner.y, label_width, 1);
        f.render_widget(
            Paragraph::new(*label).style(
                crate::ui_widgets::action_button_style(
                    colors,
                    bg,
                    *hit == Hit::Rescan && !scan.running(),
                    rect.contains(mouse.into()),
                    true,
                )
                .add_modifier(Modifier::BOLD),
            ),
            rect,
        );
        scan.hits.push((rect, *hit));
        right -= 1;
    }
    let title_width = right.saturating_sub(inner.x) as usize;
    let heading = match &scan.finished {
        None => "Calculating ",
        Some((_, Outcome::Cancelled)) => "Cancelled ",
        Some((_, Outcome::Failed(_))) => "Failed ",
        Some((_, Outcome::Complete)) => "Folder size ",
    };
    let label = crate::ui_pickers::truncate_to_width(
        &scan.label,
        title_width.saturating_sub(heading.len()),
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                heading,
                Style::default().fg(fg).add_modifier(Modifier::BOLD),
            ),
            Span::styled(label, Style::default().fg(dim)),
        ])),
        Rect::new(inner.x, inner.y, title_width as u16, 1),
    );

    // Total, details and a note.
    let total_text = match &scan.finished {
        Some((_, Outcome::Cancelled)) => format!("At least {}", format_size(total.bytes)),
        _ => format_total(total.bytes),
    };
    let details = match &scan.finished {
        None => format!("{} so far · {seconds}", describe_counts(&total)),
        Some((_, Outcome::Complete)) => format!(
            "{} on disk · {} · {seconds}",
            format_size(total.allocated),
            describe_counts(&total)
        ),
        Some(_) => format!("{} counted · {seconds}", describe_counts(&total)),
    };
    let (note, note_color) = match &scan.finished {
        None => ("Cancel stops the calculation.".to_owned(), dim),
        Some((_, Outcome::Failed(message))) => (message.clone(), error),
        Some((_, Outcome::Cancelled)) => (
            "Stopped before the end; the sizes below are incomplete.".to_owned(),
            dim,
        ),
        Some(_) if total.unreadable > 0 => (
            format!(
                "{} folders could not be read and are not counted.",
                group(total.unreadable)
            ),
            dim,
        ),
        Some(_) if total.skipped > 0 => (
            format!(
                "{} linked or mounted folders were not entered.",
                group(total.skipped)
            ),
            dim,
        ),
        Some(_) => (String::new(), dim),
    };
    for (row, text, color, bold) in [
        (1, total_text, fg, true),
        (2, details, fg, false),
        (3, note, note_color, false),
    ] {
        let mut style = Style::default().fg(color);
        if bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        f.render_widget(
            Paragraph::new(crate::ui_pickers::truncate_to_width(&text, width)).style(style),
            line(row),
        );
    }

    // Columns: name, bar, share, size, files.
    let size_width = 10;
    let share_width = 7;
    let files_width = if width >= 70 { 13 } else { 0 };
    let bar_width = (width / 5).min(24);
    let fixed = size_width + share_width + files_width + bar_width + 2;
    let name_width = width.saturating_sub(fixed).max(8);
    let header = format!(
        "{:<name_width$} {:<bar_width$}{}{}{}",
        "Name",
        "",
        pad_left("Share", share_width),
        pad_left("Size", size_width),
        if files_width > 0 {
            pad_left("Files", files_width)
        } else {
            String::new()
        },
    );
    f.render_widget(
        Paragraph::new(crate::ui_pickers::truncate_to_width(&header, width))
            .style(Style::default().fg(dim).add_modifier(Modifier::BOLD)),
        line(HEADER_ROWS - 1),
    );

    let visible = (area.height - HEADER_ROWS) as usize;
    scan.visible_rows = visible;
    scan.selected = scan.selected.min(rows.len().saturating_sub(1));
    scan.scroll = scan.scroll.min(rows.len().saturating_sub(visible));
    let ui = &colors.ui;
    for (offset, row) in rows.iter().enumerate().skip(scan.scroll).take(visible) {
        let rect = line(HEADER_ROWS + (offset - scan.scroll) as u16);
        let hovered = rect.contains(mouse.into());
        let style = ui.list_row_style(
            ui.sidebar_foreground,
            bg,
            offset == scan.selected,
            focused,
            hovered,
        );
        let (name, summary, muted) = match row {
            Row::Parent => ("↑ ..".to_owned(), None, false),
            Row::Entry(entry) => match entry.kind {
                EntryKind::Folder => (format!("▸ {}", entry.name), Some(entry.summary), false),
                EntryKind::Files => (
                    "  (files in this folder)".to_owned(),
                    Some(entry.summary),
                    true,
                ),
                EntryKind::Others => (
                    format!("  {} smaller items", entry.name),
                    Some(entry.summary),
                    true,
                ),
            },
        };
        let mut text = format!(
            "{:<name_width$}",
            crate::ui_pickers::truncate_to_width(&name, name_width)
        );
        if let Some(summary) = summary {
            let fraction = if total.bytes == 0 {
                0.0
            } else {
                summary.bytes as f64 / total.bytes as f64
            };
            text.push(' ');
            text.push_str(&format!("{:<bar_width$}", bar(fraction, bar_width)));
            text.push_str(&pad_left(&format!("{:.1}%", fraction * 100.0), share_width));
            text.push_str(&pad_left(&format_size(summary.bytes), size_width));
            if files_width > 0 {
                text.push_str(&pad_left(&group(summary.files), files_width));
            }
        }
        let mut style = style;
        if muted && offset != scan.selected {
            style = style.fg(dim);
        }
        f.render_widget(
            Paragraph::new(crate::ui_pickers::truncate_to_width(&text, width)).style(style),
            rect,
        );
        scan.hits.push((rect, Hit::Row(offset)));
    }
    if rows.is_empty() && scan.finished.is_some() {
        f.render_widget(
            Paragraph::new("This folder is empty.").style(Style::default().fg(dim)),
            line(HEADER_ROWS),
        );
    }
}

fn reveal(app: &mut App) {
    if let Some(scan) = &mut app.folder_size {
        let visible = scan.visible_rows.max(1);
        if scan.selected < scan.scroll {
            scan.scroll = scan.selected;
        } else if scan.selected >= scan.scroll + visible {
            scan.scroll = scan.selected + 1 - visible;
        }
    }
}

/// Arrows, paging, Enter or → to scan into a folder, Backspace or ← for the
/// parent, F5 to rescan and Esc to cancel a running scan.
pub(crate) fn key(app: &mut App, key: KeyEvent) -> bool {
    if app.active_pane != ActivePane::Editor
        || !app.folder_size_tab_active()
        || !key.modifiers.is_empty()
    {
        return false;
    }
    let count = app.folder_size_rows().len();
    let scan = app.folder_size.as_mut().unwrap();
    let page = scan.visible_rows.max(1);
    let last = count.saturating_sub(1);
    let selected = match key.code {
        KeyCode::Down => (scan.selected + 1).min(last),
        KeyCode::Up => scan.selected.saturating_sub(1),
        KeyCode::PageDown => (scan.selected + page).min(last),
        KeyCode::PageUp => scan.selected.saturating_sub(page),
        KeyCode::Home => 0,
        KeyCode::End => last,
        KeyCode::Enter | KeyCode::Right => {
            let index = scan.selected;
            app.open_folder_size_row(index);
            return true;
        }
        KeyCode::Backspace | KeyCode::Left => {
            if let Some(parent) = app.folder_size_parent() {
                app.start_folder_size(parent);
            }
            return true;
        }
        KeyCode::F(5) => {
            app.rescan_folder_size();
            return true;
        }
        KeyCode::Esc if scan.running() => {
            app.cancel_folder_size();
            return true;
        }
        _ => return false,
    };
    scan.selected = selected;
    reveal(app);
    true
}

pub(crate) fn tab_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    let point = (mouse.column, mouse.row).into();
    if !app.folder_size_tab_active()
        || crate::ui_modal::active(app).is_some()
        || app.menu_open
        || !app
            .folder_size
            .as_ref()
            .and_then(|scan| scan.area)
            .is_some_and(|area| area.contains(point))
    {
        return false;
    }
    let count = app.folder_size_rows().len();
    let scan = app.folder_size.as_mut().unwrap();
    match mouse.kind {
        MouseEventKind::Moved => app.mouse_hover_changed = true,
        MouseEventKind::ScrollUp => scan.scroll = scan.scroll.saturating_sub(3),
        MouseEventKind::ScrollDown => {
            scan.scroll = (scan.scroll + 3).min(count.saturating_sub(scan.visible_rows));
        }
        MouseEventKind::Down(button) => {
            app.active_pane = ActivePane::Editor;
            app.terminal_panel_focused = false;
            let hit = app
                .folder_size
                .as_ref()
                .unwrap()
                .hits
                .iter()
                .find_map(|(rect, hit)| rect.contains(point).then_some(*hit));
            crate::ui_panels::capture_pointer(app, button);
            if button != MouseButton::Left {
                return true;
            }
            match hit {
                Some(Hit::Rescan) => app.rescan_folder_size(),
                Some(Hit::Cancel) => app.cancel_folder_size(),
                Some(Hit::Row(index)) => {
                    let scan = app.folder_size.as_mut().unwrap();
                    let double = scan
                        .last_click
                        .is_some_and(|(row, at)| row == index && at.elapsed() <= DOUBLE_CLICK);
                    scan.selected = index;
                    scan.last_click = (!double).then(|| (index, Instant::now()));
                    if double {
                        app.open_folder_size_row(index);
                    }
                }
                None => {}
            }
        }
        _ => {}
    }
    true
}
