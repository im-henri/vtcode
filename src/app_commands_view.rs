use crate::app::{App, PaletteCommand, TabDropZone, TabKind};

fn git_hunk_target(editor: &crate::editor::Editor, forward: bool) -> Option<usize> {
    let len = editor.git_line_status_len().min(editor.line_count());
    let cursor = editor.cursor_line.min(len);
    let current = if cursor < len {
        editor.git_marker_at(cursor)
    } else {
        ' '
    };
    let markers = || (0..len).map(|line| (line, editor.git_marker_at(line)));
    let same_change = |&(_, marker): &(usize, char)| current != ' ' && marker == current;
    let changed = |&(_, marker): &(usize, char)| marker != ' ';
    if forward {
        return markers()
            .skip(cursor + 1)
            .skip_while(same_change)
            .find(changed)
            .map(|(line, _)| line)
            .or_else(|| markers().find(changed).map(|(line, _)| line));
    }

    let line = markers()
        .take(cursor)
        .rev()
        .skip_while(same_change)
        .find(changed)
        .map(|(line, _)| line)
        .or_else(|| markers().rfind(changed).map(|(line, _)| line))?;
    Some(
        markers()
            .take(line)
            .rfind(|&(_, marker)| marker == ' ')
            .map_or(0, |(line, _)| line + 1),
    )
}

impl App {
    fn jump_to_change(&mut self, line: usize) {
        let diff = self.row_diff_active();
        let Some(editor) = self.editor_mut() else {
            return;
        };
        editor.clear_selection();
        if !diff {
            editor.set_centered_cursor(line, 0);
            return;
        }

        editor.set_cursor(line, 0);
        if self.is_commit_details_tab() {
            // Only the outer file list knows the height of the whole viewport.
            self.commit_details.review.center_hunk =
                self.commit_details.diff_file.map(|file| (file, line));
            return;
        }
        let cache = self.diff_render_cache.clone();
        let mut scroll = std::mem::take(&mut self.diff_inline_scroll);
        if let Some(editor) = self.editor_mut() {
            scroll.layout(cache, editor);
            let row = scroll.change_row(&scroll.cache, line);
            scroll.center_row(editor, row);
        }
        self.diff_inline_scroll = scroll;
    }

    /// Both arrows describe the same current change. Keep the last reached
    /// number in unchanged context and show the first one above the first hunk.
    pub(crate) fn diff_hunk_position(&self) -> Option<(usize, usize)> {
        let editor = self.editor()?;
        let hunks = &self.diff_render_cache.hunks;
        if self.should_render_diff_for_active_editor() && !hunks.is_empty() {
            let reached = hunks.partition_point(|hunk| hunk.target_start <= editor.cursor_line);
            return Some((reached.max(1), hunks.len()));
        }

        // Regular editor arrows navigate runs of the same Git marker.
        // Use the sparse gutter data so unchanged lines cost nothing on hover.
        let mut previous = None;
        let mut reached = 0;
        let mut total = 0;
        let len = editor.line_count();
        for &(line, _) in editor.git_change_lines() {
            if line >= len {
                break;
            }
            let marker = editor.git_marker_at(line);
            if marker != ' ' && previous != Some((line, marker)) {
                total += 1;
                if line <= editor.cursor_line {
                    reached = total;
                }
            }
            previous = Some((line + 1, marker));
        }
        (total > 0).then_some((reached.max(1), total))
    }

    /// Dispatch view / layout / display-toggle commands.
    pub(crate) fn execute_view_command(&mut self, id: &str) -> bool {
        match id {
            "cancel_paste" => self.cancel_pending_paste(),
            "file_details" => crate::ui_status::open_details(self),
            "customize_status_bar" => crate::ui_status::open_customization(self, None),
            "performance" => {
                if self.sidebar_undocked() {
                    // The card opens in the main window.
                    self.leave_undocked_sidebar();
                }
                crate::ui_performance_details::show_or_focus(self);
            }
            "toggle_maximized" => {
                // An undocked sidebar takes no room from the editor.
                let sidebar = self.show_explorer && !self.sidebar_undocked();
                let is_maximized = !sidebar && !self.show_panel;
                if is_maximized {
                    self.show_explorer = true;
                    self.show_panel = true;
                } else {
                    self.show_explorer = false;
                    crate::ui_panels::hide_for_layout(self);
                }
            }
            "toggle_word_count" => {
                self.show_word_count = !self.show_word_count;
                self.set_status_bar_item_pinned("word_count", self.show_word_count);
            }
            "toggle_indent_rainbow" => {
                self.indent_rainbow = !self.indent_rainbow;
            }
            "toggle_color_preview" => {
                self.show_color_preview = !self.show_color_preview;
            }
            "toggle_bracket_pair_colorization" => {
                self.bracket_pair_colorization = !self.bracket_pair_colorization;
            }
            "toggle_error_lens" => {
                self.error_lens = !self.error_lens;
            }
            "toggle_inlay_hints" => {
                self.show_inlay_hints = !self.show_inlay_hints;
                if !self.show_inlay_hints {
                    self.lsp_inlay_hints.clear();
                }
                self.lsp_inlay_hint_last_scroll = usize::MAX;
            }
            "toggle_code_lens" => {
                self.show_code_lenses = !self.show_code_lenses;
                if !self.show_code_lenses {
                    self.lsp_code_lenses.clear();
                }
                self.lsp_code_lens_last_version = u64::MAX;
            }
            "toggle_on_type_formatting" => {
                self.on_type_formatting_enabled = !self.on_type_formatting_enabled;
            }
            "toggle_semantic_tokens" => {
                self.show_semantic_tokens = !self.show_semantic_tokens;
                if !self.show_semantic_tokens {
                    self.lsp_semantic_tokens.clear();
                }
                self.invalidate_semantic_tokens();
            }
            "toggle_sticky_scroll" => {
                self.sticky_scroll = !self.sticky_scroll;
            }
            "toggle_screencast_mode" => {
                self.screencast_mode = !self.screencast_mode;
                if !self.screencast_mode {
                    self.screencast_keys.clear();
                }
            }
            "show_explorer" => {
                self.show_explorer_view();
                self.active_pane = crate::app::ActivePane::Explorer;
                self.terminal_panel_focused = false;
            }
            "toggle_explorer" | "toggle_sidebar" => self.toggle_explorer(),
            "toggle_review_mode" => self.toggle_review_mode(),
            crate::app_sidebar_window::COMMAND => self.request_sidebar_window(),
            "toggle_sidebar_auto_hide" => {
                self.set_sidebar_auto_hide(!self.sidebar_auto_hide.enabled);
            }
            "toggle_minimap" => {
                self.show_minimap = !self.show_minimap;
            }
            "ruler_80" => {
                if let Some(pos) = self.rulers.iter().position(|&r| r == 80) {
                    self.rulers.remove(pos);
                } else {
                    self.rulers.push(80);
                    self.rulers.sort_unstable();
                }
            }
            "ruler_120" => {
                if let Some(pos) = self.rulers.iter().position(|&r| r == 120) {
                    self.rulers.remove(pos);
                } else {
                    self.rulers.push(120);
                    self.rulers.sort_unstable();
                }
            }
            "ruler_clear" => {
                self.rulers.clear();
            }
            "center_screen" => {
                if let Some(ed) = self.editor_mut() {
                    ed.center_cursor();
                }
            }
            "toggle_panel" => {
                if self.in_review_mode() && self.active_pane != crate::app::ActivePane::Panel {
                    self.show_panel = true;
                    self.active_pane = crate::app::ActivePane::Panel;
                } else if self.show_panel {
                    self.terminal_panel_focused = false;
                    crate::ui_panels::close_panel(self);
                } else {
                    self.show_panel = true;
                }
            }
            "show_notifications" => {
                self.show_panel = true;
                crate::ui_panels::select_tab(self, 3);
                if self.in_review_mode() {
                    self.active_pane = crate::app::ActivePane::Panel;
                }
            }
            "toggle_problems" => crate::ui_panels::toggle_problems(self),
            "toggle_line_numbers" => {
                self.show_line_numbers = !self.show_line_numbers;
            }
            "toggle_indent_guides" => {
                self.show_indent_guides = !self.show_indent_guides;
            }
            "toggle_breadcrumbs" => {
                self.show_breadcrumbs = !self.show_breadcrumbs;
            }
            "toggle_activity_bar" => {
                if self.zen_mode {
                    let mut state = self
                        .zen_pre_state
                        .unwrap_or((true, true, false, true, true, true));
                    state.5 = !state.5;
                    self.zen_pre_state = Some(state);
                    self.show_activity_bar = false;
                } else {
                    self.show_activity_bar = !self.show_activity_bar;
                }
            }
            "toggle_status_bar" => {
                self.show_status_bar = !self.show_status_bar;
            }
            "toggle_tab_bar" => {
                self.show_tab_bar = !self.show_tab_bar;
            }
            "toggle_menu_bar" => {
                self.show_menu_bar = !self.show_menu_bar;
            }
            "toggle_relative_lines" => {
                self.relative_line_numbers = !self.relative_line_numbers;
            }
            "toggle_word_wrap" => self.toggle_editor_word_wrap(),
            "toggle_whitespace" => {
                let current_mode = self
                    .tabs
                    .get(self.active_tab)
                    .filter(|t| t.kind == TabKind::File)
                    .map(|t| t.editor.whitespace_mode)
                    .or_else(|| {
                        self.tabs
                            .iter()
                            .find(|t| t.kind == TabKind::File)
                            .map(|t| t.editor.whitespace_mode)
                    })
                    .or_else(|| {
                        self.groups
                            .iter()
                            .flat_map(|g| g.tabs.iter())
                            .find(|t| t.kind == TabKind::File)
                            .map(|t| t.editor.whitespace_mode)
                    })
                    .unwrap_or(crate::app::WhitespaceMode::None);
                let next_mode = current_mode.next();
                self.default_whitespace_mode = next_mode;
                for tab in &mut self.tabs {
                    if tab.kind == TabKind::File {
                        tab.editor.whitespace_mode = next_mode;
                    }
                }
                for group in &mut self.groups {
                    for tab in &mut group.tabs {
                        if tab.kind == TabKind::File {
                            tab.editor.whitespace_mode = next_mode;
                        }
                    }
                }
            }
            "toggle_cursor_style" => {
                use crate::app::CursorStyle;
                self.cursor_style = match self.cursor_style {
                    CursorStyle::Line => CursorStyle::Block,
                    CursorStyle::Block => CursorStyle::Underline,
                    CursorStyle::Underline => CursorStyle::Line,
                };
            }
            "toggle_cursor_blinking" => {
                self.cursor_blinking = !self.cursor_blinking;
            }
            "toggle_focus_mode" => {
                self.focus_mode = !self.focus_mode;
            }
            "toggle_sidebar_position" => {
                self.sidebar_right = !self.sidebar_right;
                self.notify(if self.sidebar_right {
                    "Sidebar: Right"
                } else {
                    "Sidebar: Left"
                });
            }
            "toggle_activity_bar_position" => {
                self.activity_bar_position = self.activity_bar_position.opposite();
                self.notify(format!(
                    "Activity Bar Position: {}",
                    self.activity_bar_position.label()
                ));
            }
            "toggle_zen" => {
                self.exit_review_mode();
                self.zen_mode = !self.zen_mode;
                self.zen_exit_area = None;
                if self.zen_mode {
                    if self.active_pane == crate::app::ActivePane::Chat {
                        self.active_pane = crate::app::ActivePane::Editor;
                    }
                    self.zen_pre_state = Some((
                        self.show_explorer,
                        self.show_minimap,
                        self.show_panel,
                        self.show_tab_bar,
                        self.show_status_bar,
                        self.show_activity_bar,
                    ));
                    self.show_explorer = false;
                    self.show_minimap = false;
                    crate::ui_panels::hide_for_layout(self);
                    self.show_tab_bar = false;
                    self.show_status_bar = false;
                    self.show_activity_bar = false;
                } else {
                    if let Some((exp, mini, panel, tabs, status, activity)) =
                        self.zen_pre_state.take()
                    {
                        self.show_explorer = exp;
                        self.show_minimap = mini;
                        self.show_panel = panel;
                        self.show_tab_bar = tabs;
                        self.show_status_bar = status;
                        self.show_activity_bar = activity;
                    } else {
                        self.show_explorer = true;
                        self.show_minimap = true;
                        self.show_tab_bar = true;
                        self.show_status_bar = true;
                        self.show_activity_bar = true;
                    }
                }
            }
            "toggle_diff_algorithm" => {
                use crate::{diff_algorithm::DiffAlgorithm, settings::SettingsScope};
                let algorithm = match self.diff_algorithm {
                    DiffAlgorithm::Smart => DiffAlgorithm::Classic,
                    DiffAlgorithm::Classic => DiffAlgorithm::Smart,
                };
                let scope = if self.settings_workspace.diff_algorithm.is_some() {
                    SettingsScope::Workspace
                } else {
                    SettingsScope::Global
                };
                self.save_diff_algorithm(scope, algorithm);
            }
            "toggle_diff_layout" => {
                if !self.should_render_diff_for_active_editor() {
                    return true;
                }
                // The commit toolbar controls all cards, even when the
                // selected file is an addition displayed in a single pane.
                let layout = if self.is_commit_details_tab() {
                    self.commit_details.review.mode.unwrap_or(self.diff_mode)
                } else {
                    self.diff_mode
                };
                self.diff_mode = match layout {
                    crate::app::DiffMode::SideBySide => crate::app::DiffMode::Inline,
                    crate::app::DiffMode::Inline => crate::app::DiffMode::SideBySide,
                    crate::app::DiffMode::Off => return true,
                };
                self.save_diff_layout_preference();
                if self.is_commit_details_tab() {
                    self.commit_details.review.forced_mode = Some(self.diff_mode);
                }
                // Keep the cached comparison and editor position while replacing
                // geometry that belongs to the previous layout on the next frame.
                self.diff_split_area = None;
                self.diff_divider_area = None;
                self.diff_left_code_area = None;
                self.diff_left_h_scrollbar_area = None;
                self.resizing_diff_split = false;
                self.dragging_diff_left_h_scrollbar = false;
                self.active_pane = crate::app::ActivePane::Editor;
            }
            "toggle_diff_view" => {
                use crate::app::DiffMode;
                if self.diff_mode == DiffMode::Off {
                    if !self.request_compare_with_git_async() {
                        self.notify("No git version found for this file");
                    } else {
                        self.notify(if self.preferred_diff_mode == DiffMode::Inline {
                            "Preparing inline diff"
                        } else {
                            "Preparing side-by-side diff"
                        });
                    }
                    return true;
                }
                self.diff_mode = match self.diff_mode {
                    DiffMode::Off => unreachable!(),
                    DiffMode::SideBySide => DiffMode::Inline,
                    DiffMode::Inline => DiffMode::Off,
                };
                match self.diff_mode {
                    DiffMode::Off => {
                        self.clear_diff_state();
                    }
                    DiffMode::SideBySide => {
                        self.refresh_git_line_status_async();
                    }
                    DiffMode::Inline => {
                        self.refresh_git_line_status_async();
                        self.scroll_to_first_diff_change();
                    }
                }
                self.save_diff_layout_preference();
            }
            "follow_diff_move" => {
                if let Some((id, original)) = self.move_at_diff_cursor() {
                    self.follow_diff_move(id, original);
                } else {
                    self.notify("Place the cursor on a moved line");
                }
            }
            "next_diff_hunk" | "prev_diff_hunk" => {
                let forward = id == "next_diff_hunk";
                if let Some(editor) = self.editor() {
                    let found = if self.should_render_diff_for_active_editor()
                        && !self.diff_render_cache.hunks.is_empty()
                    {
                        if forward {
                            self.diff_render_cache.next_hunk_target(editor.cursor_line)
                        } else {
                            self.diff_render_cache
                                .previous_hunk_target(editor.cursor_line)
                        }
                    } else {
                        git_hunk_target(editor, forward)
                    };
                    if let Some(line) = found {
                        self.jump_to_change(line);
                    } else {
                        self.notify("No changes");
                    }
                }
            }
            "compare_with_tab" => {
                if self.tabs.len() < 2 {
                    self.notify("Need at least 2 open tabs to compare");
                } else {
                    self.palette.active = true;
                    self.palette.query.clear();
                    self.palette.cursor = 0;
                    self.palette.selection_anchor = None;
                    self.palette.selected = 0;
                    self.palette.scroll_offset = 0;
                    self.palette.commands = self
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != self.active_tab)
                        .map(|(i, tab)| {
                            let name = tab.editor.file_display_name();
                            PaletteCommand {
                                name: format!("Compare with: {name}"),
                                shortcut: String::new(),
                                id: std::borrow::Cow::Owned(format!("diff_compare_{i}")),
                            }
                        })
                        .collect();
                }
            }
            "compare_with_git" => {
                if !self.request_compare_with_git_async() {
                    self.notify("No git version found for this file");
                }
            }
            "explorer_sort_name" => {
                self.explorer.sort_mode = crate::explorer::ExplorerSortMode::Name;
                self.refresh_explorer_tree_async();
            }
            "explorer_sort_size" => {
                self.explorer.sort_mode = crate::explorer::ExplorerSortMode::Size;
                self.refresh_explorer_tree_async();
            }
            "explorer_sort_modified" => {
                self.explorer.sort_mode = crate::explorer::ExplorerSortMode::Modified;
                self.refresh_explorer_tree_async();
            }
            "explorer_sort_type" => {
                self.explorer.sort_mode = crate::explorer::ExplorerSortMode::Type;
                self.refresh_explorer_tree_async();
            }
            "markdown_preview" => {
                self.toggle_markdown_preview_tab();
            }
            "split_next_tab" | "split_prev_tab" => {
                let panes = self.desk_panes();
                if panes.len() > 1 {
                    let current = panes
                        .iter()
                        .position(|&i| i == self.active_group)
                        .unwrap_or(0);
                    let next = if id == "split_next_tab" {
                        (current + 1) % panes.len()
                    } else {
                        (current + panes.len() - 1) % panes.len()
                    };
                    self.switch_group(panes[next]);
                }
            }
            "split_editor" | "split_editor_right" => {
                self.split_editor_tab(self.active_tab, TabDropZone::Right)
            }
            "split_editor_down" => self.split_editor_tab(self.active_tab, TabDropZone::Bottom),
            "split_editor_left" => self.split_editor_tab(self.active_tab, TabDropZone::Left),
            "split_editor_up" => self.split_editor_tab(self.active_tab, TabDropZone::Top),
            "close_split" => {
                self.close_all_splits();
            }
            "close_group_tabs" => {
                self.close_tabs_matching(|_| true);
            }
            _ => return false,
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Helper: execute a view command via the full palette dispatcher.
    fn exec(app: &mut App, id: &str) -> bool {
        app.execute_palette_command(id)
    }

    // ---------- simple boolean toggles ----------

    #[test]
    fn toggle_explorer() {
        let mut app = App::test_new();
        assert!(app.show_explorer);
        exec(&mut app, "toggle_explorer");
        assert!(!app.show_explorer);
        exec(&mut app, "toggle_explorer");
        assert!(app.show_explorer);
    }

    #[test]
    fn toggle_sidebar_alias() {
        let mut app = App::test_new();
        assert!(app.show_explorer);
        exec(&mut app, "toggle_sidebar");
        assert!(!app.show_explorer);
    }

    #[test]
    fn toggle_minimap() {
        let mut app = App::test_new();
        assert!(app.show_minimap);
        exec(&mut app, "toggle_minimap");
        assert!(!app.show_minimap);
        exec(&mut app, "toggle_minimap");
        assert!(app.show_minimap);
    }

    #[test]
    fn toggle_panel() {
        let mut app = App::test_new();
        assert!(!app.show_panel);
        exec(&mut app, "toggle_panel");
        assert!(app.show_panel);
        exec(&mut app, "toggle_panel");
        assert!(!app.show_panel);
    }

    #[test]
    fn toggle_line_numbers() {
        let mut app = App::test_new();
        assert!(app.show_line_numbers);
        exec(&mut app, "toggle_line_numbers");
        assert!(!app.show_line_numbers);
    }

    #[test]
    fn toggle_indent_guides() {
        let mut app = App::test_new();
        assert!(app.show_indent_guides);
        exec(&mut app, "toggle_indent_guides");
        assert!(!app.show_indent_guides);
    }

    #[test]
    fn toggle_breadcrumbs() {
        let mut app = App::test_new();
        assert!(app.show_breadcrumbs);
        exec(&mut app, "toggle_breadcrumbs");
        assert!(!app.show_breadcrumbs);
    }

    #[test]
    fn toggle_diff_layout_ignores_unrelated_editors() {
        let mut app = App::test_new();
        let mut editor = crate::editor::Editor::new();
        editor.file_path = Some("other.txt".into());
        app.tabs.push(crate::app::Tab::new_file(editor));
        app.diff_mode = crate::app::DiffMode::SideBySide;
        app.compare_base_content = Some("before\n".into());
        app.diff_target_path = Some("compared.txt".into());

        exec(&mut app, "toggle_diff_layout");
        assert!(app.diff_mode == crate::app::DiffMode::SideBySide);
        assert!(app.is_menu_cmd_disabled("toggle_diff_layout"));
        app.clear_diff_state();
        exec(&mut app, "toggle_diff_layout");
        assert!(app.diff_mode == crate::app::DiffMode::Off);
        assert!(!app.bg_git_compare_running);
    }

    #[test]
    fn diff_hunk_commands_use_cached_compare_hunks() {
        let base = "zero\nold one\ntwo\nold three\nfour\n";
        let target = "zero\nnew one\ntwo\nnew three\nfour\n";
        let mut app = App::test_new();
        let mut editor = crate::editor::Editor::new();
        editor.rope = ropey::Rope::from_str(target);
        app.tabs.push(crate::app::Tab::new_file(editor));
        app.active_tab = 0;
        app.diff_mode = crate::app::DiffMode::SideBySide;
        app.compare_base_content = Some(base.to_string().into());
        app.set_compare_diff_lines(crate::app::compute_file_diff(base, target));
        app.editor_mut()
            .expect("active editor")
            .clear_git_line_status();

        exec(&mut app, "next_diff_hunk");
        assert_eq!(app.editor().expect("active editor").cursor_line, 1);
        exec(&mut app, "next_diff_hunk");
        assert_eq!(app.editor().expect("active editor").cursor_line, 3);
        exec(&mut app, "prev_diff_hunk");
        assert_eq!(app.editor().expect("active editor").cursor_line, 1);
    }

    #[test]
    fn git_hunk_commands_wrap_from_inside_the_first_and_last_hunks() {
        let mut app = App::test_new();
        let mut editor =
            crate::editor::Editor::test_with_text("one\ntwo\nthree\nfour\nfive\nsix\n");
        editor.set_git_line_status(vec!['M', 'M', ' ', 'M', 'M']);
        editor.set_cursor(1, 0);
        app.tabs.push(crate::app::Tab::new_file(editor));

        exec(&mut app, "prev_diff_hunk");
        assert_eq!(app.editor().unwrap().cursor_line, 3);
        app.editor_mut().unwrap().set_cursor(4, 0);
        exec(&mut app, "next_diff_hunk");
        assert_eq!(app.editor().unwrap().cursor_line, 0);
    }

    #[test]
    fn toggle_activity_bar_changes_visibility() {
        let mut app = App::test_new();
        assert!(app.show_activity_bar);
        exec(&mut app, "toggle_activity_bar");
        assert!(!app.show_activity_bar);
        exec(&mut app, "toggle_activity_bar");
        assert!(app.show_activity_bar);
    }

    #[test]
    fn toggle_status_bar() {
        let mut app = App::test_new();
        assert!(app.show_status_bar);
        exec(&mut app, "toggle_status_bar");
        assert!(!app.show_status_bar);
    }

    #[test]
    fn toggle_tab_bar() {
        let mut app = App::test_new();
        assert!(app.show_tab_bar);
        exec(&mut app, "toggle_tab_bar");
        assert!(!app.show_tab_bar);
    }

    #[test]
    fn toggle_menu_bar() {
        let mut app = App::test_new();
        assert!(app.show_menu_bar);
        exec(&mut app, "toggle_menu_bar");
        assert!(!app.show_menu_bar);
    }

    #[test]
    fn toggle_relative_line_numbers() {
        let mut app = App::test_new();
        assert!(!app.relative_line_numbers);
        exec(&mut app, "toggle_relative_lines");
        assert!(app.relative_line_numbers);
    }

    #[test]
    fn toggle_word_count() {
        let mut app = App::test_new();
        assert!(!app.show_word_count);
        exec(&mut app, "toggle_word_count");
        assert!(app.show_word_count);
    }

    #[test]
    fn toggle_sticky_scroll() {
        let mut app = App::test_new();
        assert!(app.sticky_scroll);
        exec(&mut app, "toggle_sticky_scroll");
        assert!(!app.sticky_scroll);
    }

    #[test]
    fn toggle_cursor_blinking() {
        let mut app = App::test_new();
        assert!(app.cursor_blinking);
        exec(&mut app, "toggle_cursor_blinking");
        assert!(!app.cursor_blinking);
    }

    #[test]
    fn toggle_focus_mode() {
        let mut app = App::test_new();
        assert!(!app.focus_mode);
        exec(&mut app, "toggle_focus_mode");
        assert!(app.focus_mode);
    }

    #[test]
    fn toggle_sidebar_position() {
        let mut app = App::test_new();
        assert!(!app.sidebar_right);
        exec(&mut app, "toggle_sidebar_position");
        assert!(app.sidebar_right);
    }

    #[test]
    fn toggle_screencast_mode() {
        let mut app = App::test_new();
        assert!(!app.screencast_mode);
        exec(&mut app, "toggle_screencast_mode");
        assert!(app.screencast_mode);
    }

    #[test]
    fn toggle_error_lens() {
        let mut app = App::test_new();
        assert!(!app.error_lens);
        exec(&mut app, "toggle_error_lens");
        assert!(app.error_lens);
        assert!(app.notification_history.is_empty());
        exec(&mut app, "toggle_error_lens");
        assert!(!app.error_lens);
    }

    #[test]
    fn toggle_indent_rainbow() {
        let mut app = App::test_new();
        assert!(!app.indent_rainbow);
        exec(&mut app, "toggle_indent_rainbow");
        assert!(app.indent_rainbow);
    }

    #[test]
    fn toggle_color_preview() {
        let mut app = App::test_new();
        assert!(!app.show_color_preview);
        exec(&mut app, "toggle_color_preview");
        assert!(app.show_color_preview);
        exec(&mut app, "toggle_color_preview");
        assert!(!app.show_color_preview);
    }

    #[test]
    fn toggle_bracket_pair_colorization() {
        let mut app = App::test_new();
        assert!(app.bracket_pair_colorization);
        exec(&mut app, "toggle_bracket_pair_colorization");
        assert!(!app.bracket_pair_colorization);
    }

    // ---------- compound / stateful commands ----------

    #[test]
    fn toggle_maximized_hides_and_restores() {
        let mut app = App::test_new();
        // defaults: explorer=true, panel=false → not maximized
        exec(&mut app, "toggle_maximized");
        assert!(!app.show_explorer);
        assert!(!app.show_panel);
        // toggle again → restores both
        exec(&mut app, "toggle_maximized");
        assert!(app.show_explorer);
        assert!(app.show_panel);
    }

    #[test]
    fn toggle_zen_saves_and_restores_state() {
        let mut app = App::test_new();
        assert!(!app.zen_mode);
        let pre_explorer = app.show_explorer;
        let pre_minimap = app.show_minimap;
        app.show_activity_bar = false;

        exec(&mut app, "toggle_zen");
        assert!(app.zen_mode);
        assert!(!app.show_explorer);
        assert!(!app.show_minimap);
        assert!(!app.show_panel);
        assert!(!app.show_tab_bar);
        assert!(!app.show_status_bar);
        assert!(!app.show_activity_bar);

        exec(&mut app, "toggle_zen");
        assert!(!app.zen_mode);
        assert_eq!(app.show_explorer, pre_explorer);
        assert_eq!(app.show_minimap, pre_minimap);
        assert!(!app.show_activity_bar);
    }

    #[test]
    fn toggle_cursor_style_cycles() {
        use crate::app::CursorStyle;
        let mut app = App::test_new();
        assert!(matches!(app.cursor_style, CursorStyle::Line));
        exec(&mut app, "toggle_cursor_style");
        assert!(matches!(app.cursor_style, CursorStyle::Block));
        exec(&mut app, "toggle_cursor_style");
        assert!(matches!(app.cursor_style, CursorStyle::Underline));
        exec(&mut app, "toggle_cursor_style");
        assert!(matches!(app.cursor_style, CursorStyle::Line));
    }

    // ---------- ruler commands ----------

    #[test]
    fn ruler_80_toggles() {
        let mut app = App::test_new();
        let had_80 = app.rulers.contains(&80);
        exec(&mut app, "ruler_80");
        assert_eq!(app.rulers.contains(&80), !had_80);
        exec(&mut app, "ruler_80");
        assert_eq!(app.rulers.contains(&80), had_80);
    }

    #[test]
    fn ruler_120_adds_and_removes() {
        let mut app = App::test_new();
        assert!(!app.rulers.contains(&120));
        exec(&mut app, "ruler_120");
        assert!(app.rulers.contains(&120));
        exec(&mut app, "ruler_120");
        assert!(!app.rulers.contains(&120));
    }

    #[test]
    fn ruler_clear() {
        let mut app = App::test_new();
        exec(&mut app, "ruler_120");
        assert!(!app.rulers.is_empty());
        exec(&mut app, "ruler_clear");
        assert!(app.rulers.is_empty());
    }

    // ---------- unknown command ----------

    #[test]
    fn unknown_command_returns_false() {
        let mut app = App::test_new();
        assert!(!app.execute_view_command("nonexistent_command_xyz"));
    }

    // ---------- LSP-related toggles clear cached data ----------

    #[test]
    fn toggle_inlay_hints_clears_cache() {
        let mut app = App::test_new();
        assert!(app.show_inlay_hints);
        exec(&mut app, "toggle_inlay_hints");
        assert!(!app.show_inlay_hints);
        assert!(app.lsp_inlay_hints.is_empty());
    }

    #[test]
    fn toggle_code_lens_clears_cache() {
        let mut app = App::test_new();
        assert!(app.show_code_lenses);
        exec(&mut app, "toggle_code_lens");
        assert!(!app.show_code_lenses);
        assert!(app.lsp_code_lenses.is_empty());
    }

    #[test]
    fn toggle_semantic_tokens_clears_cache() {
        let mut app = App::test_new();
        assert!(app.show_semantic_tokens);
        exec(&mut app, "toggle_semantic_tokens");
        assert!(!app.show_semantic_tokens);
        assert!(app.lsp_semantic_tokens.is_empty());
    }

    #[test]
    fn toggle_on_type_formatting() {
        let mut app = App::test_new();
        assert!(!app.on_type_formatting_enabled);
        exec(&mut app, "toggle_on_type_formatting");
        assert!(app.on_type_formatting_enabled);
    }

    // ---------- show_notifications ----------

    #[test]
    fn show_notifications_opens_panel() {
        let mut app = App::test_new();
        assert!(!app.show_panel);
        exec(&mut app, "show_notifications");
        assert!(app.show_panel);
        assert_eq!(app.panel_tab, 3);
    }
}
