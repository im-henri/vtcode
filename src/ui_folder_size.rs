//! The Folder Size tab: the total, then one row per direct subfolder, largest
//! first. Numbers come first and the name last, so the table is only as wide
//! as its longest name. Opening a row scans into that folder; right-click
//! offers reveal, copy and delete.
use crate::{
    app::{ActivePane, App},
    folder_size::{EntryKind, Hit, Outcome, Row, describe_counts, format_total, group},
    ui_folder_browser::format_size,
};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use std::time::{Duration, Instant};

const DOUBLE_CLICK: Duration = Duration::from_millis(500);
const SIZE: usize = 9;
const SHARE: usize = 6;
const FILES: usize = 9;
const GAP: &str = "  ";
const HINT: &str = "Enter open · Backspace up · Del delete · F5 rescan · right-click for more";

fn bar(fraction: f64, width: usize) -> (String, String) {
    const PARTS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let eighths = (fraction.clamp(0.0, 1.0) * width as f64 * 8.0).round() as usize;
    let mut filled = "█".repeat(eighths / 8);
    if eighths % 8 != 0 {
        filled.push(PARTS[eighths % 8]);
    }
    let track = "░".repeat(width.saturating_sub(filled.chars().count()));
    (filled, track)
}

fn right(text: &str, width: usize) -> String {
    format!("{text:>width$}")
}

struct Palette {
    bg: Color,
    fg: Color,
    dim: Color,
    accent: Color,
    error: Color,
}

pub(crate) fn draw_tab(f: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.folder_size_rows();
    let focused = app.active_pane == ActivePane::Editor;
    let mouse = (app.mouse_col, app.mouse_row);
    let colors = &app.colors;
    let bg = colors.bg_editor;
    let palette = Palette {
        bg,
        fg: colors.ui.workbench_text_color(bg),
        dim: colors.ui.description_color(bg),
        accent: colors
            .ui
            .readable_foreground(colors.fg_accent_blue, bg, 3.0),
        error: colors.ui.error_text_color(bg),
    };
    let Some(scan) = app.folder_size.as_mut() else {
        return;
    };
    scan.last_draw = Instant::now();
    scan.area = Some(area);
    scan.hits.clear();
    f.render_widget(Block::default().style(Style::default().bg(bg)), area);
    if area.width < 24 || area.height < 6 {
        return;
    }
    let inner = Rect::new(area.x + 1, area.y, area.width - 2, area.height);
    let width = inner.width as usize;
    let mut y = inner.y;
    let total = scan.progress.total();
    let elapsed = scan
        .finished
        .as_ref()
        .map_or_else(|| scan.started.elapsed(), |(elapsed, _)| *elapsed);
    let seconds = format!("{:.1} s", elapsed.as_secs_f64());

    // Title, then the buttons right after it rather than at the far edge.
    let heading = match &scan.finished {
        None => "Calculating",
        Some((_, Outcome::Cancelled)) => "Cancelled",
        Some((_, Outcome::Failed(_))) => "Failed",
        Some((_, Outcome::Complete)) => "Folder size",
    };
    let mut buttons = vec![(" Rescan ", Hit::Rescan)];
    if scan.running() {
        buttons.insert(0, (" Cancel ", Hit::Cancel));
    }
    let buttons_width: usize = buttons.iter().map(|(label, _)| label.len() + 1).sum();
    let label_room = width.saturating_sub(heading.len() + 2 + buttons_width + 1);
    let label = crate::ui_pickers::truncate_to_width(&scan.label, label_room);
    let title_width = heading.len() + 2 + unicode_width::UnicodeWidthStr::width(label.as_str());
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                heading,
                Style::default().fg(palette.fg).add_modifier(Modifier::BOLD),
            ),
            Span::raw(GAP),
            Span::styled(label, Style::default().fg(palette.dim)),
        ])),
        Rect::new(inner.x, y, inner.width, 1),
    );
    let mut x = inner.x + title_width as u16 + 2;
    for (label, hit) in buttons {
        let rect = Rect::new(x, y, label.len() as u16, 1);
        if rect.right() > inner.right() {
            break;
        }
        f.render_widget(
            Paragraph::new(label).style(
                crate::ui_widgets::action_button_style(
                    colors,
                    bg,
                    hit == Hit::Rescan && !scan.running(),
                    rect.contains(mouse.into()),
                    true,
                )
                .add_modifier(Modifier::BOLD),
            ),
            rect,
        );
        scan.hits.push((rect, hit));
        x = rect.right() + 1;
    }
    y += 1;

    // One line with the total and its details.
    let total_text = match &scan.finished {
        Some((_, Outcome::Cancelled)) => format!("At least {}", format_size(total.bytes)),
        _ => format_total(total.bytes),
    };
    let details = match &scan.finished {
        None => format!(" · {} so far · {seconds}", describe_counts(&total)),
        Some((_, Outcome::Complete)) => format!(
            " · {} on disk · {} · {seconds}",
            format_size(total.allocated),
            describe_counts(&total)
        ),
        Some(_) => format!(" · {} counted · {seconds}", describe_counts(&total)),
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                total_text,
                Style::default().fg(palette.fg).add_modifier(Modifier::BOLD),
            ),
            Span::styled(details, Style::default().fg(palette.dim)),
        ])),
        Rect::new(inner.x, y, inner.width, 1),
    );
    y += 1;

    // A note only when there is something to say.
    let note = match &scan.finished {
        Some((_, Outcome::Failed(message))) => Some((message.clone(), palette.error)),
        Some((_, Outcome::Cancelled)) => Some((
            "Stopped before the end; the sizes below are incomplete.".to_owned(),
            palette.dim,
        )),
        Some(_) if total.unreadable > 0 => Some((
            format!(
                "{} folders could not be read and are not counted.",
                group(total.unreadable)
            ),
            palette.dim,
        )),
        Some(_) if total.skipped > 0 => Some((
            format!(
                "{} linked or mounted folders were not entered.",
                group(total.skipped)
            ),
            palette.dim,
        )),
        _ => None,
    };
    if let Some((note, color)) = note {
        f.render_widget(
            Paragraph::new(crate::ui_pickers::truncate_to_width(&note, width))
                .style(Style::default().fg(color)),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
    y += 1;

    // The table: size, share, bar, files, then the name.
    let bar_width = width
        .saturating_sub(SIZE + SHARE + FILES + 3 * GAP.len() + 24)
        .min(20);
    let fixed = SIZE + SHARE + FILES + 4 * GAP.len() + bar_width;
    let names: Vec<String> = rows.iter().map(|row| row_name(row)).collect();
    let longest = names
        .iter()
        .map(|name| unicode_width::UnicodeWidthStr::width(name.as_str()))
        .max()
        .unwrap_or(0)
        .max(4);
    let table_width = (fixed + longest + 1).min(width) as u16;
    let name_width = (table_width as usize).saturating_sub(fixed);
    let header = format!(
        "{}{GAP}{}{GAP}{:bar_width$}{GAP}{}{GAP}Name",
        right("Size", SIZE),
        right("Share", SHARE),
        "",
        right("Files", FILES),
    );
    f.render_widget(
        Paragraph::new(crate::ui_pickers::truncate_to_width(&header, width)).style(
            Style::default()
                .fg(palette.dim)
                .add_modifier(Modifier::BOLD),
        ),
        Rect::new(inner.x, y, inner.width, 1),
    );
    y += 1;

    let hint_row = inner.bottom() - 1;
    let show_hint = hint_row > y + 2;
    let list_bottom = if show_hint {
        hint_row - 1
    } else {
        inner.bottom()
    };
    let visible = list_bottom.saturating_sub(y) as usize;
    scan.visible_rows = visible;
    scan.selected = scan.selected.min(rows.len().saturating_sub(1));
    scan.scroll = scan.scroll.min(rows.len().saturating_sub(visible));
    let ui = &colors.ui;
    for (index, (row, name)) in rows
        .iter()
        .zip(&names)
        .enumerate()
        .skip(scan.scroll)
        .take(visible)
    {
        let rect = Rect::new(inner.x, y + (index - scan.scroll) as u16, table_width, 1);
        let selected = index == scan.selected;
        let style = ui.list_row_style(
            ui.sidebar_foreground,
            bg,
            selected,
            focused,
            rect.contains(mouse.into()),
        );
        let text_color = |muted: bool| {
            if selected || !muted {
                Style::default()
            } else {
                Style::default().fg(palette.dim)
            }
        };
        let mut spans = Vec::new();
        let summary = match row {
            Row::Parent => None,
            Row::Entry(entry) => Some(entry.summary),
        };
        if let Some(summary) = summary {
            let fraction = if total.bytes == 0 {
                0.0
            } else {
                summary.bytes as f64 / total.bytes as f64
            };
            let (filled, track) = bar(fraction, bar_width);
            spans.push(Span::raw(right(&format_size(summary.bytes), SIZE)));
            spans.push(Span::raw(GAP));
            spans.push(Span::styled(
                right(&format!("{:.1}%", fraction * 100.0), SHARE),
                text_color(true),
            ));
            spans.push(Span::raw(GAP));
            spans.push(Span::styled(
                filled,
                if selected {
                    Style::default()
                } else {
                    Style::default().fg(palette.accent)
                },
            ));
            spans.push(Span::styled(track, Style::default().fg(palette.dim)));
            spans.push(Span::raw(GAP));
            spans.push(Span::styled(
                right(&group(summary.files), FILES),
                text_color(true),
            ));
            spans.push(Span::raw(GAP));
        } else {
            spans.push(Span::raw(" ".repeat(fixed)));
        }
        let muted = matches!(
            row,
            Row::Entry(entry) if entry.kind != EntryKind::Folder
        );
        spans.push(Span::styled(
            crate::ui_pickers::truncate_to_width(name, name_width),
            text_color(muted),
        ));
        f.render_widget(Paragraph::new(Line::from(spans)).style(style), rect);
        scan.hits.push((rect, Hit::Row(index)));
    }
    if rows.is_empty() && scan.finished.is_some() {
        f.render_widget(
            Paragraph::new("This folder is empty.").style(Style::default().fg(palette.dim)),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
    if show_hint {
        f.render_widget(
            Paragraph::new(crate::ui_pickers::truncate_to_width(HINT, width))
                .style(Style::default().fg(palette.dim).bg(palette.bg)),
            Rect::new(inner.x, hint_row, inner.width, 1),
        );
    }
}

fn row_name(row: &Row) -> String {
    match row {
        Row::Parent => "↑ ..".to_owned(),
        Row::Entry(entry) => match entry.kind {
            EntryKind::Folder => format!("▸ {}", entry.name),
            EntryKind::Files => "  (files in this folder)".to_owned(),
            EntryKind::Others => format!("  {} smaller items", entry.name),
        },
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
/// parent, Delete to remove a subfolder, F5 to rescan, Esc to cancel.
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
    let index = scan.selected;
    let selected = match key.code {
        KeyCode::Down => (index + 1).min(last),
        KeyCode::Up => index.saturating_sub(1),
        KeyCode::PageDown => (index + page).min(last),
        KeyCode::PageUp => index.saturating_sub(page),
        KeyCode::Home => 0,
        KeyCode::End => last,
        KeyCode::Enter | KeyCode::Right => {
            app.open_folder_size_row(index);
            return true;
        }
        KeyCode::Backspace | KeyCode::Left => {
            if let Some(parent) = app.folder_size_parent() {
                app.start_folder_size(parent);
            }
            return true;
        }
        KeyCode::Delete => {
            app.delete_folder_size_row(index);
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
        || app.context_menu_active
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
            if button == MouseButton::Left {
                crate::ui_panels::capture_pointer(app, button);
            }
            match (button, hit) {
                (MouseButton::Left, Some(Hit::Rescan)) => app.rescan_folder_size(),
                (MouseButton::Left, Some(Hit::Cancel)) => app.cancel_folder_size(),
                (MouseButton::Left, Some(Hit::Row(index))) => {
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
                (MouseButton::Right, Some(Hit::Row(index))) => {
                    let scan = app.folder_size.as_mut().unwrap();
                    scan.selected = index;
                    scan.last_click = None;
                    app.open_folder_size_context_menu(index, mouse.column, mouse.row);
                }
                _ => {}
            }
        }
        _ => {}
    }
    true
}
