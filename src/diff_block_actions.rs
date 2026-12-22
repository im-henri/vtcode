//! VS Code's diff block buttons: hovering a changed block of a Source Control
//! diff shows "Revert Block" and "Stage Block" (or "Unstage Block" in a staged
//! diff) beside it, in the middle of a side-by-side diff or in the gutter of
//! an inline one.
//!
//! Reverting edits the right side, like typing there would, so it stays
//! unsaved and undoable. Staging writes the index from the comparison's own
//! texts, so a block of unsaved buffer text is staged exactly as shown.
use std::ops::Range;
use std::path::PathBuf;

use ratatui::{Frame, layout::Rect, style::Modifier, text::Line};

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockAction {
    Revert,
    Stage,
    Unstage,
}

impl BlockAction {
    fn label(self) -> &'static str {
        match self {
            Self::Revert => "Revert Block",
            Self::Stage => "Stage Block",
            Self::Unstage => "Unstage Block",
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Revert => "↶",
            Self::Stage => "+",
            Self::Unstage => "−",
        }
    }
}

/// A button is one row high, with its icon in the middle cell. Neighbours are
/// one cell apart.
const BUTTON_WIDTH: u16 = 3;
const BUTTON_GAP: u16 = 1;

/// The buttons of one block, as painted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BlockButtons {
    /// The block's first visible aligned row.
    row: usize,
    /// The line numbers around the buttons, blank while they show.
    numbers: Rect,
    cells: Vec<(BlockAction, Rect)>,
}

/// Where the comparison's rows are on screen.
struct Geometry {
    area: Rect,
    first: usize,
    aligned: bool,
    /// The columns the buttons are centered in: the line numbers beside the
    /// editable text, with the divider of a side-by-side diff.
    slot: Range<u16>,
}

/// Lines of a change block: `original` in the base text, `target` in the editor.
#[derive(Debug, PartialEq, Eq)]
struct Block {
    original: Range<usize>,
    target: Range<usize>,
}

fn is_change(row: &crate::app::AlignedDiffRow) -> bool {
    row.hidden_lines == 0 && (row.left_kind == '-' || row.right_kind == '+')
}

/// Lines with their endings. A text without a final newline keeps its last
/// line as is.
fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Replace `range` of `lines` by `insert`, keeping one line per line even when
/// the text before the insertion point has no final newline.
fn splice(lines: &[&str], range: Range<usize>, insert: &str, eol: &str) -> String {
    let mut text: String = lines[..range.start].concat();
    let mut insert = insert.to_owned();
    if range.start == lines.len()
        && range.end == lines.len()
        && !insert.is_empty()
        && !text.is_empty()
        && !text.ends_with('\n')
    {
        // Appending after a last line without a newline: that line gets one,
        // and the appended text ends where the file ended before.
        text.push_str(eol);
        if let Some(stripped) = insert.strip_suffix('\n') {
            insert = stripped.strip_suffix('\r').unwrap_or(stripped).to_owned();
        }
    }
    text.push_str(&insert);
    text.extend(lines[range.end.min(lines.len())..].iter().copied());
    text
}

/// Convert line endings to `eol` ("\n" or "\r\n").
fn with_eol(text: &str, eol: &str) -> String {
    let lf = text.replace("\r\n", "\n");
    if eol == "\n" {
        lf
    } else {
        lf.replace('\n', eol)
    }
}

fn eol_of(text: &str) -> &'static str {
    match text.find('\n') {
        Some(index) if text[..index].ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

impl App {
    fn block_geometry(&self) -> Option<Geometry> {
        if self.rendering_inactive_editor
            || self.in_review_mode()
            || !self.should_render_diff_for_active_editor()
        {
            return None;
        }
        let id = self.active_diff_tab_id()?;
        if self.diff_tabs.owner != Some(id) || !self.diff_tabs.source_control.contains_key(&id) {
            return None;
        }
        match self.diff_mode {
            DiffMode::SideBySide => {
                let split = self.diff_split_area?;
                let left = self.diff_left_code_area?;
                let divider = self.diff_divider_area?;
                let code = self.code_area?;
                Some(Geometry {
                    area: Rect::new(split.x, left.y, split.width, left.height),
                    first: self.aligned_diff_scroll_row(self.editor()?.scroll_offset),
                    aligned: true,
                    slot: divider.x..code.x,
                })
            }
            DiffMode::Inline => {
                let code = self.code_area?;
                let area = self.diff_inline_scroll.area;
                Some(Geometry {
                    area: Rect::new(area.x, code.y, area.width, code.height),
                    first: self.diff_inline_scroll.row,
                    aligned: false,
                    slot: code.x.saturating_sub(self.gutter_width)..code.x,
                })
            }
            DiffMode::Off => None,
        }
    }

    /// The aligned row painted at screen row `y`.
    fn block_row_at(&self, geometry: &Geometry, y: u16) -> Option<usize> {
        if !(geometry.area.y..geometry.area.bottom()).contains(&y) {
            return None;
        }
        let display = self
            .diff_inline_scroll
            .wrap
            .row_at(geometry.first + usize::from(y - geometry.area.y));
        let cache = &self.diff_render_cache;
        if geometry.aligned {
            (display.logical < cache.rows.len()).then_some(display.logical)
        } else {
            cache
                .inline_rows
                .get(display.logical)
                .map(|row| row.aligned_row)
        }
    }

    fn block_actions(&self) -> Vec<BlockAction> {
        let Some(id) = self.active_diff_tab_id() else {
            return Vec::new();
        };
        let Some(origin) = self.diff_tabs.source_control.get(&id) else {
            return Vec::new();
        };
        if self.diff_tabs.index_writes.contains(&id) {
            return Vec::new();
        }
        let mut actions = Vec::new();
        if self.editor().is_some_and(|editor| !editor.read_only) {
            actions.push(BlockAction::Revert);
        }
        // Without an index entry (untracked, or deleted from the index) there
        // is no staged text to write a block into.
        if origin
            .revisions
            .is_some_and(|revisions| revisions.index.is_some())
        {
            actions.push(if origin.staged {
                BlockAction::Unstage
            } else {
                BlockAction::Stage
            });
        }
        actions
    }

    /// The buttons of the block painted at screen row `y`. Only visible rows
    /// are read: a block can be far longer than the screen.
    fn block_buttons(&self, geometry: &Geometry, y: u16) -> Option<BlockButtons> {
        let rows = &self.diff_render_cache.rows;
        let change = |y: u16| {
            self.block_row_at(geometry, y)
                .filter(|&row| rows.get(row).is_some_and(is_change))
        };
        let mut row = change(y)?;
        let mut top = y;
        while let Some(above) = top.checked_sub(1).and_then(change) {
            top -= 1;
            row = above;
        }
        let actions = self.block_actions();
        if actions.is_empty() {
            return None;
        }
        let count = actions.len() as u16;
        let width = count * BUTTON_WIDTH + (count - 1) * BUTTON_GAP;
        let slot = &geometry.slot;
        // The narrowest gutter is a cell short of two buttons. They then start
        // left of the divider rather than cover the editable text.
        let left = match (slot.end - slot.start).checked_sub(width) {
            Some(spare) => slot.start + spare / 2,
            None => slot.end.saturating_sub(width),
        };
        // The divider beside the buttons stays.
        let numbers = slot.start + u16::from(geometry.aligned);
        Some(BlockButtons {
            row,
            numbers: Rect::new(numbers, top, slot.end.saturating_sub(numbers), 1),
            cells: actions
                .into_iter()
                .enumerate()
                .map(|(i, action)| {
                    let x = left + i as u16 * (BUTTON_WIDTH + BUTTON_GAP);
                    let button = Rect::new(x, top, BUTTON_WIDTH, 1);
                    (action, button.intersection(geometry.area))
                })
                .collect(),
        })
    }

    fn block_hover_blocked(&self) -> bool {
        !self.mouse_position_known
            || self.palette.active
            || self.menu_active
            || self.context_menu_active
            || self.change_dir_active
            || self.workspaces.popup.open
            || self.resizing_diff_split
            || self.dragging_text
            || self.editor_selection_drag.is_some()
            || crate::ui_modal::active(self).is_some()
    }

    /// The block buttons shown with the pointer at (`col`, `row`), and the
    /// button under it.
    pub(crate) fn diff_block_buttons_at(
        &self,
        col: u16,
        row: u16,
    ) -> Option<(BlockButtons, Option<BlockAction>)> {
        if self.block_hover_blocked() {
            return None;
        }
        let geometry = self.block_geometry()?;
        if !geometry.area.contains((col, row).into()) {
            return None;
        }
        let buttons = self.block_buttons(&geometry, row)?;
        let hovered = buttons
            .cells
            .iter()
            .find(|(_, button)| button.contains((col, row).into()))
            .map(|&(action, _)| action);
        Some((buttons, hovered))
    }

    /// A click on a block button. Returns whether it hit one.
    pub(crate) fn click_diff_block_button(&mut self, col: u16, row: u16) -> bool {
        let Some((buttons, Some(action))) = self.diff_block_buttons_at(col, row) else {
            return false;
        };
        let rows = &self.diff_render_cache.rows;
        let start = (0..buttons.row)
            .rev()
            .take_while(|&i| is_change(&rows[i]))
            .last()
            .unwrap_or(buttons.row);
        let end = (buttons.row..rows.len())
            .find(|&i| !is_change(&rows[i]))
            .unwrap_or(rows.len());
        self.run_diff_block_action(start..end, action);
        true
    }

    /// Line ranges of the block made of aligned `rows`, if the comparison
    /// still describes the buffer.
    fn diff_block(&mut self, rows: Range<usize>) -> Option<Block> {
        let id = self.active_diff_tab_id()?;
        let editor = self.editor_mut()?;
        editor.refresh_document();
        let version = editor.content_version;
        let target_lines = editor.line_count();
        if self.compare_diff_target_version != Some(version)
            || self.pending_git_compare_path.is_some()
            || self.diff_tabs.dirty.contains(&id)
        {
            self.notify("The comparison is still updating; try again");
            return None;
        }
        let base_lines = lines(self.compare_base_content.as_deref()?).len();
        let cache = &self.diff_render_cache;
        let all = &cache.rows;
        let span = |side: fn(&crate::app::AlignedDiffRow) -> Option<usize>, total: usize| {
            let mut changed = rows.clone().filter_map(|i| side(&all[i]));
            if let Some(first) = changed.next() {
                let last = changed.last().unwrap_or(first);
                return first..last + 1;
            }
            // Nothing on this side: the block sits between two lines.
            let at = rows
                .start
                .checked_sub(1)
                .and_then(|i| side(&all[i]))
                .map(|line| line + 1)
                .or_else(|| all.get(rows.end).and_then(side))
                .unwrap_or(if rows.start == 0 { 0 } else { total });
            at..at
        };
        let rope = &self.editor()?.rope;
        let ends_with_newline = rope.len_chars() > 0 && rope.char(rope.len_chars() - 1) == '\n';
        let target_total = target_lines - usize::from(ends_with_newline && target_lines > 0);
        Some(Block {
            original: span(|row| row.left_line, base_lines),
            target: span(|row| row.right_line, target_total),
        })
    }

    pub(crate) fn run_diff_block_action(&mut self, rows: Range<usize>, action: BlockAction) {
        let Some(block) = self.diff_block(rows) else {
            return;
        };
        match action {
            BlockAction::Revert => {
                self.revert_diff_block(&block);
            }
            BlockAction::Stage => self.stage_diff_block(&block),
            BlockAction::Unstage => {
                // The staged buffer is the index text: revert the block there
                // and save it, as Ctrl+S would.
                if self.editor().is_some_and(|editor| editor.modified) {
                    self.notify_warn("Save or undo your edits of the staged version first");
                    return;
                }
                if self.revert_diff_block(&block) {
                    self.save_index_edit();
                }
            }
        }
    }

    /// Put the original text of the block into the editor, as one undoable edit.
    fn revert_diff_block(&mut self, block: &Block) -> bool {
        let Some(base) = self.compare_base_content.as_deref() else {
            return false;
        };
        let base_lines = lines(base);
        let replacement = with_eol(
            &base_lines[block.original.start.min(base_lines.len())
                ..block.original.end.min(base_lines.len())]
                .concat(),
            "\n",
        );
        let Some(editor) = self.editor_mut() else {
            return false;
        };
        if editor.read_only {
            self.notify_warn("This side of the comparison is read-only");
            return false;
        }
        let rope = &editor.rope;
        let last = rope.len_lines();
        let start = rope.line_to_char(block.target.start.min(last));
        let end = rope.line_to_char(block.target.end.min(last));
        let mut replacement = replacement;
        if start == end && start == rope.len_chars() && start > 0 && rope.char(start - 1) != '\n' {
            // Appending after a last line without a newline.
            replacement = format!(
                "\n{}",
                replacement.strip_suffix('\n').unwrap_or(&replacement)
            );
        }
        let line_col = |index: usize| {
            let line = rope.char_to_line(index);
            (line, index - rope.line_to_char(line))
        };
        let (from, to) = (line_col(start), line_col(end));
        editor.extra_cursors.clear();
        editor.extra_cursor_anchors.clear();
        editor.selection_anchor = (from != to).then_some(from);
        (editor.cursor_line, editor.cursor_col) = to;
        if replacement.is_empty() {
            editor.discard_selection();
        } else {
            editor.paste_snapshot_text(&replacement, false, Some(false));
        }
        editor.clear_selection();
        (editor.cursor_line, editor.cursor_col) =
            (from.0.min(editor.line_count().saturating_sub(1)), 0);
        editor.desired_col = None;
        self.clear_diff_selection();
        true
    }

    /// Write the index text with this block of the buffer in place.
    fn stage_diff_block(&mut self, block: &Block) {
        let Some(id) = self.active_diff_tab_id() else {
            return;
        };
        let (Some(base), Some(editor)) = (self.compare_base_content.as_deref(), self.editor())
        else {
            return;
        };
        let Some(path) = editor.file_path.clone() else {
            return;
        };
        let rope = &editor.rope;
        let last = rope.len_lines();
        let target = rope
            .slice(
                rope.line_to_char(block.target.start.min(last))
                    ..rope.line_to_char(block.target.end.min(last)),
            )
            .to_string();
        let eol = eol_of(base);
        let text = splice(
            &lines(base),
            block.original.clone(),
            &with_eol(&target, eol),
            eol,
        );
        let repository = self
            .tabs
            .get(self.active_tab)
            .and_then(|tab| self.diff_tabs.repository_for_tab(tab))
            .map(Path::to_owned)
            .or_else(|| self.repository_hint_for_path(&path));
        self.diff_tabs.index_writes.insert(id);
        self.status_message = "Staging block...".into();
        let sender = self.background.sender.clone();
        let remote = self.remote_workspace.clone();
        self.background.spawn("git-stage-block", move || {
            let result = match &remote {
                Some(remote) if !remote.client.connected() => {
                    Err("The remote connection is unavailable".into())
                }
                Some(remote) => remote
                    .write_index(&path, repository.as_deref(), text, None)
                    .map_err(|error| error.to_string()),
                None => crate::git_diff_sources::write_index(&path, repository.as_deref(), &text),
            };
            let _ = sender.send(crate::background::BackgroundResult::BlockStaged {
                diff: id,
                path,
                result,
            });
        });
    }

    pub(crate) fn finish_block_stage(
        &mut self,
        diff: u64,
        path: PathBuf,
        result: Result<(), String>,
    ) {
        self.diff_tabs.index_writes.remove(&diff);
        let name = crate::remote::workspace::name_label(&path).into_owned();
        match result {
            Ok(()) => {
                self.status_message = format!("Staged block in {name}");
                self.after_block_stage(path);
            }
            Err(error) => {
                let message = format!("Could not stage the block in {name}: {error}");
                self.status_message.clone_from(&message);
                self.notify_error(message);
            }
        }
    }

    fn after_block_stage(&mut self, path: PathBuf) {
        if let Some(remote) = &self.remote_workspace {
            remote.invalidate_git_sources();
        }
        self.refresh_source_control_async();
        self.refresh_git_line_status_async();
        self.explorer.invalidate_git_decorations();
        self.refresh_explorer_tree_async();
        self.refresh_source_control_diff_git_changed(&std::iter::once(path).collect());
    }
}

#[cfg(test)]
impl App {
    /// Where the hovered block shows `action`'s button.
    pub(crate) fn diff_block_button(&self, action: BlockAction) -> Option<Rect> {
        let (buttons, _) = self.diff_block_buttons_at(self.mouse_col, self.mouse_row)?;
        buttons
            .cells
            .iter()
            .find(|cell| cell.0 == action)
            .map(|&(_, button)| button)
    }
}

/// Paint the hovered block's buttons over the comparison.
pub(crate) fn draw_block_buttons(frame: &mut Frame, app: &App) {
    let Some((buttons, hovered)) = app.diff_block_buttons_at(app.mouse_col, app.mouse_row) else {
        return;
    };
    let screen = frame.area();
    let buffer = frame.buffer_mut();
    for position in buttons.numbers.intersection(screen).positions() {
        buffer[position].set_symbol(" ");
    }
    for (action, button) in buttons.cells {
        // The button under the pointer takes the accent color.
        let hovered = hovered == Some(action);
        let style = app
            .colors
            .ui
            .button_style(app.colors.bg_editor, hovered, hovered, true)
            .remove_modifier(Modifier::UNDERLINED)
            .add_modifier(Modifier::BOLD);
        for position in button.intersection(screen).positions() {
            let cell = &mut buffer[position];
            cell.reset();
            cell.set_style(style);
            if position.x == button.x + BUTTON_WIDTH / 2 {
                cell.set_symbol(action.symbol());
            }
        }
    }
}

pub(crate) fn draw_block_tooltip(frame: &mut Frame, app: &App) {
    let Some((_, Some(action))) = app.diff_block_buttons_at(app.mouse_col, app.mouse_row) else {
        return;
    };
    crate::ui_widgets::Tooltip::hover(vec![Line::raw(action.label())], &app.colors)
        .prefer_below()
        .render(frame, app.mouse_col, app.mouse_row);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splice_keeps_line_endings_and_a_missing_final_newline() {
        let base = lines("a\r\nb\r\nc\r\n");
        assert_eq!(splice(&base, 1..2, "B\r\n", "\r\n"), "a\r\nB\r\nc\r\n");
        assert_eq!(splice(&base, 1..1, "x\r\n", "\r\n"), "a\r\nx\r\nb\r\nc\r\n");
        assert_eq!(splice(&lines("a\nb"), 2..2, "c\n", "\n"), "a\nb\nc");
        assert_eq!(splice(&lines("a\nb\n"), 0..2, "", "\n"), "");
        assert_eq!(with_eol("x\ny\r\n", "\r\n"), "x\r\ny\r\n");
        assert_eq!(eol_of("x\r\ny"), "\r\n");
    }
}
