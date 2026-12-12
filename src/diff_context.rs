//! Compact views of native diffs. Source text and source coordinates stay intact.
use crate::{
    app::{App, DiffRenderCache},
    commit_details::DiffContext,
    commit_review::ContextButton,
    editor::WrappedRowInfo,
};
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    widgets::{Block, Clear, Paragraph},
};
use std::{ops::Range, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const CONTEXT_STEP: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContextExpansion {
    FromStart,
    All,
    FromEnd,
}

impl ContextExpansion {
    pub(crate) fn apply(self, ranges: &mut Vec<Range<usize>>, gap: &Range<usize>) {
        let count = gap.len().min(CONTEXT_STEP);
        let mut range = match self {
            Self::FromStart => gap.start..gap.start + count,
            Self::All => gap.clone(),
            Self::FromEnd => gap.end - count..gap.end,
        };
        let first = ranges.partition_point(|existing| existing.end < range.start);
        let end = first + ranges[first..].partition_point(|existing| existing.start <= range.end);
        if first < end {
            range.start = range.start.min(ranges[first].start);
            range.end = range.end.max(ranges[end - 1].end);
        }
        ranges.splice(first..end, [range]);
    }
}

impl DiffContext {
    pub(crate) fn project(
        self,
        full: &Arc<DiffRenderCache>,
        reveal: Option<usize>,
        expanded: &[Range<usize>],
    ) -> Arc<DiffRenderCache> {
        if self.changes_only {
            Arc::new(full.with_expanded_context(self.lines, reveal, expanded))
        } else {
            Arc::clone(full)
        }
    }
}

impl App {
    pub(crate) fn context_diff_active(&self) -> bool {
        self.diff_render_cache.context_lines.is_some()
            && self.should_render_diff_for_active_editor()
    }

    pub(crate) fn set_commit_diff_context(&mut self, changes_only: bool, lines: usize) {
        if !self.is_commit_details_tab() {
            return;
        }
        let lines = lines.min(999);
        if self.commit_details.diff_context.changes_only == changes_only
            && self.commit_details.diff_context.lines == lines
        {
            return;
        }
        let old = self.commit_details.diff_context;
        self.commit_details.diff_context = DiffContext {
            changes_only,
            lines,
        };
        self.reset_commit_review_context(old);
        self.commit_details.context_revealed_line = None;
        self.rebuild_commit_diff_context();
    }

    pub(crate) fn reset_commit_diff_expansions(&mut self) {
        let had_expansions = !self.commit_details.review.expanded_context.is_empty();
        if had_expansions {
            self.commit_details.review.expanded_context.clear();
            self.commit_details.review.clear_geometry();
        }
        let context = self.commit_details.diff_context;
        if !context.changes_only {
            self.set_commit_diff_context(true, context.lines);
        } else if had_expansions {
            self.commit_details.context_revealed_line = None;
            self.rebuild_commit_diff_context();
        }
    }

    pub(crate) fn expand_commit_diff_gap(&mut self, button: &ContextButton) {
        if self.commit_details.diff_file != Some(button.file)
            || self.diff_render_cache.context_gap(button.aligned_row) != Some(&button.gap)
        {
            return;
        }
        let ranges = self
            .commit_details
            .review
            .expanded_context
            .entry(button.file)
            .or_default();
        button.expansion.apply(ranges, &button.gap);
        self.commit_details.review.context_buttons.clear();
        self.rebuild_commit_diff_context();
    }

    fn rebuild_commit_diff_context(&mut self) {
        let Some(full) = self.commit_details.diff_full_cache.as_ref() else {
            return;
        };
        let context = self.commit_details.diff_context;
        let expanded = self.commit_details.diff_file.map_or(&[][..], |file| {
            self.commit_details.review.expanded_context_for(file)
        });
        self.diff_render_cache =
            context.project(full, self.commit_details.context_revealed_line, expanded);
        self.diff_refresh_generation = self.diff_refresh_generation.wrapping_add(1);
        self.diff_inline_scroll = Default::default();
        let cache = self.diff_render_cache.clone();
        if let Some(editor) = self.editor_mut() {
            editor.diff_display_rows = None;
            if context.changes_only && !cache.visible_target_lines.is_empty() {
                let index = cache
                    .visible_target_lines
                    .partition_point(|line| *line < editor.cursor_line)
                    .min(cache.visible_target_lines.len() - 1);
                let line = cache.visible_target_lines[index];
                if line != editor.cursor_line {
                    editor.clear_selection();
                }
                editor.set_cursor(line, editor.cursor_col.min(editor.line_len(line)));
            }
            editor.scroll_offset = editor.cursor_line.saturating_sub(context.lines);
        }
    }

    /// Find can reveal a match inside an omitted section without losing the
    /// chosen context setting. Closing Find restores the compact view.
    pub(crate) fn refresh_commit_diff_search_context(&mut self) {
        if self.rendering_inactive_editor || !self.context_diff_active() {
            return;
        }
        let cursor = self.editor().map(|editor| editor.cursor_line);
        let matched =
            self.search_active && self.search_matches.iter().any(|hit| Some(hit.0) == cursor);
        let reveal = if matched {
            cursor
                .filter(|line| {
                    self.diff_render_cache
                        .visible_target_lines
                        .binary_search(line)
                        .is_err()
                })
                .or(self.commit_details.context_revealed_line)
        } else {
            None
        };
        if reveal != self.commit_details.context_revealed_line {
            let mut scroll = std::mem::take(&mut self.diff_inline_scroll);
            self.commit_details.context_revealed_line = reveal;
            self.rebuild_commit_diff_context();
            if reveal.is_some() && scroll.text_area.height > 0 {
                let cache = Arc::clone(&self.diff_render_cache);
                if let Some(editor) = self.editor_mut() {
                    scroll.layout(cache, editor);
                    scroll.center_cursor(editor);
                }
                self.diff_inline_scroll = scroll;
            }
        }
    }

    pub(crate) fn context_diff_navigation(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> bool {
        if !self.context_diff_active() || modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        let Some(editor) = self.editor() else {
            return false;
        };
        let ctrl = modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
        let shift = modifiers.contains(KeyModifiers::SHIFT);
        if matches!(code, KeyCode::PageUp | KeyCode::PageDown) && !ctrl && !shift {
            let mut scroll = std::mem::take(&mut self.diff_inline_scroll);
            let delta = scroll.text_area.height.max(1) as isize
                * if code == KeyCode::PageUp { -1 } else { 1 };
            if let Some(editor) = self.editor_mut() {
                scroll.scroll(editor, false, delta);
            }
            self.diff_inline_scroll = scroll;
            return true;
        }
        let lines = &self.diff_render_cache.visible_target_lines;
        if lines.is_empty() {
            return matches!(
                code,
                KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End
            );
        }
        let index = lines
            .partition_point(|line| *line < editor.cursor_line)
            .min(lines.len() - 1);
        let row_for_line = |line| {
            self.diff_render_cache
                .rows
                .get(self.diff_render_cache.aligned_row_for_target_line(line))
                .filter(|row| row.right_line == Some(line))
        };
        let desired = editor.desired_col.unwrap_or_else(|| {
            row_for_line(editor.cursor_line)
                .map_or(0, |row| row.right_cell_column(editor.cursor_col))
        });
        let (line, col) = match code {
            KeyCode::Up | KeyCode::Down if ctrl => {
                let blank = |line: &usize| {
                    (
                        *line,
                        editor
                            .rope
                            .line(*line)
                            .chunks()
                            .all(|chunk| chunk.trim().is_empty()),
                    )
                };
                let line = if code == KeyCode::Down {
                    crate::diff_selection::paragraph_boundary(
                        lines[index + 1..].iter().map(blank),
                        *lines.last().unwrap(),
                    )
                } else {
                    crate::diff_selection::paragraph_boundary(
                        lines[..index].iter().rev().map(blank),
                        lines[0],
                    )
                };
                (
                    line,
                    if line == editor.cursor_line {
                        editor.cursor_col
                    } else {
                        0
                    },
                )
            }
            KeyCode::Up | KeyCode::Down if !ctrl => {
                let next = index
                    .saturating_add_signed(if code == KeyCode::Up { -1 } else { 1 })
                    .min(lines.len() - 1);
                let line = lines[next];
                (
                    line,
                    row_for_line(line).map_or(0, |row| row.right_column_at_cell(desired)),
                )
            }
            KeyCode::PageUp | KeyCode::PageDown if !ctrl => {
                let amount = editor.viewport_height.max(1) as isize
                    * if code == KeyCode::PageUp { -1 } else { 1 };
                let line = lines[index.saturating_add_signed(amount).min(lines.len() - 1)];
                (
                    line,
                    row_for_line(line).map_or(0, |row| row.right_column_at_cell(desired)),
                )
            }
            KeyCode::Home if ctrl => (lines[0], 0),
            KeyCode::End if ctrl => (*lines.last().unwrap(), usize::MAX),
            KeyCode::Left if editor.cursor_col == 0 => {
                if index == 0 {
                    (lines[0], 0)
                } else {
                    (lines[index - 1], usize::MAX)
                }
            }
            KeyCode::Right if editor.cursor_col >= editor.line_len(editor.cursor_line) => {
                if index + 1 == lines.len() {
                    (lines[index], usize::MAX)
                } else {
                    (lines[index + 1], 0)
                }
            }
            _ => return false,
        };
        let cache = self.diff_render_cache.clone();
        let mut scroll = std::mem::take(&mut self.diff_inline_scroll);
        if let Some(editor) = self.editor_mut() {
            if shift {
                editor
                    .selection_anchor
                    .get_or_insert((editor.cursor_line, editor.cursor_col));
            } else {
                editor.clear_selection();
            }
            editor.set_cursor(line, col.min(editor.line_len(line)));
            editor.desired_col = (!ctrl
                && matches!(
                    code,
                    KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
                ))
            .then_some(desired);
            scroll.layout(cache, editor);
        }
        self.diff_inline_scroll = scroll;
        true
    }

    pub(crate) fn aligned_diff_scroll_row(&self, source_line: usize) -> usize {
        if self.diff_mode == crate::app::DiffMode::SideBySide
            && self.should_render_diff_for_active_editor()
            && self.diff_inline_scroll.aligned
            && Arc::ptr_eq(&self.diff_inline_scroll.cache, &self.diff_render_cache)
            && self.diff_inline_scroll.source_scroll_matches(source_line)
        {
            self.diff_inline_scroll.row
        } else if source_line > 0
            && self.diff_render_cache.context_lines.is_none()
            && source_line == self.diff_render_cache.target_content_lines()
            && self.editor().is_some_and(|editor| {
                source_line + 1 == editor.line_count()
                    && editor.rope.line(source_line).len_chars() == 0
            })
        {
            self.diff_render_cache.rows.len()
        } else {
            self.diff_render_cache
                .aligned_row_for_target_line(source_line)
        }
    }
}

/// Attach actual source rows to the editor's existing mouse selection path.
pub(crate) fn map_visible_rows(app: &mut App, aligned: bool) {
    let scroll = &app.diff_inline_scroll;
    let start = scroll.row;
    let height = app.code_area.map_or(0, |area| area.height as usize);
    let cache = &app.diff_render_cache;
    let diff_text_inset = if aligned {
        cache.change_marker_width()
    } else {
        0
    };
    let rows = (start..start + height)
        .map(|visual| {
            let display = scroll.wrap.row_at(visual);
            let row = display.target(cache, aligned)?;
            let line_idx = row.right_line?;
            let line_len = row.right_char_len();
            let (start_col, end_col) = display.columns(false).unwrap_or((scroll.column, line_len));
            Some(WrappedRowInfo {
                line_idx,
                line_len,
                start_col,
                end_col,
                is_first: display.continuation == 0,
            })
        })
        .collect();
    if let Some(editor) = app.editor_mut() {
        editor.diff_display_rows = Some(rows);
        editor.diff_text_inset = diff_text_inset;
    }
}

pub(crate) fn draw_context_buttons(
    f: &mut Frame,
    app: &App,
    body: Rect,
    mut record: impl FnMut(Rect, usize, &Range<usize>, ContextExpansion),
) {
    let cache = &app.diff_render_cache;
    if cache.context_lines.is_none() || body.is_empty() {
        return;
    }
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
            body.x,
            scroll.text_area.y + offset,
            body.width.saturating_sub(1),
            1,
        )
        .intersection(body);
        if area.is_empty() {
            continue;
        }
        f.render_widget(Clear, area);
        f.render_widget(Block::default().style(Style::default().bg(bg)), area);

        let count = gap.len();
        let from_start = count > CONTEXT_STEP && aligned_row > 0;
        let from_end = count > CONTEXT_STEP && aligned_row + 1 < cache.rows.len();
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
            let text = crate::ui_pickers::truncate_to_width(&label, usize::from(width));
            f.render_widget(Paragraph::new(text).style(style), button);
            record(button, aligned_row, gap, expansion);
            x = button.right().saturating_add(1);
        }
    }
}

pub(crate) fn draw_scrollbar(f: &mut Frame, app: &App) {
    if crate::commit_review::painting_row(app).is_some() {
        return;
    }
    let scroll = &app.diff_inline_scroll;
    f.render_widget(Clear, scroll.vertical_area);
    let Some(editor) = app.editor() else {
        return;
    };
    let mapping = if scroll.aligned {
        app.diff_render_cache.aligned_target_rows()
    } else {
        app.diff_render_cache.inline_target_text_rows()
    };
    crate::ui_editor_minimap::draw_mapped_scrollbar(
        f,
        crate::ui_editor_minimap::ScrollbarParams {
            area: scroll.vertical_area,
            total_lines: scroll.row_count().max(1),
            visible_lines: scroll.text_area.height as usize,
            scroll: scroll.row,
            search_matches: &app.search_matches,
            diagnostic_lines: &app.cached_diag_lines,
            diagnostic_index: Some(&app.cached_diagnostic_index),
            change_rows: &scroll.change_rows,
            cursor_line: scroll.cursor_row(
                &app.diff_render_cache,
                editor.cursor_line,
                editor.cursor_col,
            ),
            colors: app.colors,
            hovered: app.hovered_scrollbar,
            active: app.dragging_v_scrollbar,
        },
        mapping,
        &scroll.wrap,
        Some(editor),
    );
}

/// Shared native rendering has already painted syntax and character changes.
/// Paint search results using the original file's coordinates. Selections and
/// carets are projected separately from the exact diff text windows.
pub(crate) fn draw_search_matches(f: &mut Frame, app: &App) {
    if !app.search_active || app.rendering_inactive_editor {
        return;
    }
    let (Some(editor), Some(area)) = (app.editor(), app.code_area) else {
        return;
    };
    let Some(rows) = &editor.diff_display_rows else {
        return;
    };
    let scroll = &app.diff_inline_scroll;
    let cache = &app.diff_render_cache;
    let inset = editor.diff_text_inset as u16;
    let width = area.width.saturating_sub(inset) as usize;
    for (offset, source) in rows.iter().enumerate() {
        let Some(source) = source else {
            continue;
        };
        let line = source.line_idx;
        let first_hit = app.search_matches.partition_point(|hit| hit.0 < line);
        let end_hit = app.search_matches.partition_point(|hit| hit.0 <= line);
        if first_hit == end_hit {
            continue;
        }
        let display = scroll.wrap.row_at(scroll.row + offset);
        let Some(row) = display.target(cache, scroll.aligned) else {
            continue;
        };
        let (text, mut column, mut x) =
            display.window(row, false, scroll.aligned, scroll.column, width);
        let y = area.y + offset as u16;
        let hits = &app.search_matches[first_hit..end_hit];
        for glyph in text.graphemes(true) {
            let end = column + glyph.chars().count();
            let cells = if glyph.contains(char::is_control) {
                0
            } else {
                glyph.width()
            };
            let index = hits.partition_point(|hit| hit.2 <= column);
            if hits.get(index).is_some_and(|hit| hit.1 < end) {
                for cell_x in x..(x + cells).min(width) {
                    let cell = &mut f.buffer_mut()[(area.x + inset + cell_x as u16, y)];
                    cell.set_style(app.colors.ui.find_style(
                        cell.style(),
                        first_hit + index == app.search_current,
                        app.colors.bg_search_match,
                    ));
                }
            }
            column = end;
            x += cells;
        }
    }
}
