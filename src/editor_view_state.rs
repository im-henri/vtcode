//! View positions retained across file reloads and reopens.
use crate::editor::Editor;

/// Source position at the top of a pane, including a wrapped continuation row.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ViewportTop {
    pub(crate) line: usize,
    pub(crate) col: usize,
}

impl ViewportTop {
    pub(crate) fn capture(editor: &mut Editor) -> Self {
        if editor.word_wrap && !editor.bg_loading {
            if let Some((provisional_line, top)) = editor.pending_reload_top
                && provisional_line == editor.scroll_offset
            {
                return top;
            }
            let width = editor.effective_wrap_width();
            if editor.wrap_layout_ready(width)
                && let Some(row) = editor.wrapped_row_at(editor.wrap_scroll_offset, width)
            {
                return Self {
                    line: row.line_idx,
                    col: row.start_col,
                };
            }
        }
        Self {
            line: editor.scroll_offset,
            col: 0,
        }
    }

    pub(crate) fn restore(self, editor: &mut Editor) {
        editor.pending_reload_top = None;
        let line = self.line.min(editor.line_count().saturating_sub(1));
        if editor.word_wrap {
            let width = editor.effective_wrap_width();
            let row = editor.wrapped_row_for_position(line, self.col, width);
            editor.set_wrap_scroll_offset(row);
            // Large documents temporarily paint one row per line until the
            // worker returns. Keep the continuation unless the reader scrolls.
            if !editor.wrap_layout_ready(width) && (self.col != 0 || line != editor.scroll_offset) {
                editor.pending_reload_top = Some((
                    editor.scroll_offset,
                    Self {
                        line,
                        col: self.col,
                    },
                ));
            }
        } else {
            editor.set_visible_scroll_offset(editor.visible_row_for_line(line));
            if self.line != line {
                // A truncation removed the line the reader had panned across.
                editor.horizontal_scroll = editor.horizontal_scroll.min(editor.line_len(line));
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ViewState {
    cursor_line: usize,
    cursor_col: usize,
    scroll: usize,
    horizontal: usize,
    wrap_scroll: usize,
    wrap_col: usize,
}

impl ViewState {
    pub(crate) fn capture(editor: &mut Editor) -> Self {
        if editor.bg_loading {
            if let Some(saved) = editor.pending_reopen_view {
                return saved;
            }
            if let Some(saved) = &editor.pending_session_restore {
                return Self {
                    cursor_line: saved.tab.cursor_line,
                    cursor_col: saved.tab.cursor_col,
                    scroll: saved.tab.scroll_offset,
                    horizontal: saved.tab.horizontal_scroll,
                    wrap_scroll: 0,
                    wrap_col: 0,
                };
            }
        }
        let top = ViewportTop::capture(editor);
        Self {
            cursor_line: editor.cursor_line,
            cursor_col: editor.cursor_col,
            scroll: top.line,
            horizontal: editor.horizontal_scroll,
            wrap_scroll: editor.wrap_scroll_offset,
            wrap_col: top.col,
        }
    }
}

impl Editor {
    pub(crate) fn restore_reopen_view(&mut self) {
        if self.pending_cursor_position.is_some() || self.pending_navigation_selection.is_some() {
            self.pending_reopen_view = None;
            return;
        }
        if self.bg_loading {
            return;
        }
        let Some(saved) = self.pending_reopen_view else {
            return;
        };
        self.cursor_line = saved.cursor_line.min(self.line_count().saturating_sub(1));
        self.cursor_col = saved.cursor_col.min(self.line_len(self.cursor_line));
        self.scroll_offset = saved.scroll.min(self.line_count().saturating_sub(1));
        self.horizontal_scroll = saved.horizontal;
        self.wrap_scroll_offset = saved.wrap_scroll;
        if !self.word_wrap {
            self.pending_reopen_view = None;
        }
    }

    /// Resolve the saved wrapped row against the reopened pane's actual width.
    pub(crate) fn restore_reopen_wrap_scroll(&mut self) {
        if self.bg_loading {
            return;
        }
        let Some(saved) = self.pending_reopen_view else {
            return;
        };
        if self.word_wrap {
            let width = self.effective_wrap_width();
            let line = saved.scroll.min(self.line_count().saturating_sub(1));
            let col = saved.wrap_col.min(self.line_len(line));
            let row = self.wrapped_row_for_position(line, col, width);
            self.set_wrap_scroll_offset(row);
            if !self.wrap_layout_ready(width) {
                return;
            }
        }
        self.pending_reopen_view = None;
    }
}
