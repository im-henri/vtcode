use crate::app::{ActivePane, App, SidebarView};
use crate::app_search_fields::Filter;
use crate::text_input::TextInputId;
use crate::theme_workbench::ColorLayer;
use crate::ui_search_controls::{SearchControl, SearchScope, draw_button};
use crate::ui_widgets::{InputField, VerticalScrollbar};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph},
};

const SEARCH_TOGGLE_WIDTH: u16 = 3;
const SEARCH_TOGGLE_COUNT: u16 = 3;
const SEARCH_DIVIDER_GAP: u16 = 1;
const SEARCH_FORM_INSET: u16 = 3;
const SEARCH_MIN_WIDTH: u16 = 12;

#[derive(Clone, Copy)]
pub(crate) struct ScrollDrag {
    start_row: u16,
    start_offset: usize,
    grab: u16,
}

fn inset(r: Rect) -> Rect {
    Rect::new(
        r.x.saturating_add(SEARCH_FORM_INSET),
        r.y,
        r.width.saturating_sub(SEARCH_FORM_INSET + 2),
        1,
    )
}

struct FilterRows {
    filter: Filter,
    heading: Rect,
    button: Rect,
    paths: Rect,
    extensions: Option<(Rect, Rect)>,
}

/// Stack the inputs so both can use the sidebar width. On short panels
/// put the extension label on its input row to leave room for results.
fn filter_rows(app: &App, panel: Rect) -> ([FilterRows; 2], u16) {
    let first = 2 + u16::from(app.global_search_replace_visible);
    let split_count = app.search_extensions.iter().flatten().count() as u16;
    let compact = panel.height < first + 4 + 2 * split_count + 3;
    let mut y = panel.y.saturating_add(first);
    let mut next = || {
        let row = inset(Rect::new(panel.x, y, panel.width, 1));
        y = y.saturating_add(1);
        row
    };
    let rows = Filter::ALL.map(|filter| {
        let mut heading = next();
        let width = if heading.width >= 24 {
            7
        } else {
            3.min(heading.width)
        };
        heading.width -= width;
        let button = Rect::new(heading.right(), heading.y, width, 1);
        let paths = next();
        let extensions = filter.split(app).then(|| {
            let mut label = next();
            if compact {
                let mut field = label;
                label.width = label.width.min(4);
                field.x = label.right();
                field.width -= label.width;
                (label, field)
            } else {
                (label, next())
            }
        });
        FilterRows {
            filter,
            heading,
            button,
            paths,
            extensions,
        }
    });
    (rows, y)
}

pub(crate) fn search_results_start_y(app: &App, panel_area: Rect) -> u16 {
    filter_rows(app, panel_area).1.saturating_add(1)
}

pub(crate) fn field_at_row(app: &App, panel: Rect, row: u16) -> Option<(u8, u16)> {
    let offset = row.checked_sub(panel.y)?;
    if offset == 1 || offset == 2 && app.global_search_replace_visible {
        return Some(((offset - 1) as u8, inset(panel).x));
    }
    for group in filter_rows(app, panel).0 {
        if row == group.paths.y {
            return Some((group.filter.path_field(), group.paths.x));
        }
        if let Some((_, field)) = group.extensions
            && row == field.y
        {
            return Some((group.filter.extension_field(), field.x));
        }
    }
    None
}

fn results_area(app: &App, panel: Rect) -> Rect {
    let y = search_results_start_y(app, panel).min(panel.bottom());
    Rect::new(panel.x, y, panel.width, panel.bottom() - y)
}

fn results_scrollbar(app: &App, results: Rect) -> Option<VerticalScrollbar> {
    let count = app.global_search_results.row_count();
    let visible = usize::from(results.height);
    if visible == 0 || count <= visible || results.width <= 2 {
        return None;
    }
    let x = results.right() - 1 - u16::from(!app.sidebar_right);
    Some(VerticalScrollbar::new(
        x,
        results.y,
        results.height,
        count,
        app.global_search_scroll.min(count - visible),
    ))
}

fn visible_scrollbar(app: &App) -> Option<VerticalScrollbar> {
    if app.sidebar_view != SidebarView::Search
        || app.zen_mode
        || !app.sidebar_is_visible()
        || !app.has_open_folder()
    {
        return None;
    }
    let panel = app
        .explorer_area
        .filter(|panel| panel.width >= SEARCH_MIN_WIDTH)?;
    results_scrollbar(app, results_area(app, panel))
}

fn scroll_offset_at(bar: &VerticalScrollbar, row: u16, grab: u16) -> usize {
    let (_, thumb_height) = bar.thumb();
    let travel = bar.height - thumb_height;
    if travel == 0 {
        return bar.offset;
    }
    let top = row
        .saturating_sub(bar.top_y)
        .saturating_sub(grab.min(thumb_height - 1))
        .min(travel);
    let max_scroll = bar.total_rows - usize::from(bar.height);
    let travel = u128::from(travel);
    ((u128::from(top) * max_scroll as u128 + travel / 2) / travel) as usize
}

pub(crate) fn scrollbar_hover_changed(app: &App, previous: Position) -> bool {
    visible_scrollbar(app).is_some_and(|bar| {
        let area = bar.area();
        area.contains(previous) != area.contains((app.mouse_col, app.mouse_row).into())
    })
}

pub(crate) fn press_scrollbar(app: &mut App, column: u16, row: u16) -> bool {
    let Some(bar) = visible_scrollbar(app).filter(|bar| bar.area().contains((column, row).into()))
    else {
        return false;
    };
    let (thumb_top, thumb_height) = bar.thumb();
    let relative_row = row - bar.top_y;
    let (grab, offset) = if (thumb_top..thumb_top + thumb_height).contains(&relative_row) {
        (relative_row - thumb_top, bar.offset)
    } else {
        let grab = thumb_height / 2;
        (grab, scroll_offset_at(&bar, row, grab))
    };
    app.clear_drag_states();
    app.drag_start_pos = None;
    app.drag_has_moved = false;
    app.global_search_scroll = offset;
    app.global_search_scroll_drag = Some(ScrollDrag {
        start_row: row,
        start_offset: offset,
        grab,
    });
    true
}

pub(crate) fn captured_scrollbar_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    let Some(drag) = app.global_search_scroll_drag else {
        return false;
    };
    match mouse.kind {
        MouseEventKind::Down(_) => {
            app.global_search_scroll_drag = None;
            return false;
        }
        MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {}
        _ => return false,
    }
    if let Some(bar) = visible_scrollbar(app) {
        // A single painted thumb row can represent many scroll offsets.
        app.global_search_scroll = if mouse.row == drag.start_row {
            drag.start_offset
                .min(bar.total_rows - usize::from(bar.height))
        } else {
            scroll_offset_at(&bar, mouse.row, drag.grab)
        };
    }
    app.mouse_col = mouse.column;
    app.mouse_row = mouse.row;
    app.mouse_hover_changed = true;
    if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
        app.global_search_scroll_drag = None;
        app.update_sidebar_auto_hide(mouse);
    }
    true
}

/// Click targets for Match Case, Whole Word, and Regex. The final cell before
/// the sidebar divider is deliberately left empty so option buttons never
/// compete with the pane-resize handle.
pub(crate) fn search_toggle_areas(panel_area: Rect) -> [Rect; 3] {
    let divider_x = panel_area
        .x
        .saturating_add(panel_area.width.saturating_sub(1));
    let content_right = divider_x.saturating_sub(SEARCH_DIVIDER_GAP);
    let cluster_width = SEARCH_TOGGLE_WIDTH * SEARCH_TOGGLE_COUNT;
    let start = content_right
        .saturating_sub(cluster_width)
        .max(panel_area.x.saturating_add(1));
    [
        Rect::new(
            start,
            panel_area.y.saturating_add(1),
            SEARCH_TOGGLE_WIDTH,
            1,
        ),
        Rect::new(
            start.saturating_add(SEARCH_TOGGLE_WIDTH),
            panel_area.y.saturating_add(1),
            SEARCH_TOGGLE_WIDTH,
            1,
        ),
        Rect::new(
            start.saturating_add(SEARCH_TOGGLE_WIDTH * 2),
            panel_area.y.saturating_add(1),
            SEARCH_TOGGLE_WIDTH,
            1,
        ),
    ]
}

/// Refresh/stop, clear, and collapse-all actions in the Search header. Keeping the geometry
/// shared with mouse handling prevents the compact icon row from developing
/// invisible or overlapping hit targets.
pub(crate) fn search_header_action_areas(panel_area: Rect) -> [Rect; 3] {
    let right = panel_area
        .x
        .saturating_add(panel_area.width.saturating_sub(2));
    // Single-cell icons need odd-width buttons for equal padding on both
    // sides. Two-cell backgrounds appear shifted relative to their labels.
    let width = if panel_area.width >= 18 { 3 } else { 1 };
    let start = right.saturating_sub(width * 3);
    [
        Rect::new(start, panel_area.y, width, 1),
        Rect::new(start.saturating_add(width), panel_area.y, width, 1),
        Rect::new(start.saturating_add(width * 2), panel_area.y, width, 1),
    ]
}

pub(crate) fn draw_search_panel(f: &mut Frame, app: &mut App, area: Rect) {
    app.search_control_regions
        .retain(|button| button.scope != SearchScope::Workspace);
    let bg = app.colors.bg_sidebar;
    let fg = app.colors.ui.sidebar_text_color(bg);
    let dim = app.colors.ui.description_color(bg);
    f.render_widget(Block::default().style(Style::default().bg(bg)), area);
    if !app.has_open_folder() {
        app.remove_text_input_regions(|id| matches!(id, TextInputId::GlobalSearch(_)));
        f.render_widget(
            Paragraph::new(" Search")
                .style(Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD)),
            Rect::new(area.x, area.y, area.width, area.height.min(1)),
        );
        crate::ui_chrome::draw_empty_folder_state(f, app, area);
        return;
    }
    if area.height < 5 || area.width < SEARCH_MIN_WIDTH {
        return;
    }

    let row = |offset: u16| Rect::new(area.x, area.y.saturating_add(offset), area.width, 1);
    let results_area = results_area(app, area);

    f.render_widget(
        Paragraph::new(Span::styled(
            " Search",
            Style::default().fg(fg).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(bg)),
        row(0),
    );
    let header_actions = search_header_action_areas(area);
    let search_action = if app.bg_global_search_running {
        (SearchControl::Stop, "■", false)
    } else {
        (SearchControl::Refresh, "↻", false)
    };
    let actions = [
        search_action,
        (
            SearchControl::Clear,
            "×",
            app.global_search_query.is_empty() && app.global_search_results.is_empty(),
        ),
        (
            SearchControl::CollapseResults,
            app.global_search_all_files_toggle_label(),
            app.global_search_results.is_empty(),
        ),
    ];
    for (area, (control, label, disabled)) in header_actions.into_iter().zip(actions) {
        draw_button(
            f,
            app,
            SearchScope::Workspace,
            control,
            area,
            label,
            false,
            disabled,
        );
    }

    let replace_toggle_label = if app.global_search_replace_visible {
        "▾"
    } else {
        "▸"
    };
    draw_button(
        f,
        app,
        SearchScope::Workspace,
        SearchControl::ToggleReplace,
        Rect::new(area.x.saturating_add(1), row(1).y, 2, 1),
        replace_toggle_label,
        false,
        false,
    );
    let search_area = inset(row(1));
    let toggle_areas = search_toggle_areas(area);
    let toggle_start = toggle_areas[0].x.max(search_area.x);
    let search_field_area = Rect::new(
        search_area.x,
        search_area.y,
        toggle_start.saturating_sub(search_area.x),
        1,
    );
    draw_field(f, app, search_field_area, 0, "Search");
    let toggles = [
        (
            SearchControl::MatchCase,
            "Aa",
            app.global_search_case_sensitive,
        ),
        (SearchControl::WholeWord, "ab", app.global_search_whole_word),
        (SearchControl::Regex, ".*", app.global_search_regex),
    ];
    for (area, (control, label, active)) in toggle_areas.into_iter().zip(toggles) {
        draw_button(
            f,
            app,
            SearchScope::Workspace,
            control,
            area,
            label,
            active,
            false,
        );
    }

    if app.global_search_replace_visible {
        let replace_area = inset(row(2));
        let button_width = replace_area.width.min(4);
        let preserve_width = replace_area.width.saturating_sub(button_width).min(3);
        let field_area = Rect::new(
            replace_area.x,
            replace_area.y,
            replace_area
                .width
                .saturating_sub(button_width + preserve_width),
            1,
        );
        let button_area = Rect::new(
            field_area.right() + preserve_width,
            replace_area.y,
            button_width,
            1,
        );
        draw_field(f, app, field_area, 1, "Replace");
        let disabled = app.global_search_results.is_empty()
            || app.bg_global_search_running
            || app.bg_global_replace_running;
        let preserve_case = app.global_search_preserve_case;
        draw_button(
            f,
            app,
            SearchScope::Workspace,
            SearchControl::PreserveCase,
            Rect::new(field_area.right(), replace_area.y, preserve_width, 1),
            "AB",
            preserve_case,
            false,
        );
        draw_button(
            f,
            app,
            SearchScope::Workspace,
            SearchControl::ReplaceAll,
            button_area,
            "⇆",
            false,
            disabled,
        );
    }

    let (filters, summary_y) = filter_rows(app, area);
    let label_style = Style::default().fg(fg).bg(bg);
    for group in filters {
        let split = group.extensions.is_some();
        let (heading, example, extensions) = match (group.filter, split) {
            (Filter::Include, false) => ("files to include", "e.g. *.rs, src/**", ""),
            (Filter::Exclude, false) => ("files to exclude", "e.g. target, **/*.lock", ""),
            (Filter::Include, true) => ("paths to include", "e.g. src/**, tests", "e.g. rs, toml"),
            (Filter::Exclude, true) => ("paths to exclude", "e.g. target, build", "e.g. lock, log"),
        };
        let heading = if group.heading.width < heading.len() as u16 {
            match group.filter {
                Filter::Include => "include",
                Filter::Exclude => "exclude",
            }
        } else {
            heading
        };
        f.render_widget(
            Paragraph::new(heading).style(label_style),
            group.heading.intersection(area),
        );
        let button_label = match (split, group.button.width >= 7) {
            (false, true) => "Split",
            (true, true) => "Join",
            (false, false) => "⊞",
            (true, false) => "⊟",
        };
        draw_button(
            f,
            app,
            SearchScope::Workspace,
            SearchControl::SplitFilter(group.filter),
            group.button.intersection(area),
            button_label,
            split,
            false,
        );
        draw_field(
            f,
            app,
            group.paths.intersection(area),
            group.filter.path_field(),
            example,
        );
        if let Some((label, field)) = group.extensions {
            let text = if label.width < 15 {
                "ext"
            } else {
                "file extensions"
            };
            f.render_widget(
                Paragraph::new(text).style(label_style),
                label.intersection(area),
            );
            draw_field(
                f,
                app,
                field.intersection(area),
                group.filter.extension_field(),
                extensions,
            );
        }
    }

    let count = app.global_search_results.len();
    let files = app.global_search_results.file_count();
    let summary = if let Some(error) = &app.global_search_error {
        format!(" {error}")
    } else if app.global_search_query.is_empty() {
        String::new()
    } else if app.bg_global_search_running && count == 0 {
        " Searching…".to_string()
    } else if app.global_search_stopped && count == 0 {
        " Search stopped".to_string()
    } else if count == 0 {
        " No results found".to_string()
    } else {
        format!(
            " {count} result{} in {files} file{}{}",
            if count == 1 { "" } else { "s" },
            if files == 1 { "" } else { "s" },
            if app.global_search_stopped {
                " (stopped)"
            } else if app.global_search_truncated {
                " (truncated)"
            } else {
                ""
            }
        )
    };
    f.render_widget(
        Paragraph::new(Span::styled(
            summary,
            Style::default().fg(if app.global_search_error.is_some() {
                app.colors.fg_error
            } else {
                dim
            }),
        ))
        .style(Style::default().bg(bg)),
        Rect::new(area.x, summary_y, area.width, 1).intersection(area),
    );
    draw_results(f, app, results_area);
}

fn draw_field(f: &mut Frame, app: &mut App, area: Rect, field: u8, placeholder: &str) {
    if area.is_empty() {
        return;
    }
    let focused = app.global_search_active && app.search_focus_field == field;
    let input_bg = app
        .colors
        .ui
        .input_style(app.colors.bg_sidebar)
        .bg
        .unwrap_or(app.colors.bg_sidebar);
    let edge = (if focused {
        app.colors.ui.focus_border
    } else {
        app.colors.ui.input_colors.border
    })
    .border(input_bg)
    .unwrap_or(input_bg);
    let prefix = if focused { "▏" } else { " " };
    let index = field as usize;
    let text = app.global_search_field_text(field);
    let cursor = app.global_search_field_cursors[index];
    let anchor = app.global_search_field_selection_anchors[index];
    let cursor_glyph = if focused && app.cursor_visible {
        "│"
    } else {
        ""
    };
    let hit_map = InputField::new(text)
        .viewport(app.text_input_viewport(TextInputId::GlobalSearch(field)))
        .theme_colors(&app.colors)
        .prefix_decoration(prefix, edge)
        .placeholder_text(placeholder)
        .cursor_marker(cursor_glyph)
        .cursor_pos(cursor)
        .selection_range(if focused {
            App::inline_selection_range(cursor, anchor)
        } else {
            None
        })
        .render(f, area);
    app.register_text_input(TextInputId::GlobalSearch(field), hit_map);
}

fn draw_results(f: &mut Frame, app: &mut App, area: Rect) {
    app.search_control_regions.retain(|button| {
        !matches!(
            button.control,
            SearchControl::DismissResult(_, _) | SearchControl::ReplaceResult(_, _)
        )
    });
    if area.height == 0 || app.global_search_results.is_empty() {
        return;
    }
    let bg = app.colors.bg_sidebar;
    // A faint wash of the sidebar text color separates file headers on both
    // light and dark themes without competing with selection or hover fills.
    let header_bg = match app.colors.ui.sidebar_text_color(bg) {
        Color::Rgb(r, g, b) => ColorLayer::rgba(r, g, b, 16).over(bg).unwrap_or(bg),
        _ => bg,
    };
    let active = app.active_pane == ActivePane::Explorer && app.sidebar_view == SidebarView::Search;
    let total_rows = app.global_search_results.row_count();
    let visible = area.height as usize;
    let max_scroll = total_rows.saturating_sub(visible);
    app.global_search_scroll = app.global_search_scroll.min(max_scroll);
    let scroll = app.global_search_scroll;
    let viewport = scroll..scroll.saturating_add(visible);
    let scrollbar = results_scrollbar(app, area);
    let seam_width = u16::from(!app.sidebar_right);
    let leading_seam_width = u16::from(app.sidebar_right);
    let result_area = Rect::new(
        area.x.saturating_add(leading_seam_width),
        area.y,
        area.width
            .saturating_sub(leading_seam_width)
            .saturating_sub(seam_width)
            .saturating_sub(u16::from(scrollbar.is_some())),
        area.height,
    );
    let mut items = Vec::with_capacity(visible);
    let mut actions = Vec::with_capacity(visible);
    let action_width = result_area.width.min(3);
    let replace_width = if app.global_search_replace_visible {
        result_area.width.saturating_sub(action_width).min(3)
    } else {
        0
    };
    let text_area = Rect::new(
        result_area.x,
        result_area.y,
        result_area
            .width
            .saturating_sub(action_width + replace_width),
        result_area.height,
    );
    let revision = app.global_search_results.revision();
    let selected_row = app.global_search_selected_row();
    let preview = crate::ui_search_preview::Preview::new(app);
    for (visual_row, hit) in app.global_search_results.visible_rows(viewport) {
        let (index, header) = match hit {
            crate::search_results::SearchRow::Header(index) => (index, true),
            crate::search_results::SearchRow::Result(index) => (index, false),
        };
        let result = &app.global_search_results[index];
        if header {
            let row_area = Rect::new(
                result_area.x,
                result_area.y + (visual_row - scroll) as u16,
                result_area.width,
                1,
            );
            let hovered = row_area.contains((app.mouse_col, app.mouse_row).into());
            let selected = selected_row == Some(hit);
            let row_style = app.colors.ui.list_row_style(
                app.colors.ui.sidebar_foreground,
                if hovered { bg } else { header_bg },
                selected,
                active,
                hovered,
            );
            actions.push((
                hit,
                row_area,
                row_style,
                hovered || (selected && active && !app.global_search_active),
            ));
            let row_bg = row_style.bg.unwrap_or(bg);
            let dim = app.colors.ui.description_color(row_bg);
            let collapsed = app.is_global_search_file_collapsed(&result.file_path);
            let name = result
                .file_path
                .file_name()
                .and_then(|v| v.to_str())
                .unwrap_or("?");
            let dir = result
                .file_path
                .parent()
                .and_then(|p| p.strip_prefix(&app.explorer.root).ok())
                .map(|p| p.to_string_lossy())
                .unwrap_or_default();
            let count = app.global_search_results.file_matches(&result.file_path);
            items.push(
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if collapsed { "▶ " } else { "▼ " },
                        Style::default().fg(dim),
                    ),
                    Span::styled(name.to_string(), row_style),
                    Span::raw("  "),
                    Span::styled(format!(" {count} "), app.colors.ui.badge_style(row_bg)),
                    Span::styled(
                        if dir.is_empty() {
                            String::new()
                        } else {
                            format!("  {dir}")
                        },
                        Style::default().fg(dim),
                    ),
                ]))
                .style(row_style),
            );
            continue;
        }
        let selected = selected_row == Some(hit);
        let row_area = Rect::new(
            result_area.x,
            result_area.y + (visual_row - scroll) as u16,
            result_area.width,
            1,
        );
        let hovered = row_area.contains((app.mouse_col, app.mouse_row).into());
        let row_style = app.colors.ui.list_row_style(
            app.colors.ui.sidebar_foreground,
            bg,
            selected,
            active,
            hovered,
        );
        actions.push((
            hit,
            row_area,
            row_style,
            hovered || (selected && active && !app.global_search_active),
        ));
        let mut spans = vec![Span::raw("   ")];
        spans.extend(preview.spans(
            result,
            text_area.width.saturating_sub(3) as usize,
            row_style,
            &app.colors,
        ));
        items.push(ListItem::new(Line::from(spans)).style(row_style));
    }
    f.render_widget(List::new(items).style(Style::default().bg(bg)), text_area);
    for (hit, row, style, visible) in actions {
        let area = Rect::new(
            row.right().saturating_sub(action_width),
            row.y,
            action_width,
            1,
        );
        let replace_area = Rect::new(
            area.x.saturating_sub(replace_width),
            row.y,
            replace_width,
            1,
        );
        f.render_widget(Block::default().style(style), replace_area);
        if replace_width > 0
            && let crate::search_results::SearchRow::Result(index) = hit
        {
            let disabled = !app.can_replace_global_search_result(index);
            draw_button(
                f,
                app,
                SearchScope::Workspace,
                SearchControl::ReplaceResult(index, revision),
                replace_area,
                "↵",
                false,
                disabled,
            );
        }
        f.render_widget(Block::default().style(style), area);
        if visible {
            draw_button(
                f,
                app,
                SearchScope::Workspace,
                SearchControl::DismissResult(hit, revision),
                area,
                "×",
                false,
                false,
            );
        }
    }
    if let Some(bar) = scrollbar {
        let hovered = bar.area().contains((app.mouse_col, app.mouse_row).into());
        let dragging = app.global_search_scroll_drag.is_some();
        let (track, thumb) = app.colors.ui.scrollbar_colors(bg, hovered, dragging);
        bar.symbols('▐', '▐').colors(thumb, track, track).render(f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::GlobalSearchResult;
    use ratatui::{Terminal, backend::TestBackend};
    use std::path::PathBuf;

    #[test]
    fn search_fields_keep_long_text_and_mouse_targets_stable_while_the_cursor_blinks() {
        for theme in [
            crate::app_theme::EditorTheme::Dark,
            crate::app_theme::EditorTheme::Light,
        ] {
            for width in [24, 48] {
                for text in [
                    "abcdefghijklmnopqrstuvwxyz0123456789".repeat(3),
                    "find界e\u{301}👩‍💻".repeat(12),
                ] {
                    let mut app = App::test_new();
                    app.colors = theme.colors();
                    app.global_search_active = true;
                    app.global_search_replace_visible = true;
                    app.global_search_query = text.clone();
                    app.global_search_replace_query = text.clone();
                    app.search_include_pattern = text.clone();
                    app.search_exclude_pattern = text.clone();
                    app.global_search_field_cursors = [text.len(); 6];
                    let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
                    for field in 0..4 {
                        app.search_focus_field = field;
                        let mut baseline = None;
                        for visible in [true, false, true, false] {
                            app.cursor_visible = visible;
                            app.text_input_regions.clear();
                            terminal
                                .draw(|frame| {
                                    draw_search_panel(frame, &mut app, Rect::new(0, 0, width, 14))
                                })
                                .unwrap();
                            let symbols: Vec<_> = terminal
                                .backend()
                                .buffer()
                                .content
                                .iter()
                                .map(|cell| cell.symbol().to_string())
                                .collect();
                            let snapshot = (symbols, app.text_input_regions.clone());
                            if let Some(expected) = &baseline {
                                assert_eq!(
                                    &snapshot, expected,
                                    "blink moved search field {field} at width {width}"
                                );
                            } else {
                                baseline = Some(snapshot);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn scrolled_search_rows_match_full_render_with_collapsed_groups() {
        let mut app = App::test_new();
        // Compare document rows without a pointer hovering a different row in
        // each viewport. Hover is tied to screen coordinates, not file rows.
        app.mouse_col = u16::MAX;
        app.mouse_row = u16::MAX;
        app.global_search_results = (0..30)
            .map(|index| GlobalSearchResult {
                file_path: PathBuf::from(format!("src/file-{}.rs", index / 10)),
                line_num: index + 1,
                line_text: format!("row {index} needle").into(),
                col_start: 7,
                col_end: 13,
                context_before: None,
                context_after: None,
            })
            .collect();
        app.global_search_results
            .set_collapsed(std::path::Path::new("src/file-1.rs"), true);
        let mut full = Terminal::new(TestBackend::new(60, 40)).unwrap();
        full.draw(|f| draw_results(f, &mut app, Rect::new(0, 0, 60, 40)))
            .unwrap();
        for requested_scroll in [0, 7, 10, 15, usize::MAX] {
            app.global_search_scroll = requested_scroll;
            let mut cropped = Terminal::new(TestBackend::new(60, 8)).unwrap();
            cropped
                .draw(|f| draw_results(f, &mut app, Rect::new(0, 0, 60, 8)))
                .unwrap();
            assert_eq!(app.global_search_scroll, requested_scroll.min(15));
            // A scrollbar shifts the row actions left by one cell. Compare
            // the shared text area; action placement has separate hit tests.
            let text_width = 60
                - 1
                - 1
                - 3
                - if app.global_search_replace_visible {
                    3
                } else {
                    0
                };
            for y in 0..8 {
                for x in 0..text_width {
                    assert_eq!(
                        cropped.backend().buffer().cell((x, y)),
                        full.backend()
                            .buffer()
                            .cell((x, y + app.global_search_scroll as u16)),
                        "scroll={requested_scroll} cell=({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn scrolled_search_hover_uses_visible_rows_and_excludes_sidebar_seams() {
        use crate::theme_workbench::ColorLayer;
        for sidebar_right in [false, true] {
            let mut app = App::test_new();
            app.colors = crate::ui_control_visibility_tests::theme_with_popup_and_control_roles()
                .to_theme_colors();
            app.sidebar_right = sidebar_right;
            app.sidebar_view = SidebarView::Search;
            app.active_pane = ActivePane::Explorer;
            app.global_search_results = (0..30)
                .map(|index| GlobalSearchResult {
                    file_path: PathBuf::from("src/example.rs"),
                    line_num: index + 1,
                    line_text: format!("row{index} needle").into(),
                    col_start: 5,
                    col_end: 11,
                    context_before: None,
                    context_after: None,
                })
                .collect();
            app.global_search_scroll = 7;
            app.mouse_col = u16::MAX;
            app.mouse_row = u16::MAX;
            let area = Rect::new(10, 5, 60, 8);
            let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
            terminal
                .draw(|frame| draw_results(frame, &mut app, area))
                .unwrap();
            let position =
                crate::ui_control_visibility_tests::find_cell(terminal.backend().buffer(), "row6");
            assert_eq!(position.1, area.y);
            (app.mouse_col, app.mouse_row) = position;
            terminal
                .draw(|frame| draw_results(frame, &mut app, area))
                .unwrap();
            let cell = &terminal.backend().buffer()[position];
            assert_eq!(
                cell.bg,
                ColorLayer::rgba(80, 56, 72, 192)
                    .over(app.colors.bg_sidebar)
                    .unwrap()
            );
            assert_eq!(
                cell.fg,
                ColorLayer::rgba(221, 255, 204, 224).over(cell.bg).unwrap()
            );
            app.mouse_col = if sidebar_right {
                area.x
            } else {
                area.right() - 1
            };
            terminal
                .draw(|frame| draw_results(frame, &mut app, area))
                .unwrap();
            assert_eq!(
                terminal.backend().buffer()[position].bg,
                app.colors.bg_sidebar
            );
        }
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_search_panel_render() {
        let mut app = App::test_new();
        app.global_search_query = "needle".into();
        app.global_search_results = (0..10_000)
            .map(|index| GlobalSearchResult {
                file_path: PathBuf::from(format!("src/file-{}.rs", index / 100)),
                line_num: index + 1,
                line_text: format!("{} needle suffix", "source ".repeat(100)).into(),
                col_start: 701,
                col_end: 707,
                context_before: None,
                context_after: None,
            })
            .collect();
        app.global_search_scroll = 5_000;
        let mut terminal = Terminal::new(TestBackend::new(60, 30)).unwrap();
        let mut samples = Vec::new();
        for _ in 0..7 {
            app.text_input_regions.clear();
            let started = std::time::Instant::now();
            terminal
                .draw(|frame| draw_search_panel(frame, &mut app, Rect::new(0, 0, 60, 30)))
                .unwrap();
            samples.push(started.elapsed());
            assert_eq!(app.global_search_scroll, 5_000);
            std::hint::black_box(terminal.backend().buffer());
        }
        samples.sort();
        eprintln!("search_panel_render results=10000 median={:?}", samples[3]);
    }

    #[test]
    fn search_toggles_leave_a_safe_gap_before_the_divider() {
        let panel = Rect::new(10, 5, 30, 20);
        let toggles = search_toggle_areas(panel);
        let regex = toggles[2];
        let divider_x = panel.x + panel.width - 1;

        assert!(toggles.iter().all(|area| area.width == 3));
        assert_eq!(regex.x + regex.width, divider_x - 1);
    }

    #[test]
    fn renders_compact_vscode_search_structure() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

        let mut app = App::test_new();
        app.global_search_active = true;
        app.sidebar_view = crate::app::SidebarView::Search;
        app.global_search_query = "needle".into();
        app.global_search_field_cursors[0] = app.global_search_query.len();
        app.global_search_results = vec![GlobalSearchResult {
            file_path: PathBuf::from("src/main.rs"),
            line_num: 20,
            line_text: "    let needle = value;".into(),
            col_start: 8,
            col_end: 14,
            context_before: None,
            context_after: None,
        }]
        .into();
        let mut terminal = Terminal::new(TestBackend::new(48, 14)).unwrap();
        terminal
            .draw(|frame| draw_search_panel(frame, &mut app, Rect::new(0, 0, 48, 14)))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| {
            (0..48)
                .filter_map(|x| buffer.cell((x, y)))
                .map(|c| c.symbol())
                .collect::<String>()
        };
        assert!(row(0).contains("Search"));
        assert!(row(0).contains('↻'));
        assert!(row(0).contains('×'));
        assert!(row(0).contains('⊟'));
        assert!(row(3).contains("files to include"));
        assert!(row(4).contains("e.g. *.rs, src/**"));
        assert!(row(5).contains("files to exclude"));
        assert!(row(6).contains("e.g. target, **/*.lock"));
        assert!(row(7).contains("1 result in 1 file"));
        assert!(row(8).contains("main.rs"));
        assert!(row(9).contains("needle"));
        assert!(!row(0).contains('┌'));
        assert_eq!(buffer.cell((3, 1)).unwrap().symbol(), "▏");
        assert_eq!(
            buffer.cell((3, 1)).unwrap().fg,
            app.colors
                .ui
                .focus_border
                .over(app.colors.bg_input)
                .unwrap()
        );
        assert_eq!(buffer.cell((20, 1)).unwrap().bg, app.colors.bg_input);
        assert_eq!(buffer.cell((3, 3)).unwrap().fg, app.colors.ui.fg_sidebar);
        assert_eq!(buffer.cell((20, 4)).unwrap().bg, app.colors.bg_input);
        assert_eq!(app.text_input_regions.len(), 4);
        assert!(app.handle_background_text_input_mouse(
            MouseEventKind::Down(MouseButton::Left),
            6,
            1,
            KeyModifiers::NONE,
        ));
        assert_eq!(app.global_search_field_cursors[0], 2);
        assert!(app.handle_background_text_input_mouse(
            MouseEventKind::Down(MouseButton::Left),
            8,
            4,
            KeyModifiers::NONE,
        ));
        assert_eq!(app.search_focus_field, 2);
    }

    #[test]
    fn advanced_filters_are_always_visible() {
        let app = App::test_new();
        let panel = Rect::new(3, 7, 30, 20);
        assert_eq!(search_results_start_y(&app, panel), 15);
    }

    #[test]
    fn split_filters_keep_their_hit_targets_on_short_and_narrow_panels() {
        let mut app = App::test_new();
        app.search_extensions = [Some("rs".into()), Some("lock".into())];
        for (width, height) in [(16, 12), (25, 16), (48, 12), (48, 24)] {
            for replace in [false, true] {
                app.global_search_replace_visible = replace;
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let panel = Rect::new(0, 0, width, height);
                app.text_input_regions.clear();
                terminal
                    .draw(|frame| draw_search_panel(frame, &mut app, panel))
                    .unwrap();
                let mut last_y = 0;
                for field in [2, 4, 3, 5] {
                    let area = app
                        .text_input_area(TextInputId::GlobalSearch(field))
                        .unwrap();
                    assert!(area.y > last_y && area.y < search_results_start_y(&app, panel));
                    assert_eq!(field_at_row(&app, panel, area.y).unwrap().0, field);
                    assert!(area.right() < panel.right());
                    last_y = area.y;
                }
                assert!(search_results_start_y(&app, panel) < height);
            }
        }
    }

    #[test]
    fn overflowing_results_draw_a_sleek_scrollbar_inside_the_seam() {
        let mut app = App::test_new();
        app.sidebar_view = crate::app::SidebarView::Search;
        app.global_search_query = "match".into();
        app.global_search_results = (0..20)
            .map(|index| GlobalSearchResult {
                file_path: PathBuf::from("src/main.rs"),
                line_num: index + 1,
                line_text: format!("match {index}").into(),
                col_start: 0,
                col_end: 5,
                context_before: None,
                context_after: None,
            })
            .collect();
        app.global_search_scroll = 3;
        let width = 48;
        let height = 14;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();

        terminal
            .draw(|frame| draw_search_panel(frame, &mut app, Rect::new(0, 0, width, height)))
            .unwrap();

        let scrollbar_x = width - 2;
        let buffer = terminal.backend().buffer();
        assert!(
            (search_results_start_y(&app, buffer.area)..height).all(|y| {
                buffer
                    .cell((scrollbar_x, y))
                    .is_some_and(|cell| cell.symbol() == "▐")
            })
        );
    }
}
