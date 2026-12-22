use crate::{
    app::{ActivePane, App, SourceControlRepositoryState, TabKind},
    app_review_mode::ReviewView,
    diff_context::ContextExpansion,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Alignment, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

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
            (ReviewView::Changes, 5..) => "Queue",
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
    let message = match app.review_view() {
        Some(ReviewView::Files) => "Choose a file to read",
        Some(ReviewView::History) => "Choose a commit to inspect",
        _ => "Select a change, file, or commit",
    };
    draw_message(f, app, area, message);
}

fn draw_message(f: &mut Frame, app: &App, area: Rect, message: &str) {
    if area.is_empty() {
        return;
    }
    let style = Style::default()
        .bg(app.colors.bg_editor)
        .fg(app.colors.ui.description_color(app.colors.bg_editor));
    f.render_widget(Paragraph::new("").style(style), area);
    let padding = area.height / 3;
    f.render_widget(
        Paragraph::new(message)
            .style(style)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true }),
        Rect::new(area.x, area.y + padding, area.width, area.height - padding),
    );
}

pub(crate) fn draw_queue(f: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let header = Rect::new(area.x, area.y, area.width, 1);
    let toolbar = area.height >= 3 && area.width >= 5;
    let list_y = header.bottom() + u16::from(toolbar);
    let list = Rect::new(area.x, list_y, area.width, area.bottom() - list_y);
    let selected = app
        .review_mode
        .as_ref()
        .and_then(|mode| mode.queue.selection)
        .map(|(index, _)| index);
    let bg = app.colors.bg_sidebar;
    let mouse = Position::new(app.mouse_col, app.mouse_row);
    let mode = app.review_mode.as_mut().unwrap();
    mode.queue_area = Some(list);
    let queue = &mut mode.queue;
    let visible = usize::from(list.height);
    let max_scroll = queue.files.len().saturating_sub(visible);
    if queue.reveal
        && let Some(index) = selected
    {
        queue.scroll = queue
            .scroll
            .min(index)
            .max((index + 1).saturating_sub(visible));
    }
    queue.reveal = false;
    queue.scroll = queue.scroll.min(max_scroll);
    let count = if area.width < 23 {
        format!(" {} open · {} ✓", queue.pending, queue.reviewed)
    } else {
        format!(" {} to review · {} reviewed", queue.pending, queue.reviewed)
    };
    let theme = &app.colors.ui;
    f.render_widget(
        Paragraph::new(count).style(
            Style::default()
                .bg(theme.bg_section)
                .fg(theme.fg_section)
                .add_modifier(Modifier::BOLD),
        ),
        header,
    );
    if toolbar {
        let half = (area.width - 1) / 2;
        let (mark, unmark) = match half {
            19.. => ("Mark All Reviewed", "Mark All Unreviewed"),
            12.. => ("✓ Mark All", "○ Unmark All"),
            10.. => ("Mark All", "Unmark All"),
            5.. => ("✓ All", "○ All"),
            _ => ("✓", "○"),
        };
        let right = area.x + half + 1;
        for (button, action, label, available) in [
            (
                Rect::new(area.x, header.bottom(), half, 1),
                Action::MarkAll,
                mark,
                queue.pending > 0,
            ),
            (
                Rect::new(right, header.bottom(), area.right() - right, 1),
                Action::UnmarkAll,
                unmark,
                queue.marked_versions > 0,
            ),
        ] {
            let enabled = available && !queue.dirty;
            let style = theme.button_style(bg, false, enabled && button.contains(mouse), enabled);
            f.render_widget(
                Paragraph::new(label)
                    .style(style)
                    .alignment(Alignment::Center),
                button,
            );
            if enabled {
                mode.actions.push((button, action));
            }
        }
    }
    let scroll = queue.scroll;
    let files = queue.files.len();
    let show_scrollbar = files > visible && list.width >= 4 && visible > 0;
    let width = list.width.saturating_sub(u16::from(show_scrollbar));
    let entries = &app.review_mode.as_ref().unwrap().queue.files;
    let rows = entries
        .iter()
        .skip(scroll)
        .take(visible)
        .enumerate()
        .map(|(row, file)| {
            let y = list.y + row as u16;
            let rect = Rect::new(list.x, y, width, 1);
            let style = theme.list_row_style(
                theme.sidebar_foreground,
                bg,
                selected == Some(scroll + row),
                app.active_pane == ActivePane::Explorer,
                rect.contains(mouse),
            );
            let row_bg = style.bg.unwrap_or(bg);
            let first = file.versions[0]
                .or(file.versions[1])
                .and_then(|index| app.source_control_view_files().get(index));
            let mut spans = Vec::new();
            let marker = if file.directory {
                if app.source_control_folder_expanded(&file.path) {
                    " ▾ "
                } else {
                    " ▸ "
                }
            } else if file.done() {
                " ✓ "
            } else {
                " ○ "
            };
            let marker_fg = if file.done() {
                theme.git_status_color('A', row_bg)
            } else {
                theme.description_color(row_bg)
            };
            spans.push(Span::styled(marker, style.fg(marker_fg)));
            let path = std::path::Path::new(&file.path);
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&file.path);
            let name_space = usize::from(width.saturating_sub(5));
            let name = crate::ui_pickers::truncate_to_width(&app.git_path_label(name), name_space);
            let parent_space = name_space.saturating_sub(name.width());
            spans.push(Span::styled(name, style));
            if parent_space > 2
                && let Some(parent) = path.parent().and_then(|parent| parent.to_str())
                && !parent.is_empty()
            {
                spans.push(Span::styled(
                    format!(
                        "  {}",
                        crate::ui_pickers::truncate_to_width(
                            &app.git_path_label(parent),
                            parent_space - 2
                        )
                    ),
                    style.fg(theme.description_color(row_bg)),
                ));
            }
            let used: usize = spans.iter().map(Span::width).sum();
            spans.push(Span::styled(
                crate::helpers::spaces(usize::from(width).saturating_sub(used + 2)),
                style,
            ));
            if let Some(change) = first {
                let status = if change.status == '?' {
                    'U'
                } else {
                    change.status
                };
                spans.push(Span::styled(
                    format!(" {status}"),
                    style.fg(theme.git_status_color(change.status, row_bg)),
                ));
            }
            (rect, Line::from(spans))
        });
    for (rect, line) in rows {
        f.render_widget(Paragraph::new(line), rect);
    }
    if show_scrollbar {
        let (track, thumb) = theme.scrollbar_colors(bg, list.contains(mouse), false);
        crate::ui_widgets::VerticalScrollbar::new(
            list.right() - 1,
            list.y,
            list.height,
            files,
            scroll,
        )
        .symbols('▐', '▐')
        .colors(thumb, track, track)
        .render(f);
    }
}

pub(crate) fn queue_row(app: &App, col: u16, row: u16) -> Option<usize> {
    let mode = app.review_mode.as_ref()?;
    let area = mode
        .queue_area
        .filter(|area| area.contains((col, row).into()))?;
    let index = mode.queue.scroll + usize::from(row - area.y);
    (index < mode.queue.files.len() && !mode.queue.dirty).then_some(index)
}

pub(crate) fn scroll_queue(app: &mut App, down: bool) {
    let mode = app.review_mode.as_mut().unwrap();
    let visible = mode.queue_area.map_or(0, |area| usize::from(area.height));
    mode.queue.scroll = (if down {
        mode.queue.scroll.saturating_add(app.scroll_speed)
    } else {
        mode.queue.scroll.saturating_sub(app.scroll_speed)
    })
    .min(mode.queue.files.len().saturating_sub(visible));
}

pub(crate) fn queue_key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> bool {
    if !modifiers.is_empty() {
        return false;
    }
    let Some(mode) = &app.review_mode else {
        return false;
    };
    let page = mode
        .queue_area
        .map_or(1, |area| (area.height as isize).max(1));
    match code {
        KeyCode::Up => app.step_review_file(-1),
        KeyCode::Down => app.step_review_file(1),
        KeyCode::PageUp => app.step_review_file(-page),
        KeyCode::PageDown => app.step_review_file(page),
        KeyCode::Home => app.select_review_file(0),
        KeyCode::End => app.select_review_file(mode.queue.files.len().saturating_sub(1)),
        KeyCode::Enter => {
            if let Some((index, _)) = mode.queue.selection {
                app.select_review_file(index);
                app.active_pane = ActivePane::Editor;
            } else {
                app.step_review_file(1);
            }
        }
        _ => return false,
    }
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Mark,
    Unmark,
    MarkAll,
    UnmarkAll,
    Previous,
    Next,
    FullFile,
    ExpandContext {
        layout_id: u64,
        aligned_row: usize,
        expansion: ContextExpansion,
    },
    PreviousHunk,
    NextHunk,
    Edit,
    Version(bool),
}

impl Action {
    fn changes_review_status(self) -> bool {
        matches!(
            self,
            Self::Mark | Self::Unmark | Self::MarkAll | Self::UnmarkAll
        )
    }

    fn run(self, app: &mut App) {
        match self {
            Self::Mark => app.mark_reviewed_and_next(),
            Self::Unmark => app.unmark_reviewed(),
            Self::MarkAll => app.set_all_reviewed(true),
            Self::UnmarkAll => app.set_all_reviewed(false),
            Self::Previous => app.step_review_file(-1),
            Self::Next => app.step_review_file(1),
            Self::FullFile => {
                let patch = &mut app.review_mode.as_mut().unwrap().patch;
                patch.full_file = !patch.full_file;
                app.prepare_review_patch();
            }
            Self::ExpandContext {
                layout_id,
                aligned_row,
                expansion,
            } => {
                app.expand_review_gap(layout_id, aligned_row, expansion);
            }
            Self::PreviousHunk | Self::NextHunk => {
                app.execute_view_command(if self == Self::NextHunk {
                    "next_diff_hunk"
                } else {
                    "prev_diff_hunk"
                });
            }
            Self::Edit => app.edit_review_file(),
            Self::Version(staged) => {
                if let Some((index, _)) = app.review_mode.as_ref().unwrap().queue.selection {
                    app.inspect_review_version(index, staged);
                }
            }
        }
    }
}

pub(crate) fn action_at(app: &App, col: u16, row: u16) -> Option<(Rect, Action)> {
    if !app.in_change_review() {
        return None;
    }
    app.review_mode
        .as_ref()?
        .actions
        .iter()
        .find(|(area, _)| area.contains((col, row).into()))
        .copied()
}

pub(crate) fn click_action_at(app: &mut App, col: u16, row: u16) -> bool {
    let Some((_, action)) = action_at(app, col, row) else {
        return false;
    };
    app.clear_drag_states();
    app.drag_start_pos = None;
    if !action.changes_review_status() {
        app.sync_review_queue();
    }
    action.run(app);
    true
}

pub(crate) fn inspector_key(app: &mut App, key: KeyEvent) -> bool {
    if !app.in_change_review()
        || app.docked_terminal_has_focus()
        || !matches!(app.active_pane, ActivePane::Editor | ActivePane::Explorer)
    {
        return false;
    }
    let action = match (key.code, key.modifiers) {
        (KeyCode::Enter, KeyModifiers::CONTROL) => {
            if app.selected_review_is_marked() {
                Action::Unmark
            } else {
                Action::Mark
            }
        }
        (KeyCode::PageUp, KeyModifiers::ALT) => Action::Previous,
        (KeyCode::PageDown, KeyModifiers::ALT) => Action::Next,
        _ => return false,
    };
    if key.kind != KeyEventKind::Repeat || !action.changes_review_status() {
        if !action.changes_review_status() {
            app.sync_review_queue();
        }
        action.run(app);
    }
    true
}

pub(crate) fn draw_inspector(f: &mut Frame, app: &mut App, area: Rect) {
    app.editor_area = Some(area);
    app.viewport = Some(area);
    app.code_area = None;
    app.gutter_area = None;
    app.minimap_area = None;
    app.scrollbar_area = None;
    app.h_scrollbar_area = None;
    if area.is_empty() {
        return;
    }
    let base = Style::default().bg(app.colors.bg_editor);
    f.render_widget(Paragraph::new("").style(base), area);
    let Some(change) = app.selected_review_change().cloned() else {
        if app.active_pane == ActivePane::Editor {
            app.active_pane = ActivePane::Explorer;
        }
        let queue = &app.review_mode.as_ref().unwrap().queue;
        let message = if queue
            .files
            .iter()
            .any(|entry| entry.directory && !app.source_control_folder_expanded(&entry.path))
        {
            "Expand an untracked folder to review its files".into()
        } else if queue.reviewed > 0 {
            format!("Review complete · {} files reviewed", queue.reviewed)
        } else {
            match app.source_control_repository_state {
                SourceControlRepositoryState::Available => "No changes to review",
                SourceControlRepositoryState::Checking | SourceControlRepositoryState::Loading => {
                    "Finding changes…"
                }
                SourceControlRepositoryState::Disabled => "Enable Source Control to review changes",
                SourceControlRepositoryState::Failed => "Check the repository message in the queue",
                _ => "Open a Git repository to review changes",
            }
            .into()
        };
        draw_message(f, app, area, &message);
        return;
    };
    app.prepare_review_patch();
    let mode = app.review_mode.as_ref().unwrap();
    let Some((entry, staged)) = mode.queue.selected() else {
        return;
    };
    let selected = mode.queue.selection.unwrap().0;
    let ready = app
        .active_diff_tab_id()
        .is_some_and(|id| app.is_review_diff_preview(TabKind::Diff(id)))
        && app.should_render_diff_for_active_editor();
    let can_mark = app.can_mark_reviewed();
    let comparison = if staged {
        "HEAD → Index"
    } else {
        "Index → Working Tree"
    };
    let path = app.git_path_label(&change.path);
    let path = crate::ui_workspaces::escaped(&path);
    let header = if let Some(old) = &change.original_path {
        format!(
            " {} → {path}",
            crate::ui_workspaces::escaped(&app.git_path_label(old))
        )
    } else {
        format!(" {path}")
    };
    let fg = app.colors.ui.editor_text_color(app.colors.bg_editor);
    f.render_widget(
        Paragraph::new(header).style(base.fg(fg).add_modifier(Modifier::BOLD)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    let mut hits = Vec::new();
    if area.height >= 2 {
        let row = Rect::new(area.x, area.y + 1, area.width, 1);
        let full = area.width >= 72;
        let medium = area.width >= 45;
        let context = if mode.patch.full_file {
            "Changed Lines"
        } else {
            "Full File"
        };
        let review_status = if entry.reviewed[usize::from(staged)] {
            (
                Action::Unmark,
                if row.width >= 8 { " Unmark " } else { " ↶ " },
                !mode.queue.dirty,
                false,
            )
        } else {
            (
                Action::Mark,
                if medium { " ✓ Mark & Next " } else { " ✓ " },
                can_mark,
                can_mark,
            )
        };
        let buttons = [
            review_status,
            (
                Action::Previous,
                if full { " ‹ File " } else { " ‹ " },
                selected > 0,
                false,
            ),
            (
                Action::Next,
                if full { " File › " } else { " › " },
                selected + 1 < mode.queue.files.len(),
                false,
            ),
            (
                Action::FullFile,
                if medium { context } else { " ± " },
                ready,
                false,
            ),
            (
                Action::PreviousHunk,
                " ↑ ",
                ready && !app.diff_render_cache.hunks.is_empty(),
                false,
            ),
            (
                Action::NextHunk,
                " ↓ ",
                ready && !app.diff_render_cache.hunks.is_empty(),
                false,
            ),
            (
                Action::Edit,
                if full {
                    " Open in Editor ↗ "
                } else {
                    " ↗ "
                },
                change.status != 'D' && !change.directory,
                false,
            ),
        ];
        draw_actions(f, app, row, &buttons, &mut hits);
    }
    if area.height >= 3 {
        let row = Rect::new(area.x, area.y + 2, area.width, 1);
        let mut x = row.x;
        if entry.versions.iter().all(Option::is_some) {
            let buttons = [
                (Action::Version(false), " Unstaged ", true, !staged),
                (Action::Version(true), " Staged ", true, staged),
            ];
            x = draw_actions(f, app, row, &buttons, &mut hits);
        }
        let message = if ready {
            format!(
                " {comparison}   ·   {} hunks",
                app.diff_render_cache.hunks.len()
            )
        } else {
            format!(" {comparison}")
        };
        f.render_widget(
            Paragraph::new(message)
                .style(base.fg(app.colors.ui.description_color(app.colors.bg_editor))),
            Rect::new(x, row.y, row.right().saturating_sub(x), 1),
        );
    }
    let header_rows = area.height.min(3);
    let body = Rect::new(
        area.x,
        area.y + header_rows,
        area.width,
        area.height - header_rows,
    );
    app.viewport = Some(body);
    if ready && !app.diff_render_cache.hunks.is_empty() {
        app.refresh_file_search_view(app.active_group);
        crate::ui_diff_display::draw_inline_diff(f, app, body);
        crate::diff_context::draw_context_buttons(
            f,
            app,
            body,
            |area, aligned_row, _, expansion| {
                hits.push((
                    area,
                    Action::ExpandContext {
                        layout_id: app.diff_render_cache.layout_id,
                        aligned_row,
                        expansion,
                    },
                ));
            },
        );
    } else if change.directory {
        let message = if app.source_control_folder_loading(&change.path) {
            "Reading untracked files…"
        } else if app.source_control_folder_expanded(&change.path) {
            "Choose a file inside this folder"
        } else {
            "Press Enter on the folder in the queue to expand it"
        };
        draw_message(f, app, body, message);
    } else if change.is_unmerged() {
        draw_message(
            f,
            app,
            body,
            "Merge conflict · open in Editor to inspect the resolution",
        );
    } else if ready {
        draw_message(f, app, body, "This change has no text differences");
    } else if app.editor().is_some_and(|editor| editor.load_failed) {
        draw_message(
            f,
            app,
            body,
            "Comparison unavailable · see Output for details",
        );
    } else if can_mark {
        draw_message(f, app, body, "Text diff unavailable for this change");
    } else {
        crate::ui_loading::draw_diff(f, app, body);
    }
    app.review_mode.as_mut().unwrap().actions.extend(hits);
}

fn draw_actions(
    f: &mut Frame,
    app: &App,
    row: Rect,
    buttons: &[(Action, &str, bool, bool)],
    hits: &mut Vec<(Rect, Action)>,
) -> u16 {
    let mut x = row.x;
    let mouse = (app.mouse_col, app.mouse_row).into();
    for &(action, label, enabled, selected) in buttons {
        let width = label.width() as u16;
        if x.saturating_add(width) > row.right() {
            continue;
        }
        let area = Rect::new(x, row.y, width, 1);
        let style = app.colors.ui.button_style(
            app.colors.bg_editor,
            selected,
            enabled && area.contains(mouse),
            enabled,
        );
        f.render_widget(Paragraph::new(label).style(style), area);
        if enabled {
            hits.push((area, action));
        }
        x += width;
    }
    x
}
