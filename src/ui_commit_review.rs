//! File cards in a single scrolling review. There are no nested vertical
//! scroll regions: the native diff renderer paints only each visible slice.
use super::text::FilePart;
use super::*;
use crate::{
    commit_review::{
        CONTEXT_STEP, Card, ContextButton, ContextExpansion, DiffSide, Geometry, HorizontalDrag,
    },
    ui_editor_highlight::{HScrollbarParams, draw_horizontal_scrollbar},
};
use ratatui::{layout::Position, widgets::Clear};

const FILE_ACTION_WIDTH: u16 = 3;

fn file_button_label(version: FileVersion, width: u16) -> &'static str {
    match (width, version) {
        (90.., _) => version.label(),
        (55.., FileVersion::Current) => "Current",
        (55.., FileVersion::Commit) => "Commit",
        (55.., FileVersion::Parent) => "Parent",
        (18.., FileVersion::Current) => "▤",
        (21.., FileVersion::Commit) => "◆",
        (21.., FileVersion::Parent) => "↑",
        _ => "",
    }
}

pub(super) fn draw_controls(f: &mut Frame, app: &App, view: &InspectorLayout) {
    let details = &app.commit_details;
    let context = details.diff_context;
    let bg = app.colors.bg_editor;
    let count = details
        .context_draft
        .clone()
        .unwrap_or_else(|| context.lines.to_string());
    let count = if count.is_empty() { "_".into() } else { count };
    let mode = if crate::commit_review::mode(app, view.files.width) == crate::app::DiffMode::Inline
    {
        "Side by Side"
    } else {
        "Inline"
    };
    for (action, area, label) in [
        (
            15,
            view.expand_all,
            if view.expand_all.width < 10 {
                "+All"
            } else {
                "Expand all"
            }
            .into(),
        ),
        (
            16,
            view.collapse_all,
            if view.collapse_all.width < 10 {
                "−All"
            } else {
                "Collapse all"
            }
            .into(),
        ),
        (9, view.diff_toggle, mode.to_string()),
        (11, view.diff_changes, "Changes".to_string()),
        (12, view.context_less, "−".to_string()),
        (13, view.context_more, "+".to_string()),
        (14, view.context_count, count),
        (6, view.hunk_previous, "↑".to_string()),
        (7, view.hunk_next, "↓".to_string()),
    ] {
        let selected =
            action == 11 && context.changes_only && details.review.expanded_context.is_empty();
        let focused = details.focus == Focus::Action(action);
        let style = app.colors.ui.button_style(
            bg,
            selected,
            focused || area.contains((app.mouse_col, app.mouse_row).into()),
            enabled(app, action),
        );
        row(
            f,
            area,
            if area.width <= 5 {
                format!(" {label}")
            } else {
                format!(" {label} ")
            },
            if focused {
                style.add_modifier(Modifier::UNDERLINED)
            } else {
                style
            },
        );
    }
    row(
        f,
        view.context_label,
        "± ",
        Style::default()
            .fg(app.colors.ui.description_color(bg))
            .bg(bg),
    );
}

pub(super) fn can_focus_file(app: &App, files: Rect, version: FileVersion) -> bool {
    !files.is_empty()
        && !file_button_label(version, files.width.saturating_sub(1)).is_empty()
        && app
            .commit_details
            .selected_file()
            .is_some_and(|file| app.can_open_commit_file(file, version))
}

/// Anchor the viewport by file and local row when asynchronous data replaces
/// estimated heights above it. Loading a previous card must not move the code
/// the user is reading.
fn cards(app: &mut App, area: Rect, filtered: &[usize]) -> Vec<Card> {
    let review = &mut app.commit_details.review;
    let mut start = 0usize;
    let mut positions = Vec::with_capacity(filtered.len());
    for &file in filtered {
        let height = review.height(file);
        positions.push((file, start, height));
        start = start.saturating_add(height);
    }
    review.total = start;
    if let Some(anchor) = review.visible.first()
        && let Some((_, current, _)) = positions.iter().find(|(file, _, _)| *file == anchor.file)
        && !review.reveal
    {
        review.scroll = review
            .scroll
            .saturating_add(*current)
            .saturating_sub(anchor.start);
    }
    if review.reveal {
        if let Some((_, start, _)) = positions
            .iter()
            .find(|(file, _, _)| Some(*file) == filtered.get(app.commit_details.selected).copied())
        {
            review.scroll = *start;
        }
        review.reveal = false;
    }
    review.scroll = review
        .scroll
        .min(review.total.saturating_sub(area.height as usize));
    let first = review.scroll;
    let end = first.saturating_add(area.height as usize);
    let mut visible = Vec::new();
    for (file, start, height) in positions {
        if start.saturating_add(height) <= first {
            continue;
        }
        if start >= end {
            break;
        }
        let y = area.y + start.saturating_sub(first) as u16;
        // A sticky header identifies a long diff while its beginning is above
        // the viewport. It belongs to the card, never a floating modal popup.
        let header = Rect::new(
            area.x,
            y,
            area.width.saturating_sub(1),
            1.min(area.bottom().saturating_sub(y)),
        );
        let bottom = area.y.saturating_add(
            (start.saturating_add(height).saturating_sub(first)).min(area.height as usize) as u16,
        );
        let body_y = header.bottom().min(bottom);
        let body = Rect::new(
            area.x + u16::from(area.width > 2),
            body_y,
            area.width.saturating_sub(3),
            bottom.saturating_sub(body_y).saturating_sub(1),
        );
        let mut right = header.right();
        let mut file_buttons = [Rect::default(); 3];
        for version in FileVersion::ALL.into_iter().rev() {
            let label = file_button_label(version, header.width);
            if !label.is_empty() {
                let width = label.width() as u16 + 2;
                right -= width;
                file_buttons[version as usize] = Rect::new(right, y, width, header.height);
            }
        }
        let open = if header.width >= 12 {
            Rect::new(
                right - FILE_ACTION_WIDTH,
                y,
                FILE_ACTION_WIDTH,
                header.height,
            )
        } else {
            Rect::default()
        };
        visible.push(Card {
            file,
            start,
            header,
            body,
            open,
            file_buttons,
            // The sticky header has its own screen row. Use the full offset
            // in the body so its last row fits above a horizontal scrollbar.
            first_row: first.saturating_sub(start),
            ..Default::default()
        });
    }
    visible
}

fn header(f: &mut Frame, app: &App, card: &Card, selected: bool) {
    let file = &app.commit_details.data.files[card.file];
    let bg = app.colors.bg_editor;
    let style = app.colors.ui.list_row_style(
        app.colors.ui.widget_foreground,
        bg,
        selected,
        matches!(app.commit_details.focus, Focus::Files | Focus::OpenFile(_)),
        card.header.contains((app.mouse_col, app.mouse_row).into()),
    );
    let row_bg = style.bg.unwrap_or(bg);
    let fg = style.fg.unwrap_or(app.colors.fg_text);
    let status = app.colors.ui.git_status_color(file.status, row_bg);
    let stats = if file.binary {
        "binary".into()
    } else {
        format!("+{} −{}", file.added, file.deleted)
    };
    let actions_width = card.open.width + card.file_buttons.iter().map(|b| b.width).sum::<u16>();
    let text_space = card.header.width.saturating_sub(5 + actions_width);
    let stats_width = stats.width() as u16 + 2;
    let stats_width = if text_space >= stats_width + 8 {
        stats_width
    } else {
        0
    };
    let text_width = text_space - stats_width;
    let expanded = !app.commit_details.review.collapsed.contains(&card.file);
    let path = if let Some(old) = &file.old_path {
        format!("{old} → {}", file.path)
    } else {
        file.path.clone()
    };
    let spans = vec![
        Span::styled(if expanded { " ▾ " } else { " ▸ " }, style),
        Span::styled(
            file.status.to_string(),
            style.fg(if selected { fg } else { status }),
        ),
        Span::styled(" ", style),
        Span::styled(
            display_path(&path, text_width as usize),
            style.add_modifier(Modifier::BOLD),
        ),
    ];
    f.render_widget(Paragraph::new(Line::from(spans)).style(style), card.header);
    if stats_width > 0 {
        let area = Rect::new(
            card.header.right() - actions_width - stats_width,
            card.header.y,
            stats_width,
            card.header.height,
        );
        let spans = if file.binary {
            vec![Span::styled(" binary ", style)]
        } else {
            vec![
                Span::styled(
                    format!(" +{}", file.added),
                    style.fg(if selected {
                        fg
                    } else {
                        app.colors.ui.git_status_color('A', row_bg)
                    }),
                ),
                Span::styled(
                    format!(" −{} ", file.deleted),
                    style.fg(if selected {
                        fg
                    } else {
                        app.colors.ui.git_status_color('D', row_bg)
                    }),
                ),
            ]
        };
        f.render_widget(Paragraph::new(Line::from(spans)).style(style), area);
    }
    row(
        f,
        card.open,
        if app.commit_details.review.errors.contains_key(&card.file) {
            " ↻ "
        } else {
            " ↗ "
        },
        app.colors.ui.button_style(
            row_bg,
            false,
            card.open.contains((app.mouse_col, app.mouse_row).into()),
            !file.binary,
        ),
    );
    for version in FileVersion::ALL {
        let button = card.file_button(version);
        let focused = selected && app.commit_details.focus == Focus::OpenFile(version);
        let mut button_style = app.colors.ui.button_style(
            row_bg,
            false,
            focused || button.contains((app.mouse_col, app.mouse_row).into()),
            app.can_open_commit_file(card.file, version),
        );
        if focused {
            button_style = button_style.add_modifier(Modifier::UNDERLINED);
        }
        let label = file_button_label(version, card.header.width);
        row(f, button, format!(" {label} "), button_style);
    }
}

fn draw_context_buttons(f: &mut Frame, app: &App, card: &Card, buttons: &mut Vec<ContextButton>) {
    let cache = &app.diff_render_cache;
    let Some(full) = &app.commit_details.diff_full_cache else {
        return;
    };
    let scroll = &app.diff_inline_scroll;
    let bg = app.colors.bg_dark;
    let point = (app.mouse_col, app.mouse_row).into();
    for offset in 0..scroll.text_area.height {
        let logical = scroll.wrap.row_at(scroll.row + usize::from(offset)).logical;
        let aligned_row = if scroll.aligned {
            logical
        } else if let Some(entry) = cache.inline_rows.get(logical) {
            entry.aligned_row
        } else {
            continue;
        };
        let Some(gap) = cache.context_gap(aligned_row) else {
            continue;
        };
        let area = Rect::new(
            card.body.x,
            scroll.text_area.y + offset,
            card.body.width.saturating_sub(1),
            1,
        )
        .intersection(card.body);
        if area.is_empty() {
            continue;
        }
        f.render_widget(Clear, area);
        f.render_widget(Block::default().style(Style::default().bg(bg)), area);

        let count = gap.len();
        let from_start = count > CONTEXT_STEP && gap.start > 0;
        let from_end = count > CONTEXT_STEP && gap.end < full.rows.len();
        let down = format!(" +{CONTEXT_STEP} ↓ ");
        let up = format!(" ↑ +{CONTEXT_STEP} ");
        let step_space =
            usize::from(from_start) * (down.width() + 1) + usize::from(from_end) * (up.width() + 1);
        let noun = if count == 1 { "line" } else { "lines" };
        let label = format!(" +{count} common {noun} ");
        let compact = format!(" +{count} ");
        let available = usize::from(area.width);
        let (label, show_steps) = if label.width() + step_space <= available {
            (label, true)
        } else if compact.width() + step_space <= available {
            (compact, true)
        } else if label.width() <= available {
            (label, false)
        } else {
            (compact, false)
        };
        let total = label.width() + if show_steps { step_space } else { 0 };
        let mut x = area.x + available.saturating_sub(total) as u16 / 2;
        for (visible, expansion, label) in [
            (show_steps && from_start, ContextExpansion::FromStart, down),
            (true, ContextExpansion::All, label),
            (show_steps && from_end, ContextExpansion::FromEnd, up),
        ] {
            if !visible {
                continue;
            }
            let width = (label.width() as u16).min(area.right().saturating_sub(x));
            let button = Rect::new(x, area.y, width, 1);
            let style = app
                .colors
                .ui
                .button_style(bg, false, button.contains(point), true);
            row(f, button, label, style);
            buttons.push(ContextButton {
                area: button,
                file: card.file,
                aligned_row,
                gap: gap.clone(),
                expansion,
            });
            x = button.right().saturating_add(1);
        }
    }
}

fn draw_file_scrollbars(f: &mut Frame, app: &App, card: &Card) {
    for bar in card.scrollbars.iter().flatten() {
        let active = app
            .commit_details
            .review
            .horizontal_drag
            .is_some_and(|drag| drag.file == card.file && drag.bar.same_track(*bar));
        draw_horizontal_scrollbar(
            f,
            HScrollbarParams {
                area: bar.area,
                total_width: bar.total,
                visible_width: usize::from(bar.area.width),
                scroll: bar.offset,
                bg_editor: if bar.side == DiffSide::Original {
                    app.colors.bg_dark
                } else {
                    app.colors.bg_editor
                },
                hovered: app.terminal_has_focus
                    && bar.area.contains((app.mouse_col, app.mouse_row).into()),
                active,
                colors: &app.colors.ui,
            },
        );
    }
}

pub(super) fn draw(
    f: &mut Frame,
    app: &mut App,
    view: &InspectorLayout,
    text_blocks: &mut Vec<TextBlock>,
) {
    let area = view.files;
    app.commit_details.review.context_buttons.clear();
    if area.is_empty() {
        return;
    }
    let filtered = app.commit_details.filtered_files();
    let bg = app.colors.bg_editor;
    let muted = Style::default()
        .fg(app.colors.ui.description_color(bg))
        .bg(bg);
    let message = if app.commit_details.loading {
        Some("Loading commit changes…")
    } else if app.commit_details.error.is_some() {
        Some("Could not load commit. Click to retry · R")
    } else if app.commit_details.data.files.is_empty() {
        Some("No file changes in this commit")
    } else if filtered.is_empty() {
        Some("No matching files. Esc clears the filter.")
    } else {
        None
    };
    if let Some(message) = message {
        let mut lines = wrapped(message, area.width as usize);
        if let Some(error) = &app.commit_details.error {
            lines.extend(wrapped(error, area.width as usize));
        }
        f.render_widget(
            Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>()).style(muted),
            area,
        );
        text_blocks.push(TextBlock::capture(f, Section::Notice, [area]));
        app.commit_details.review.visible.clear();
        return;
    }
    let mode = crate::commit_review::mode(app, area.width);
    let context = app.commit_details.diff_context;
    let width = area.width.saturating_sub(3);
    let wrap = app
        .editor()
        .map_or((app.default_word_wrap, app.word_wrap_column), |editor| {
            (editor.word_wrap, editor.word_wrap_column)
        });
    if app.commit_details.review.mode != Some(mode) {
        app.commit_details.review.mode = Some(mode);
        app.commit_details.review.heights.clear();
    }
    app.prepare_commit_review_context();
    if let Some(file) = app.commit_details.diff_file
        && app.commit_details.diff_full_cache.is_some()
    {
        let mut scroll = std::mem::take(&mut app.diff_inline_scroll);
        if let Some(editor) = app.editor() {
            let height = crate::commit_review::file_height(
                &mut scroll,
                &app.diff_render_cache,
                editor,
                mode,
                width,
                app.diff_split_ratio,
                &app.animation_settings,
            );
            app.commit_details.review.heights.insert(file, height);
        }
        app.diff_inline_scroll = scroll;
    }
    let review = &mut app.commit_details.review;
    for (&file, view) in &mut review.cached {
        let expanded = review
            .expanded_context
            .get(&file)
            .map_or(&[][..], Vec::as_slice);
        let height = view.review_height(
            context,
            expanded,
            mode,
            width,
            wrap,
            &app.animation_settings,
        );
        review.heights.insert(file, height);
    }
    // Native keyboard/search navigation keeps the target row in the outer
    // viewport; ordinary wheel scrolling never follows an unchanged caret.
    if app.commit_details.focus == Focus::Diff
        && let (Some(file), Some(editor)) = (app.commit_details.diff_file, app.editor())
        && app.commit_details.review.caret.is_some_and(|previous| {
            previous
                != (
                    file,
                    editor.cursor_line,
                    if wrap.0 { editor.cursor_col } else { 0 },
                )
        })
    {
        let logical = if mode == crate::app::DiffMode::SideBySide {
            app.diff_render_cache
                .aligned_row_for_target_line(editor.cursor_line)
        } else {
            app.diff_render_cache
                .inline_text_row_for_target_line(editor.cursor_line)
                .unwrap_or_else(|| {
                    app.diff_render_cache
                        .inline_row_for_target_line(editor.cursor_line)
                })
        };
        let row = app
            .diff_inline_scroll
            .wrap
            .row_for_column(logical, false, editor.cursor_col);
        let start: usize = filtered
            .iter()
            .take_while(|index| **index != file)
            .map(|index| app.commit_details.review.height(*index))
            .sum();
        let target = start.saturating_add(row).saturating_add(2);
        let review = &mut app.commit_details.review;
        if target < review.scroll.saturating_add(2) {
            review.scroll = target.saturating_sub(2);
        } else if target
            >= review
                .scroll
                .saturating_add(area.height as usize)
                .saturating_sub(2)
        {
            review.scroll = target
                .saturating_add(3)
                .saturating_sub(area.height as usize);
        }
    }
    let mut visible = cards(app, area, &filtered);
    let selected = app.commit_details.selected_file();
    let original = app.commit_details.diff_file;
    let editor_area = app.editor_area;
    let inactive = app.rendering_inactive_editor;
    let cursor = app.cursor_visible;
    let mut selected_geometry = Geometry::default();
    let mut selected_body = Rect::default();
    let mut context_buttons = std::mem::take(&mut app.commit_details.review.context_buttons);
    for card in &mut visible {
        let file_selected = selected == Some(card.file);
        header(f, app, card, file_selected);
        // The disclosure remains an immediate click target beside the text.
        let gutter = card.header.width.min(3);
        let labels = Rect::new(
            card.header.x + gutter,
            card.header.y,
            card.header.width - gutter,
            card.header.height,
        );
        text_blocks.push(TextBlock::capture(
            f,
            Section::File(card.file, FilePart::Header),
            [labels],
        ));
        if app.commit_details.review.collapsed.contains(&card.file) {
            continue;
        }
        if card.body.is_empty() {
            continue;
        }
        let ready = app.activate_commit_review_file(card.file);
        if ready {
            app.prepare_commit_review_context();
            app.diff_mode = mode;
            app.commit_details.review.paint_row = Some(card.first_row);
            app.cursor_visible = cursor && file_selected && app.commit_details.focus == Focus::Diff;
            app.rendering_inactive_editor = inactive || !file_selected;
            if mode == crate::app::DiffMode::SideBySide {
                crate::ui_diff_display::draw_side_by_side_diff(f, app, card.body);
            } else {
                crate::ui_diff_display::draw_inline_diff(f, app, card.body);
            }
            let first_button = context_buttons.len();
            draw_context_buttons(f, app, card, &mut context_buttons);
            if first_button < context_buttons.len() {
                text_blocks.push(TextBlock::capture(
                    f,
                    Section::File(card.file, FilePart::Body),
                    context_buttons[first_button..]
                        .iter()
                        .map(|button| button.area),
                ));
            }
            card.scrollbars = crate::commit_review::capture_scrollbars(
                app,
                mode == crate::app::DiffMode::SideBySide,
            );
            draw_file_scrollbars(f, app, card);
            // Use one scrollbar for the review, not one thumb per file.
            if let Some(bar) = app.scrollbar_area.take() {
                f.render_widget(Block::default().style(Style::default().bg(bg)), bar);
            }
            card.geometry = Geometry::capture(app);
            if file_selected {
                selected_geometry = card.geometry;
                selected_body = card.body;
            }
            // Each card owns its request key/cancellation token when suspended.
            // Identical frames neither allocate a job nor re-highlight a file.
            app.refresh_current_editor_highlights_async();
            app.commit_details.review.paint_row = None;
            app.rendering_inactive_editor = inactive;
            app.cursor_visible = cursor;
        } else {
            let file = &app.commit_details.data.files[card.file];
            let text = if file.binary {
                "Binary file changed · no text diff"
            } else if let Some(error) = app.commit_details.review.errors.get(&card.file) {
                error
            } else if app.commit_details.review.pending == Some(card.file) {
                "Loading diff…"
            } else {
                "Diff will load when visible…"
            };
            f.render_widget(
                Paragraph::new(
                    wrapped(text, card.body.width as usize)
                        .into_iter()
                        .map(Line::from)
                        .collect::<Vec<_>>(),
                )
                .style(muted),
                card.body,
            );
            text_blocks.push(TextBlock::capture(
                f,
                Section::File(card.file, FilePart::Body),
                [card.body],
            ));
        }
        if area.width > 2 {
            let border = app.colors.ui.readable_foreground(
                app.colors
                    .ui
                    .widget_border
                    .border(bg)
                    .unwrap_or(app.colors.fg_dim),
                bg,
                4.5,
            );
            for y in card.header.bottom()..card.body.bottom() {
                for x in [area.x, area.right() - 2] {
                    if let Some(cell) = f.buffer_mut().cell_mut((x, y)) {
                        cell.set_symbol("│")
                            .set_style(Style::default().fg(border).bg(bg));
                    }
                }
            }
        }
    }
    if let Some(file) = selected.filter(|file| app.commit_details.review.cached.contains_key(file))
    {
        app.activate_commit_review_file(file);
    } else if let Some(file) =
        original.filter(|file| app.commit_details.review.cached.contains_key(file))
    {
        app.activate_commit_review_file(file);
    }
    selected_geometry.install(app);
    app.editor_area = editor_area;
    app.diff_mode = mode;
    app.commit_details.review.caret = app.commit_details.diff_file.and_then(|file| {
        app.editor().map(|editor| {
            (
                file,
                editor.cursor_line,
                if wrap.0 { editor.cursor_col } else { 0 },
            )
        })
    });
    app.commit_details.layout.as_mut().unwrap().patch = selected_body;
    app.commit_details.review.visible = visible;
    app.commit_details.review.context_buttons = context_buttons;
    app.commit_details.diff_loading = app.commit_details.review.pending.is_some()
        && app.commit_details.review.pending == selected;
    app.commit_details.diff_error =
        selected.and_then(|file| app.commit_details.review.errors.get(&file).cloned());
    // A single in-flight file read bounds CPU, disk and SSH traffic, even when
    // expanding thousands of cards. Collapsed and offscreen files stay lazy.
    if app.commit_details.review.pending.is_none() && app.source_control_enabled {
        let next = app.commit_details.review.visible.iter().find_map(|card| {
            (!app.commit_details.review.collapsed.contains(&card.file)
                && !app.commit_details.data.files[card.file].binary
                && !app.commit_details.review.cached.contains_key(&card.file)
                && !(app.commit_details.diff_file == Some(card.file)
                    && app.commit_details.diff_full_cache.is_some())
                && !app.commit_details.review.errors.contains_key(&card.file))
            .then_some(card.file)
        });
        if let Some(file) = next {
            app.queue_commit_review_file(file);
        }
    }
    app.evict_commit_review_files();
    if app.commit_details.review.total > area.height as usize {
        let (track, thumb) = app.colors.ui.scrollbar_colors(
            bg,
            app.mouse_col == area.right() - 1 && (area.y..area.bottom()).contains(&app.mouse_row),
            app.commit_details
                .scrollbar_drag
                .is_some_and(|(focus, _)| focus == Focus::Files),
        );
        crate::ui_widgets::VerticalScrollbar::new(
            area.right() - 1,
            area.y,
            area.height,
            app.commit_details.review.total,
            app.commit_details.review.scroll,
        )
        .symbols('┃', '│')
        .colors(thumb, track, bg)
        .render(f);
    }
}

pub(super) fn toggle(app: &mut App, file: usize) {
    let review = &mut app.commit_details.review;
    // Pin the toggled header when collapsing its long body; otherwise a large
    // offset could jump past it to an unrelated file.
    if let Some(card) = review.visible.iter().find(|card| card.file == file) {
        review.scroll = review.scroll.min(card.start);
    }
    review.toggle(file);
}

pub(super) fn press_scrollbar(app: &mut App, point: Position) -> bool {
    let Some(drag) = app.commit_details.review.visible.iter().find_map(|card| {
        let bar = card
            .scrollbars
            .iter()
            .flatten()
            .find(|bar| bar.area.contains(point))?;
        HorizontalDrag::start(card.file, *bar, point.x)
    }) else {
        return false;
    };
    app.scroll_commit_review_file_to(drag.file, drag.bar.side, drag.offset_at(point.x));
    app.commit_details.review.horizontal_drag = Some(drag);
    true
}

pub(super) fn click_context(app: &mut App, point: Position) -> bool {
    let review = &app.commit_details.review;
    let Some(button) = review
        .context_buttons
        .iter()
        .find(|button| button.area.contains(point))
        .cloned()
    else {
        return review
            .context_buttons
            .iter()
            .any(|button| button.area.y == point.y)
            && review.visible.iter().any(|card| card.body.contains(point));
    };
    let selected = app
        .commit_details
        .filtered_files()
        .iter()
        .position(|file| *file == button.file);
    if let Some(index) = selected
        && !app.commit_details.review.collapsed.contains(&button.file)
        && app.activate_commit_review_file(button.file)
    {
        app.commit_details.selected = index;
        app.commit_details.focus = Focus::Diff;
        app.commit_details.review.reveal = false;
        app.commit_details.review.caret = None;
        app.expand_commit_diff_gap(&button);
    }
    true
}

pub(super) fn click_card(app: &mut App, col: u16, row: u16) -> bool {
    let point = (col, row).into();
    let card = app
        .commit_details
        .review
        .visible
        .iter()
        .find(|card| card.header.contains(point) || card.body.contains(point))
        .copied();
    let Some(card) = card else {
        return false;
    };
    let filtered = app.commit_details.filtered_files();
    let Some(position) = filtered.iter().position(|file| *file == card.file) else {
        // A filter edit can precede the next paint. Never let an old header's
        // Open action resolve to the first file in the newly filtered list.
        return true;
    };
    if card.body.contains(point) && app.commit_details.review.collapsed.contains(&card.file) {
        return true;
    }
    app.commit_details.selected = position;
    if let Some(version) = card.file_version_at(point) {
        if app.can_open_commit_file(card.file, version) {
            app.commit_details.focus = Focus::OpenFile(version);
            app.open_commit_file(card.file, version);
        }
    } else if card.open.contains(point) {
        if app
            .commit_details
            .review
            .errors
            .remove(&card.file)
            .is_some()
        {
            app.queue_commit_review_file(card.file);
        } else if !app.commit_details.data.files[card.file].binary {
            activate(app, 4);
        }
    } else if card.header.contains(point) {
        app.commit_details.focus = Focus::Files;
        toggle(app, card.file);
    } else {
        app.commit_details.focus = Focus::Diff;
        app.commit_details.review.caret = None;
        if app.activate_commit_review_file(card.file) {
            card.geometry.install(app);
        }
    }
    true
}
