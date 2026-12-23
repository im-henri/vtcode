use std::path::Path;

#[cfg(test)]
use crate::app::compute_file_diff;
use crate::app::{ActivePane, App, DiffMode, NotifyLevel, SidebarView};
use crate::app_settings_ui::SHORTCUT_GROUPS;

pub(crate) const BINARY_DIFF_MESSAGE: &str = "Diff is unavailable for binary files.";

pub(crate) struct SearchResultClick {
    result: crate::app::GlobalSearchResult,
    position: (u16, u16),
    time: std::time::Instant,
    serial: u64,
    workspace: u64,
    search: u64,
}

#[cfg(test)]
#[path = "palette_theme_tests.rs"]
mod palette_theme_tests;

#[cfg(test)]
#[path = "syntax_reload_tests.rs"]
mod syntax_reload_tests;

#[cfg(test)]
#[path = "app_workbench_search_performance_tests.rs"]
mod workbench_search_performance_tests;

/// One side of Select for Compare / Compare with Selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompareSource {
    /// A file; its open editor, saved or not, wins over the disk copy.
    Path(std::path::PathBuf),
    /// An untitled editor, by navigation id: it has no path to look up.
    Buffer(u64),
}

enum CompareBaseSnapshot {
    Text(std::sync::Arc<str>),
    Rope(ropey::Rope),
    Disk(std::path::PathBuf),
}

type ProblemItem = crate::background::ProblemItem;
type ProblemAnalysis = (Vec<ProblemItem>, usize, usize, usize, usize);

fn analyze_problem_snapshots(files: Vec<(String, ropey::Rope, u64)>) -> ProblemAnalysis {
    let markers = ["TODO", "FIXME", "HACK", "BUG", "NOTE"];
    let mut items = Vec::with_capacity(64);
    let mut line_buf = String::with_capacity(128);

    'files: for (file_name, rope, navigation_id) in files {
        for (line_index, line) in rope.lines().enumerate() {
            if items.len() >= 1_000 {
                break 'files;
            }
            let text = if let Some(text) = line.as_str() {
                text
            } else {
                line_buf.clear();
                for chunk in line.chunks() {
                    line_buf.push_str(chunk);
                }
                &line_buf
            };
            let marker = markers.iter().find(|marker| {
                text.find(*marker).is_some_and(|position| {
                    let end = position + marker.len();
                    let bytes = text.as_bytes();
                    let before_ok = position == 0 || !bytes[position - 1].is_ascii_alphanumeric();
                    let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
                    before_ok && after_ok
                })
            });
            if let Some(marker) = marker {
                items.push((
                    file_name.clone(),
                    line_index + 1,
                    (*marker).to_string(),
                    text.trim().to_string(),
                    navigation_id,
                ));
            }
        }
    }

    let severity = |marker: &str| match marker {
        "FIXME" | "BUG" => 0,
        "TODO" | "HACK" => 1,
        _ => 2,
    };
    items.sort_unstable_by(|left, right| {
        severity(&left.2)
            .cmp(&severity(&right.2))
            .then(left.0.cmp(&right.0))
            .then(left.1.cmp(&right.1))
            .then(left.4.cmp(&right.4))
    });

    let mut errors = 0;
    let mut warnings = 0;
    let mut info = 0;
    let mut files_seen = rustc_hash::FxHashSet::default();
    for (_, _, marker, _, navigation_id) in &items {
        match marker.as_str() {
            "FIXME" | "BUG" => errors += 1,
            "TODO" | "HACK" => warnings += 1,
            "NOTE" => info += 1,
            _ => {}
        }
        files_seen.insert(*navigation_id);
    }
    let file_count = files_seen.len();
    drop(files_seen);
    (items, errors, warnings, info, file_count)
}

impl App {
    pub(crate) fn problems_analysis_target(&self) -> crate::background::ProblemsAnalysisTarget {
        crate::background::ProblemsAnalysisTarget {
            active_group: self.active_group,
            files: self
                .tabs
                .iter()
                .filter(|tab| !tab.editor.large_file_mode && !tab.editor.bg_loading)
                .map(|tab| crate::background::ProblemsFileTarget {
                    navigation_id: tab.editor.navigation_id,
                    file_path: tab.editor.file_path.clone(),
                    file_name: tab.editor.file_display_name().into_owned(),
                    content_version: tab.editor.content_version,
                    len_bytes: tab.editor.rope.len_bytes(),
                    line_count: tab.editor.rope.len_lines(),
                })
                .collect(),
        }
    }

    /// Validate a completed scan without rebuilding owned filenames on each draw.
    pub(crate) fn problems_analysis_is_current(
        &self,
        target: &crate::background::ProblemsAnalysisTarget,
    ) -> bool {
        if target.active_group != self.active_group {
            return false;
        }
        let mut files = target.files.iter();
        for editor in self
            .tabs
            .iter()
            .map(|tab| &tab.editor)
            .filter(|editor| !editor.large_file_mode && !editor.bg_loading)
        {
            let Some(file) = files.next() else {
                return false;
            };
            if file.navigation_id != editor.navigation_id
                || file.content_version != editor.content_version
                || file.len_bytes != editor.rope.len_bytes()
                || file.line_count != editor.rope.len_lines()
                || file.file_path.as_ref().map(|path| path.as_os_str())
                    != editor.file_path.as_ref().map(|path| path.as_os_str())
                || file.file_name != editor.file_display_name()
            {
                return false;
            }
        }
        files.next().is_none()
    }

    /// Queue an exact Problems-panel scan. Rope snapshots share their backing
    /// tree, so requesting analysis does no whole-document work on the UI.
    pub(crate) fn request_problems_analysis(&mut self) {
        if self.bg_problems_analysis_running
            || self
                .cached_problems_target
                .as_ref()
                .is_some_and(|target| self.problems_analysis_is_current(target))
        {
            return;
        }
        let target = self.problems_analysis_target();
        let files = self
            .tabs
            .iter()
            .filter(|tab| !tab.editor.large_file_mode && !tab.editor.bg_loading)
            .map(|tab| {
                (
                    tab.editor.file_display_name().into_owned(),
                    tab.editor.rope.clone(),
                    tab.editor.navigation_id,
                )
            })
            .collect();
        let sender = self.background.sender.clone();
        let pool_sender = self.background.pool_sender();
        self.bg_problems_analysis_running = true;
        let queued = pool_sender.send(Box::new(move || {
            let (items, error_count, warning_count, info_count, file_count) =
                analyze_problem_snapshots(files);
            let _ = sender.send(crate::background::BackgroundResult::ProblemsAnalysis {
                target,
                items,
                error_count,
                warning_count,
                info_count,
                file_count,
            });
        }));
        if queued.is_err() {
            self.bg_problems_analysis_running = false;
        }
    }

    pub(crate) fn clear_drag_states(&mut self) {
        self.explorer_click_collapse = None;
        if let Some(peek) = self.hunk_peek.as_mut() {
            peek.cancel_drag();
        }
        crate::ui_extension_info::cancel_drag(self);
        self.context_menu_button_drag = None;
        self.search_bar_layout.resizing = false;
        self.commit_input.scrollbar_drag = None;
        self.commit_details.divider_drag = None;
        self.commit_details.scrollbar_drag = None;
        self.commit_details.review.horizontal_drag = None;
        self.commit_details.text.cancel_drag();
        self.chat.layout.dragging = None;
        self.chat.scroll_drag = None;
        self.dragging_tab = None;
        self.dragging_tab_source_group = None;
        self.dragging_terminal_tab = None;
        self.dragging_explorer_path = None;
        self.explorer_drop_target_idx = None;
        self.dragging_text = false;
        self.dragging_text_start = None;
        self.editor_selection_drag = None;
        self.editor_selection_scroll_at = None;
        self.alt_cursor_mouse_down_active = false;
        self.tab_drop_zone = None;
        self.tab_drop_target_group = None;
        self.terminal_dock_drop_target = None;
        self.resizing_explorer = false;
        self.explorer_scrollbar_drag = None;
        self.global_search_scroll_drag = None;
        self.explorer_context_scrollbar_drag = None;
        self.resizing_panel = false;
        if self.terminal_sidebar.dragging() {
            self.drag_start_pos = None;
        }
        self.terminal_sidebar.cancel_drag();
        self.terminal_scrollbar.cancel_drag();
        self.resizing_sc_graph = false;
        self.resizing_split = false;
        self.resizing_diff_split = false;
        self.settings_scrollbar_drag = None;
        self.dragging_settings_categories = false;
        self.dragging_divider = None;
        self.dragging_v_scrollbar = false;
        self.dragging_h_scrollbar = false;
        self.dragging_diff_left_h_scrollbar = false;
        self.dragging_minimap = false;
        self.minimap_drag_start = None;
        self.minimap_resize.cancel();
    }

    pub(crate) fn clear_tab_tooltip(&mut self) {
        self.tab_tooltip_tab = None;
        self.tab_tooltip_group = None;
        self.tab_tooltip_hover_start = None;
        self.tab_tooltip_shown = false;
        if self.dock_style_tabs {
            self.dock_tabs.get_mut().tooltip_title_fits = false;
        }
    }

    pub(crate) fn reset_hover_states(&mut self) {
        self.mouse_position_known = false;
        self.clear_tab_tooltip();
        self.chrome_hover = crate::ui_status::HoverState::default();
        self.hovered_tab = None;
        self.hovered_tab_close_btn = false;
        self.hovered_tab_scroll_left = false;
        self.hovered_tab_scroll_right = false;
        self.hovered_activity = None;
        self.hovered_menu = None;
        self.hovered_status_item = None;
        self.hovered_explorer = None;
        self.hovered_close_button = false;
        self.hovered_panel_close = false;
        self.hovered_panel_tab = None;
        self.hovered_terminal_plus = false;
        self.hovered_terminal_tab = None;
        self.hovered_terminal_close = None;
        self.hovered_terminal_sidebar_toggle = false;
        self.hovered_new_tab_button = false;
        self.hovered_scrollbar = false;
        self.hovered_minimap = false;
        self.hovered_h_scrollbar = false;
        self.hovered_search_toggle = None;
        self.hovered_gutter_line = None;
        self.hovered_editor_pos = None;
    }

    pub(crate) fn sync_activity_bar_selection(&mut self) {
        self.activity_bar_selected = match self.sidebar_view {
            SidebarView::Explorer => 0,
            SidebarView::Search => 1,
            SidebarView::SourceControl => 2,
            SidebarView::Extensions => 4,
            SidebarView::Remote => 3,
            SidebarView::Custom => self.active_extension_activity(),
            SidebarView::Settings => usize::MAX,
        };
    }

    /// Clear transient editor state that shouldn't persist across tab switches.
    pub(crate) fn clear_transient_editor_state(&mut self) {
        self.dismiss_vtcomplete();
        self.clear_inline_context();
        self.clear_tab_tooltip();
        self.clear_lsp_link_hover();
        self.dismiss_lsp_hover();
    }

    pub(crate) fn clear_lsp_hover(&mut self) -> bool {
        let visible = self.lsp_hover_active && self.lsp_manager.hover_content.is_some();
        self.lsp_hover_active = false;
        self.lsp_hover_pending_pos = None;
        self.lsp_hover_request_time = None;
        let id = self.lsp_manager.active_hover_id.take();
        self.lsp_manager.cancel_request_id(id);
        self.lsp_manager.hover_content = None;
        visible
    }

    pub(crate) fn dismiss_lsp_hover(&mut self) {
        self.keyboard_hover = false;
        self.clear_lsp_hover();
        self.lsp_hover_suppressed = true;
    }

    pub(crate) fn open_palette(&mut self) {
        if self.palette.active {
            self.close_palette();
            return;
        }
        self.clear_drag_states();
        self.refresh_palette_commands();
        self.palette.active = true;
        self.palette.install_theme_mode = false;
        self.palette.install_extension_mode = false;
        self.palette.install_syntax_mode = false;
        self.palette.query.clear();
        self.palette.cursor = 0;
        self.palette.selection_anchor = None;
        self.palette.selected = 0;
        self.palette.scroll_offset = 0;
        self.update_palette_filter();
    }

    pub(crate) fn close_palette(&mut self) {
        self.cancel_extension_version_flow();
        self.palette.active = false;
        self.palette.install_theme_mode = false;
        self.palette.install_extension_mode = false;
        self.palette.install_syntax_mode = false;
        self.restore_palette_theme_preview();
    }

    pub(crate) fn palette_selected_theme_key(&self) -> Option<String> {
        let &index = self.palette.filtered.get(self.palette.selected)?;
        if self.extension_palette_action_map.contains_key(&index) {
            return None;
        }
        let command = self.palette.commands.get(index)?;
        let key = crate::app_theme::config_key_from_command_id(&command.id)?;
        self.loaded_themes
            .iter()
            .any(|theme| theme.config_key == key)
            .then_some(key)
    }

    pub(crate) fn preview_palette_theme(&mut self) {
        let selected = if self.palette.active && !self.theme_install_prompt_visible() {
            self.palette_selected_theme_key()
        } else {
            None
        };
        if let Some(key) = selected {
            // Repeated mouse movement and text-cursor keys must not restart
            // syntax highlighting for an unchanged preview.
            if key != self.theme_key {
                self.palette
                    .theme_preview_original
                    .get_or_insert_with(|| self.theme_key.clone());
                self.set_theme_by_key(&key);
            }
        } else {
            self.restore_palette_theme_preview();
        }
    }

    pub(crate) fn restore_palette_theme_preview(&mut self) {
        if let Some(original) = self.palette.theme_preview_original.take() {
            if self.theme_key != original {
                self.set_theme_by_key(&original);
            }
        }
    }

    /// Settings/session snapshots must never commit a highlighted theme preview.
    pub(crate) fn committed_theme_key(&self) -> &str {
        self.palette
            .theme_preview_original
            .as_deref()
            .or_else(|| {
                if self.settings_dropdown_committed {
                    None
                } else {
                    self.settings_dropdown_theme_original.as_deref()
                }
            })
            .unwrap_or(&self.theme_key)
    }

    pub(crate) fn update_palette_filter(&mut self) {
        self.filter_palette_commands();
        self.preview_palette_theme();
    }

    pub(crate) fn filter_palette_commands(&mut self) {
        if self.theme_install_prompt_visible() {
            self.palette.filtered.clear();
            return;
        }
        let query = &self.palette.query;
        if query.is_empty() {
            // Show recently used commands first, then the rest
            // Build reverse map: recent_key -> index for O(1) lookup
            let mut key_to_index: rustc_hash::FxHashMap<String, usize> =
                rustc_hash::FxHashMap::default();
            for i in 0..self.palette.commands.len() {
                key_to_index.insert(self.palette_recent_key_for_index(i), i);
            }
            let mut recent_indices: Vec<usize> = Vec::new();
            let mut recent_set = rustc_hash::FxHashSet::default();
            for recent_id in &self.palette.recent {
                if let Some(&pos) = key_to_index.get(recent_id) {
                    if recent_set.insert(pos) {
                        recent_indices.push(pos);
                    }
                }
            }
            let mut rest: Vec<usize> = (0..self.palette.commands.len())
                .filter(|i| !recent_set.contains(i))
                .collect();
            recent_indices.append(&mut rest);
            self.palette.filtered = recent_indices;
        } else {
            // Commands always ignore case. Normalize once so uppercase input
            // cannot enable smart case or change the result ranking.
            let query = query.to_ascii_lowercase();
            let mut scorer = crate::fuzzy_score::PreparedFuzzyScore::new(&query);
            let mut scored: Vec<(usize, i64)> = self
                .palette
                .commands
                .iter()
                .enumerate()
                .filter_map(|(i, cmd)| scorer.score(&cmd.name).map(|score| (i, score)))
                .collect();
            scored.sort_by(|a, b| b.1.cmp(&a.1));
            self.palette.filtered = scored.into_iter().map(|(i, _)| i).collect();
        }
        if !crate::ui_workspaces::can_close(self) {
            self.palette
                .filtered
                .retain(|&index| self.palette.commands[index].id != "workspace_close");
        }
        if self.open_folder_count() == 0 {
            self.palette.filtered.retain(|&index| {
                !matches!(
                    self.palette.commands[index].id.as_ref(),
                    "workspace_set_save" | "workspace_add" | "workspace_switch"
                )
            });
        }
        if !self.has_open_folder() {
            self.palette.filtered.retain(|&index| {
                let id = self.palette.commands[index].id.as_ref();
                !id.starts_with("git_")
                    && !matches!(
                        id,
                        "source_control_toggle"
                            | "open_parent"
                            | "goto_workspace_symbol"
                            | "open_workspace_settings_json"
                            | "new_folder"
                            | "replace_all_in_files"
                    )
            });
        }
        if self.palette.selected >= self.palette.filtered.len() {
            self.palette.selected = 0;
        }
    }

    pub(crate) fn palette_recent_key_for_index(&self, index: usize) -> String {
        if let Some(action) = self.extension_palette_action_map.get(&index) {
            return action.recent_key();
        }
        self.palette.commands[index].id.to_string()
    }

    /// Rebuild the cached keybinding settings entries (label/value/id).
    /// Call once after keybindings are loaded or modified.
    pub(crate) fn rebuild_keybinding_settings_cache(&mut self) {
        let mut by_command = rustc_hash::FxHashMap::default();
        for (index, binding) in self.keybindings.iter().enumerate() {
            by_command
                .entry(binding.id)
                .or_insert_with(Vec::new)
                .push(index);
        }

        self.keybinding_settings_cache.clear();
        let mut append_group = |name: &str, indices: Vec<usize>| {
            if indices.is_empty() {
                return;
            }
            let slug = name.to_ascii_lowercase().replace(' ', "_");
            self.keybinding_settings_cache.push((
                format!("── {name} ──"),
                String::new(),
                format!("heading_kb_{slug}"),
            ));
            for index in indices {
                let binding = &self.keybindings[index];
                self.keybinding_settings_cache.push((
                    format!("Shortcut: {}", binding.label),
                    binding.display(),
                    format!("kb_{index}"),
                ));
            }
        };
        for &(name, commands) in SHORTCUT_GROUPS {
            let indices = commands
                .iter()
                .filter_map(|&id| by_command.remove(id))
                .flatten()
                .collect();
            append_group(name, indices);
        }

        // Keep any as-yet uncategorized bindings accessible in registration order.
        if !by_command.is_empty() {
            let mut remaining: Vec<_> = by_command.into_values().flatten().collect();
            remaining.sort_unstable();
            append_group("Other", remaining);
        }
        self.refresh_shortcut_hints();
    }

    pub(crate) fn toggle_explorer(&mut self) {
        if self.sidebar_undocked() {
            self.toggle_undocked_sidebar_focus();
            return;
        }
        if self.sidebar_is_visible() {
            self.show_explorer = false;
        } else {
            self.reveal_sidebar();
        }
        if !self.show_explorer && self.active_pane == ActivePane::Explorer {
            self.active_pane = ActivePane::Editor;
        }
    }

    // ── Global search ──────────────────────────────────────────────────

    pub(crate) fn focus_global_search(&mut self) {
        self.show_explorer = true;
        self.sidebar_view = SidebarView::Search;
        self.activity_bar_selected = 1;
        self.active_pane = ActivePane::Explorer;
        self.global_search_active = true;
        self.global_search_results_focused = false;
        self.search_focus_field = 0;
        self.search_input_focused = false;
        self.terminal_panel_focused = false;
    }

    pub(crate) fn open_global_search_result(&mut self) -> bool {
        self.global_search_selected_header = None;
        self.push_global_search_history();
        if !self.is_global_search_result_visible(self.global_search_selected) {
            return false;
        }
        if let Some(result) = self
            .global_search_results
            .get(self.global_search_selected)
            .cloned()
        {
            self.push_nav_history();
            self.open_file_from_search(&result.file_path);
            if let Some(ed) = self.editor_mut() {
                let position = (result.line_num.saturating_sub(1), result.col_start);
                ed.clear_selection();
                ed.set_centered_cursor(position.0, position.1);
            }
            self.finish_navigation();
            return true;
        }
        false
    }

    pub(crate) fn click_global_search_result(&mut self, index: usize, column: u16, row: u16) {
        let Some(result) = self.global_search_results.get(index).cloned() else {
            return;
        };
        let time = std::time::Instant::now();
        let position = (column, row);
        let keep_open = self
            .global_search_result_click
            .as_ref()
            .is_some_and(|last| {
                last.serial.wrapping_add(1) == self.mouse_press_serial
                    && last.position == position
                    && last.workspace == self.workspace_generation
                    && last.search == self.search_generation
                    && time.duration_since(last.time) < std::time::Duration::from_millis(400)
                    && last.result.file_path == result.file_path
                    && last.result.line_num == result.line_num
                    && last.result.col_start == result.col_start
                    && last.result.col_end == result.col_end
            });
        self.global_search_result_click = Some(SearchResultClick {
            result: result.clone(),
            position,
            time,
            serial: self.mouse_press_serial,
            workspace: self.workspace_generation,
            search: self.search_generation,
        });
        self.global_search_selected_header = None;
        self.global_search_selected = index;
        self.preview_global_search_result();
        if keep_open
            && self.tabs.get(self.active_tab).is_some_and(|tab| {
                tab.kind == crate::app::TabKind::File
                    && tab
                        .editor
                        .file_path
                        .as_deref()
                        .is_some_and(|path| Self::same_open_path(path, &result.file_path))
            })
        {
            self.pin_preview_tab();
        }
    }

    /// Show the selected match while keeping keyboard focus in search.
    pub(crate) fn preview_global_search_result(&mut self) {
        if !matches!(
            self.global_search_selected_row(),
            Some(crate::search_results::SearchRow::Header(_))
        ) {
            self.open_global_search_result();
        }
        self.focus_global_search_results();
        self.reveal_global_search_selection();
    }

    pub(crate) fn focus_global_search_results(&mut self) {
        self.active_pane = ActivePane::Explorer;
        self.global_search_active = !self.apply_global_search_collapsed_visibility();
        self.global_search_results_focused = true;
        self.search_input_focused = false;
        self.terminal_panel_focused = false;
    }

    pub(crate) fn close_global_search(&mut self) {
        let sidebar = self.apply_global_search_collapsed_visibility();
        self.global_search_active = false;
        self.global_search_results_focused = sidebar && self.active_pane == ActivePane::Explorer;
        if !sidebar {
            self.active_pane = ActivePane::Editor;
        }
    }

    pub(crate) fn global_search_selected_row(&self) -> Option<crate::search_results::SearchRow> {
        use crate::search_results::SearchRow;
        if self.apply_global_search_collapsed_visibility() {
            if let Some(index) = self
                .global_search_selected_header
                .as_deref()
                .and_then(|path| self.global_search_results.file_header_index(path))
            {
                return Some(SearchRow::Header(index));
            }
            self.global_search_results
                .result_row(self.global_search_selected)
                .map(|_| SearchRow::Result(self.global_search_selected))
        } else {
            self.global_search_results
                .get(self.global_search_selected)
                .map(|_| SearchRow::Result(self.global_search_selected))
        }
    }

    pub(crate) fn set_selected_global_search_file_collapsed(&mut self, collapsed: bool) {
        let path = self
            .global_search_selected_header
            .as_deref()
            .filter(|path| self.global_search_results.file_header_index(path).is_some())
            .map(Path::to_path_buf)
            .or_else(|| {
                self.global_search_results
                    .get(self.global_search_selected)
                    .map(|result| result.file_path.clone())
            });
        let Some(path) = path else {
            self.global_search_selected_header = None;
            return;
        };
        if collapsed
            || self.is_global_search_file_collapsed(&path)
            || self.global_search_selected_header.is_some()
        {
            self.global_search_selected_header = Some(path.clone());
        }
        self.global_search_results.set_collapsed(&path, collapsed);
        self.reveal_global_search_selection();
    }

    fn move_global_search_header_selection(&mut self, forward: bool) -> bool {
        use crate::search_results::SearchRow;
        if self.global_search_active {
            return false;
        }
        let Some(SearchRow::Header(index)) = self.global_search_selected_row() else {
            return false;
        };
        let row = self.global_search_results.header_row(index).unwrap();
        let target = if forward {
            row.checked_add(1)
        } else {
            row.checked_sub(1)
        };
        match target.and_then(|row| self.global_search_results.row_at(row)) {
            Some(SearchRow::Header(index)) => {
                self.global_search_selected_header =
                    Some(self.global_search_results[index].file_path.clone());
            }
            Some(SearchRow::Result(index)) => {
                self.global_search_selected_header = None;
                self.global_search_selected = index;
            }
            None => {}
        }
        true
    }

    pub(crate) fn is_global_search_file_collapsed(&self, path: &Path) -> bool {
        self.global_search_results.is_collapsed(path)
    }

    fn apply_global_search_collapsed_visibility(&self) -> bool {
        self.show_explorer && self.sidebar_view == SidebarView::Search
    }

    fn is_global_search_result_visible(&self, idx: usize) -> bool {
        self.global_search_results.get(idx).is_some_and(|result| {
            !self.apply_global_search_collapsed_visibility()
                || !self.is_global_search_file_collapsed(&result.file_path)
        })
    }

    fn first_visible_global_search_result_index(&self) -> Option<usize> {
        self.global_search_results.first_visible_from(0)
    }

    fn global_search_visual_metrics(&self) -> (Option<usize>, usize) {
        use crate::search_results::SearchRow;
        let row = match self.global_search_selected_row() {
            Some(SearchRow::Header(index)) => self.global_search_results.header_row(index),
            Some(SearchRow::Result(index)) => self.global_search_results.result_row(index),
            None => None,
        };
        (row, self.global_search_results.row_count())
    }

    /// Reveal the keyboard-selected result without coupling ordinary mouse
    /// wheel scrolling to selection movement.
    pub(crate) fn reveal_global_search_selection(&mut self) {
        if !self.show_explorer || self.sidebar_view != SidebarView::Search {
            return;
        }
        let (Some(selected_row), total_rows) = self.global_search_visual_metrics() else {
            self.global_search_scroll = 0;
            return;
        };
        let visible_rows = self
            .explorer_area
            .map(|area| {
                usize::from(
                    area.bottom()
                        .saturating_sub(crate::ui_search_panel::search_results_start_y(self, area)),
                )
            })
            .unwrap_or(1)
            .max(1);
        let max_scroll = total_rows.saturating_sub(visible_rows);
        self.global_search_scroll = self.global_search_scroll.min(max_scroll);
        if selected_row < self.global_search_scroll {
            self.global_search_scroll = selected_row;
        } else if selected_row >= self.global_search_scroll.saturating_add(visible_rows) {
            self.global_search_scroll = selected_row.saturating_sub(visible_rows - 1);
        }
    }

    pub(crate) fn ensure_global_search_selection_visible(&mut self) {
        if self.global_search_results.is_empty() {
            self.global_search_selected = 0;
            self.global_search_selected_header = None;
            self.global_search_scroll = 0;
            return;
        }
        if self.global_search_selected >= self.global_search_results.len() {
            self.global_search_selected = self.global_search_results.len() - 1;
        }
        if self.global_search_selected_header.is_some() {
            if matches!(
                self.global_search_selected_row(),
                Some(crate::search_results::SearchRow::Header(_))
            ) {
                return;
            }
            self.global_search_selected_header = None;
        }
        if self.is_global_search_result_visible(self.global_search_selected) {
            return;
        }
        let next = self
            .global_search_results
            .first_visible_from(self.global_search_selected + 1)
            .or_else(|| {
                self.global_search_results
                    .last_visible_before(self.global_search_selected)
            });
        if let Some(idx) = next.or_else(|| self.first_visible_global_search_result_index()) {
            self.global_search_selected = idx;
        }
    }

    pub(crate) fn global_search_select_prev_visible(&mut self) {
        if self.move_global_search_header_selection(false) {
            return;
        }
        self.global_search_selected_header = None;
        if self.global_search_selected == 0 {
            if !self.is_global_search_result_visible(self.global_search_selected) {
                self.ensure_global_search_selection_visible();
            }
            return;
        }
        let previous = if self.apply_global_search_collapsed_visibility() {
            self.global_search_results
                .last_visible_before(self.global_search_selected)
        } else {
            self.global_search_selected
                .min(self.global_search_results.len())
                .checked_sub(1)
        };
        if let Some(idx) = previous {
            self.global_search_selected = idx;
        } else if !self.is_global_search_result_visible(self.global_search_selected) {
            self.ensure_global_search_selection_visible();
        }
    }

    pub(crate) fn global_search_select_next_visible(&mut self) {
        if self.move_global_search_header_selection(true) {
            return;
        }
        self.global_search_selected_header = None;
        let len = self.global_search_results.len();
        if len == 0 || self.global_search_selected >= len.saturating_sub(1) {
            if !self.is_global_search_result_visible(self.global_search_selected) {
                self.ensure_global_search_selection_visible();
            }
            return;
        }
        let next = if self.apply_global_search_collapsed_visibility() {
            self.global_search_results
                .first_visible_from(self.global_search_selected + 1)
        } else {
            Some(self.global_search_selected + 1)
        };
        if let Some(idx) = next {
            self.global_search_selected = idx;
        } else if !self.is_global_search_result_visible(self.global_search_selected) {
            self.ensure_global_search_selection_visible();
        }
    }

    pub(crate) fn toggle_global_search_file_collapsed(&mut self, path: &Path) {
        self.global_search_results
            .set_collapsed(path, !self.is_global_search_file_collapsed(path));
        // Keep selection valid without revealing it: toggling a header must
        // preserve the viewport even when selection is offscreen or hidden.
        self.ensure_global_search_selection_visible();
    }

    pub(crate) fn all_global_search_files_collapsed(&self) -> bool {
        self.global_search_results.all_collapsed()
    }

    pub(crate) fn global_search_all_files_toggle_label(&self) -> &'static str {
        if self.all_global_search_files_collapsed() {
            "⊞"
        } else {
            "⊟"
        }
    }

    pub(crate) fn toggle_global_search_all_files_collapsed(&mut self) {
        if self.global_search_results.is_empty() {
            return;
        }
        self.global_search_results
            .set_all_collapsed(!self.all_global_search_files_collapsed());
        self.ensure_global_search_selection_visible();
    }

    // ── Notifications ──────────────────────────────────────────────────

    pub(crate) fn notify(&mut self, msg: impl Into<String>) {
        self.notify_level(msg, NotifyLevel::Info);
    }

    pub(crate) fn notify_warn(&mut self, msg: impl Into<String>) {
        self.notify_level(msg, NotifyLevel::Warning);
    }

    pub(crate) fn notify_error(&mut self, msg: impl Into<String>) {
        self.notify_level(msg, NotifyLevel::Error);
    }

    pub(crate) fn show_save_error(&mut self, message: impl Into<String>) {
        self.save_conflict = None;
        self.modal.kind = None;
        let message = crate::remote::workspace::plain_message(message.into());
        if self.workspace_visible {
            self.notify_error(message.clone());
        } else {
            self.record_workspace_event(message.clone(), crate::app_workspaces::Level::Attention);
        }
        self.status_message = "Save failed; your edits remain open.".into();
        self.save_error = Some(message);
    }

    fn notify_level(&mut self, msg: impl Into<String>, level: NotifyLevel) {
        // Errors from any layer can carry a path; never show an internal one.
        let msg = crate::remote::workspace::plain_message(msg.into());
        self.notification_history.push((
            msg,
            level,
            self.notification_history
                .last()
                .map_or(0, |(_, _, sequence)| sequence.saturating_add(1)),
        ));
        if self.notification_history.len() > 200 {
            self.notification_history.remove(0);
        }
    }

    // ── Diff state ─────────────────────────────────────────────────────

    pub(crate) fn select_file_for_compare(&mut self, path: std::path::PathBuf) {
        self.select_for_compare(CompareSource::Path(path));
    }

    pub(crate) fn select_for_compare(&mut self, source: CompareSource) {
        if let CompareSource::Path(path) = &source
            && path.is_dir()
        {
            self.notify("Select a file to compare");
            return;
        }
        self.selected_compare = Some(source);
    }

    /// What a tab offers to Select for Compare / Compare with Selected: text
    /// editors only, saved or not. Terminals, diffs, previews, revisions,
    /// extension views and binary files have nothing to compare.
    pub(crate) fn compare_source_for_tab(&self, tab: usize) -> Option<CompareSource> {
        let tab = self
            .tabs
            .get(tab)
            .filter(|tab| tab.kind == crate::app::TabKind::File)
            .filter(|tab| tab.editor.encoding != "Binary")?;
        Some(tab.editor.file_path.clone().map_or(
            CompareSource::Buffer(tab.editor.navigation_id),
            CompareSource::Path,
        ))
    }

    fn compare_view_tab(&self, view: u64) -> Option<&crate::app::Tab> {
        let (group, index) = self.tab_location(view)?;
        if group == self.active_group {
            self.tabs.get(index)
        } else {
            self.groups.get(group)?.tabs.get(index)
        }
    }

    /// The file behind a source; an untitled buffer gains one once saved.
    fn compare_source_path<'a>(&'a self, source: &'a CompareSource) -> Option<&'a Path> {
        match source {
            CompareSource::Path(path) => Some(path),
            CompareSource::Buffer(view) => self
                .compare_view_tab(*view)
                .and_then(|tab| tab.editor.file_path.as_deref()),
        }
    }

    fn same_compare_source(&self, a: &CompareSource, b: &CompareSource) -> bool {
        if let (CompareSource::Buffer(a), CompareSource::Buffer(b)) = (a, b) {
            return a == b;
        }
        match (self.compare_source_path(a), self.compare_source_path(b)) {
            (Some(a), Some(b)) => Self::same_open_path(a, b),
            _ => false,
        }
    }

    pub(crate) fn can_compare_with_selected(&self, target: &CompareSource) -> bool {
        let Some(base) = self.selected_compare.as_ref() else {
            return false;
        };
        if let CompareSource::Buffer(view) = base
            && self.tab_location(*view).is_none()
        {
            return false;
        }
        !self.same_compare_source(base, target)
    }

    pub(crate) fn compare_file_with_selected(&mut self, target: std::path::PathBuf) {
        self.compare_with_selected(CompareSource::Path(target));
    }

    pub(crate) fn compare_with_selected(&mut self, target: CompareSource) {
        let Some(base) = self.selected_compare.clone() else {
            self.notify("No file selected for compare. Use 'Select for Compare' first.");
            return;
        };
        if let CompareSource::Buffer(view) = base
            && self.tab_location(view).is_none()
        {
            self.selected_compare = None;
            self.notify(
                "The editor selected for compare was closed. Use 'Select for Compare' again.",
            );
            return;
        }
        if self.same_compare_source(&base, &target) {
            self.notify("Select a different file to compare with the selected file");
            return;
        }
        if let CompareSource::Path(path) = &target
            && path.is_dir()
        {
            self.notify("Select a file to compare");
            return;
        }
        self.begin_compare(base, target);
    }

    pub(crate) fn refresh_compare_diff(&mut self) {
        if self.rendering_background_window {
            return;
        }
        let algorithm = self.diff_algorithm;
        let algorithm_changed = self.diff_render_cache.algorithm != algorithm;
        // Live Source Control tabs refresh both revisions together. Fixed
        // snapshot tabs only need an initial build or a change of algorithm.
        if let Some(id) = self.active_diff_tab_id()
            && (self.compare_diff_target_version.is_some() && !algorithm_changed
                || id == crate::diff_tabs::COMMIT_DIFF_ID
                || self.diff_tabs.is_source_control_diff(id))
        {
            return;
        }
        if self.diff_mode != DiffMode::Off
            && self.active_editor_matches_diff_target()
            && self.compare_has_binary_editor()
        {
            self.reject_binary_diff();
            return;
        }
        if !self.should_render_diff_for_active_editor() {
            return;
        }
        if !self.workspace_visible {
            return;
        }

        let Some(editor) = self.editor() else {
            return;
        };
        // An explicit snapshot review may already contain a large diff. A
        // different default on an empty cache does not qualify as a rebuild.
        let rebuilding_snapshot = algorithm_changed
            && self.active_diff_tab_id().is_some()
            && self.compare_diff_target_version.is_some();
        if editor.bg_loading || editor.large_file_mode && !rebuilding_snapshot {
            return;
        }

        let target_version = Some(editor.content_version);
        let base_revision = self.compare_base_revision();
        if !algorithm_changed
            && self.compare_diff_target_version == target_version
            && self.compare_diff_base_revision == Some(base_revision)
        {
            return;
        }
        if self.bg_diff_refresh_running {
            return;
        }

        let target = crate::background::DiffRefreshTarget {
            generation: self.diff_refresh_generation,
            active_group: self.active_group,
            active_tab: self.active_tab,
            file_path: editor.file_path.clone(),
            content_version: editor.content_version,
            len_bytes: editor.rope.len_bytes(),
            line_count: editor.rope.len_lines(),
            last_disk_modified: editor.last_disk_modified,
        };
        let target_rope = editor.rope.clone();

        let base_snapshot = if let Some(view) = self.compare_base_view {
            // An untitled base follows its editor while it is open and keeps
            // the last compared text once it is closed.
            self.compare_view_tab(view).map_or_else(
                || {
                    CompareBaseSnapshot::Text(
                        self.compare_base_content
                            .clone()
                            .unwrap_or_else(|| std::sync::Arc::<str>::from("")),
                    )
                },
                |tab| CompareBaseSnapshot::Rope(tab.editor.rope.clone()),
            )
        } else if let Some(base_path) = self.compare_base_path.clone() {
            let open_rope = self
                .tabs
                .iter()
                .find(|tab| {
                    tab.kind == crate::app::TabKind::File
                        && !tab.editor.bg_loading
                        && tab.editor.file_path.as_deref() == Some(base_path.as_path())
                })
                .map(|tab| tab.editor.rope.clone())
                .or_else(|| {
                    self.groups
                        .iter()
                        .enumerate()
                        .find_map(|(group_idx, group)| {
                            if group_idx == self.active_group {
                                return None;
                            }
                            group
                                .tabs
                                .iter()
                                .find(|tab| {
                                    tab.kind == crate::app::TabKind::File
                                        && !tab.editor.bg_loading
                                        && tab.editor.file_path.as_deref()
                                            == Some(base_path.as_path())
                                })
                                .map(|tab| tab.editor.rope.clone())
                        })
                });
            open_rope.map_or(
                CompareBaseSnapshot::Disk(base_path),
                CompareBaseSnapshot::Rope,
            )
        } else if let Some(rope) = self.pending_compare_base_rope.clone() {
            CompareBaseSnapshot::Rope(rope)
        } else {
            CompareBaseSnapshot::Text(
                self.compare_base_content
                    .clone()
                    .unwrap_or_else(|| std::sync::Arc::<str>::from("")),
            )
        };

        let sender = self.background.sender.clone();
        self.bg_diff_refresh_running = true;
        self.background.spawn("diff-refresh", move || {
            let mut completed_base_revision = base_revision;
            let result = (|| -> Result<crate::background::PreparedDiffRefresh, String> {
                let base_content: std::sync::Arc<str> = match base_snapshot {
                    CompareBaseSnapshot::Text(content) => content,
                    CompareBaseSnapshot::Rope(rope) => rope.to_string().into(),
                    CompareBaseSnapshot::Disk(path) => {
                        let loaded = crate::editor::load_text_file(&path).map_err(|error| {
                            format!("Cannot read compare base {}: {error}", path.display())
                        })?;
                        if loaded.encoding == "Binary" {
                            return Err(BINARY_DIFF_MESSAGE.into());
                        }
                        completed_base_revision = crate::app::DiffBaseRevision::DiskFile {
                            len: loaded.file_size,
                            modified: loaded.last_disk_modified,
                        };
                        loaded.rope.to_string().into()
                    }
                };
                Ok(crate::background::PreparedDiffRefresh::new(
                    base_content,
                    &target_rope.to_string(),
                    target.line_count,
                    algorithm,
                ))
            })();
            let _ = sender.send(crate::background::BackgroundResult::DiffRefresh {
                target,
                base_revision: completed_base_revision,
                result,
            });
        });
    }

    /// Start a file-to-file compare without reading or diffing either file on
    /// the terminal event loop. Large target files naturally wait for their
    /// existing asynchronous open to complete.
    #[cfg(test)]
    pub(crate) fn begin_path_compare(
        &mut self,
        base_path: std::path::PathBuf,
        target_path: std::path::PathBuf,
    ) {
        self.begin_compare(
            CompareSource::Path(base_path),
            CompareSource::Path(target_path),
        );
    }

    /// Compare two files or editors, saved or not. The target's editor shows
    /// the diff and both sides refresh as they are edited.
    pub(crate) fn begin_compare(&mut self, base: CompareSource, target: CompareSource) {
        let base_name = self.compare_source_name(&base, "base");
        let target_name = self.compare_source_name(&target, "target");
        let base_label = self.compare_path_label(self.compare_source_path(&base), &base_name);
        let target_label = self.compare_path_label(self.compare_source_path(&target), &target_name);
        let (target_path, target_view) = match target {
            CompareSource::Path(path) => {
                self.open_file(&path);
                (Some(path), None)
            }
            CompareSource::Buffer(view) => {
                let Some((group, index)) = self.tab_location(view) else {
                    self.notify("The editor to compare was closed");
                    return;
                };
                if group != self.active_group {
                    self.switch_group(group);
                }
                crate::vim::app_host::activate_tab(self, index);
                (None, Some(view))
            }
        };
        let (base_path, base_view) = match base {
            CompareSource::Path(path) => (Some(path), None),
            CompareSource::Buffer(view) => (None, Some(view)),
        };
        self.clear_diff_state();
        self.diff_labels = Some(crate::app::DiffLabels::new(base_label, target_label));
        self.compare_base_path = base_path;
        self.compare_base_view = base_view;
        self.compare_base_content = Some(std::sync::Arc::<str>::from(""));
        self.diff_tab_label = Some(format!("{base_name} ↔ {target_name}"));
        self.diff_target_path = target_path;
        self.diff_target_view = target_view;
        self.diff_mode = self.preferred_diff_mode;
        self.status_message = format!("Preparing diff: {base_name} ↔ {target_name}...");
        self.refresh_compare_diff();
    }

    fn compare_source_name(&self, source: &CompareSource, fallback: &str) -> String {
        match source {
            CompareSource::Path(path) => crate::remote::workspace::display_name(path)
                .unwrap_or_else(|| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(fallback)
                        .to_string()
                }),
            CompareSource::Buffer(view) => self.compare_view_tab(*view).map_or_else(
                || fallback.to_string(),
                |tab| tab.editor.display_name().into_owned(),
            ),
        }
    }

    /// Compare the active editor with another tab. Rope cloning is O(1); any
    /// flattening and diff construction happens on the worker.
    pub(crate) fn begin_tab_compare(&mut self, base_tab: usize) -> bool {
        let Some(base) = self.tabs.get(base_tab) else {
            return false;
        };
        if base.editor.encoding == "Binary"
            || self
                .editor()
                .is_some_and(|editor| editor.encoding == "Binary")
        {
            self.reject_binary_diff();
            return false;
        }
        let base = &self.tabs[base_tab];
        let base_name = base.editor.file_display_name().into_owned();
        let base_path = base.editor.file_path.clone();
        let base_rope = base.editor.rope.clone();
        let Some(target) = self.editor() else {
            return false;
        };
        let target_name = target.file_display_name().into_owned();
        let target_path = target.file_path.clone();

        self.clear_diff_state();
        self.diff_labels = Some(crate::app::DiffLabels::new(
            self.compare_path_label(base_path.as_deref(), &base_name),
            self.compare_path_label(target_path.as_deref(), &target_name),
        ));
        self.compare_base_path = base_path;
        self.pending_compare_base_rope = Some(base_rope);
        self.compare_base_content = Some(std::sync::Arc::<str>::from(""));
        self.diff_tab_label = Some(format!("{base_name} ↔ {target_name}"));
        self.diff_target_path = target_path;
        self.diff_mode = self.preferred_diff_mode;
        self.status_message = format!("Preparing diff: {base_name} ↔ {target_name}...");
        self.refresh_compare_diff();
        true
    }

    fn compare_path_label(&self, path: Option<&Path>, fallback: &str) -> String {
        path.map_or_else(
            || fallback.to_string(),
            |path| crate::app_chat_files::file_label(path, &self.explorer.root),
        )
    }

    #[cfg(test)]
    pub(crate) fn set_compare_diff_lines(&mut self, compare_diff_lines: Vec<(char, String)>) {
        let target_line_markers = crate::app_git_display::target_line_markers_from_compare_diff(
            &compare_diff_lines,
            self.editor().map_or(0, |editor| editor.rope.len_lines()),
        );
        let render_cache =
            crate::app::DiffRenderCache::with_algorithm(&compare_diff_lines, self.diff_algorithm);
        self.apply_prepared_compare_diff(compare_diff_lines, render_cache, target_line_markers);
    }

    /// Install diff data already prepared on a worker thread. This is kept
    /// separate from `set_compare_diff_lines` so large compares do not rebuild
    /// row alignment and character highlights during a UI frame.
    pub(crate) fn apply_prepared_compare_diff(
        &mut self,
        compare_diff_lines: Vec<(char, String)>,
        render_cache: crate::app::DiffRenderCache,
        target_line_markers: Vec<char>,
    ) {
        let target_version = self.editor().map(|editor| editor.content_version);
        let base_revision = self.compare_base_revision();
        if self.diff_render_cache.algorithm != render_cache.algorithm {
            self.clear_diff_selection();
        }
        self.compare_diff_lines = compare_diff_lines;
        self.diff_render_cache = std::sync::Arc::new(render_cache);
        self.compare_diff_target_version = target_version;
        self.compare_diff_base_revision = Some(base_revision);
        if let Some(editor) = self.editor_mut() {
            editor.set_git_line_status(target_line_markers);
        }
    }

    pub(crate) fn compare_base_revision(&self) -> crate::app::DiffBaseRevision {
        if let Some(view) = self.compare_base_view {
            // A closed untitled base keeps the revision it was last diffed at.
            return self.compare_view_tab(view).map_or_else(
                || {
                    self.compare_diff_base_revision
                        .unwrap_or(crate::app::DiffBaseRevision::Snapshot)
                },
                |tab| crate::app::DiffBaseRevision::OpenEditor {
                    content_version: tab.editor.content_version,
                    line_count: tab.editor.rope.len_lines(),
                    last_disk_modified: tab.editor.last_disk_modified,
                },
            );
        }
        let Some(path) = self.compare_base_path.as_deref() else {
            return crate::app::DiffBaseRevision::Snapshot;
        };

        if let Some(tab) = self.tabs.iter().find(|tab| {
            tab.kind == crate::app::TabKind::File && tab.editor.file_path.as_deref() == Some(path)
        }) {
            return crate::app::DiffBaseRevision::OpenEditor {
                content_version: tab.editor.content_version,
                line_count: tab.editor.rope.len_lines(),
                last_disk_modified: tab.editor.last_disk_modified,
            };
        }

        for (group_idx, group) in self.groups.iter().enumerate() {
            if group_idx == self.active_group {
                continue;
            }
            if let Some(tab) = group.tabs.iter().find(|tab| {
                tab.kind == crate::app::TabKind::File
                    && tab.editor.file_path.as_deref() == Some(path)
            }) {
                return crate::app::DiffBaseRevision::OpenEditor {
                    content_version: tab.editor.content_version,
                    line_count: tab.editor.rope.len_lines(),
                    last_disk_modified: tab.editor.last_disk_modified,
                };
            }
        }

        // Disk metadata is captured by the diff worker (and by watcher events),
        // never by the UI path that decides whether a refresh is needed.
        self.compare_diff_base_revision
            .unwrap_or(crate::app::DiffBaseRevision::Missing)
    }

    pub(crate) fn active_editor_matches_diff_target(&self) -> bool {
        if !self.rendering_inactive_editor && self.active_diff_tab_id() != self.diff_tabs.owner {
            return false;
        }
        let Some(target_path) = self.diff_target_path.as_ref() else {
            // An untitled target has no path: only its own editor matches.
            return self.diff_target_view.is_none_or(|view| {
                self.editor()
                    .is_some_and(|editor| editor.navigation_id == view)
            });
        };
        self.editor()
            .and_then(|e| e.file_path.as_ref())
            .is_some_and(|path| path == target_path)
    }

    pub(crate) fn should_render_diff_for_active_editor(&self) -> bool {
        self.diff_mode != DiffMode::Off
            && self.compare_base_content.is_some()
            && self.active_editor_matches_diff_target()
            && !self.compare_has_binary_editor()
    }

    fn compare_has_binary_editor(&self) -> bool {
        self.editor()
            .is_some_and(|editor| editor.encoding == "Binary")
            || self.compare_base_path.as_ref().is_some_and(|base| {
                self.tabs
                    .iter()
                    .chain(self.groups.iter().flat_map(|group| &group.tabs))
                    .any(|tab| {
                        tab.kind == crate::app::TabKind::File
                            && tab.editor.file_path.as_ref() == Some(base)
                            && tab.editor.encoding == "Binary"
                    })
            })
    }

    pub(crate) fn reject_binary_diff(&mut self) {
        self.clear_diff_state();
        self.status_message = BINARY_DIFF_MESSAGE.into();
        self.notify(BINARY_DIFF_MESSAGE);
    }

    /// Scroll editor to the first changed line in the diff.
    pub(crate) fn scroll_to_first_diff_change(&mut self) {
        // The worker-prepared render cache already records exact hunk targets,
        // avoiding another scan through a large unchanged prefix on the UI thread.
        let target_line = self
            .diff_render_cache
            .hunks
            .first()
            .map_or(0, |hunk| hunk.target_start);
        if let Some(ed) = self.editor_mut() {
            let max_line = ed.rope.len_lines().saturating_sub(1);
            let line = target_line.min(max_line);
            ed.cursor_line = line;
            ed.cursor_col = 0;
            // Center the change in viewport
            let half_viewport = 10; // approximate
            ed.scroll_offset = line.saturating_sub(half_viewport);
        }
    }

    pub(crate) fn active_diff_uses_snapshot_target(&self) -> bool {
        self.diff_mode != DiffMode::Off
            && self.active_editor_matches_diff_target()
            && self.editor().is_some_and(|editor| editor.read_only)
    }

    pub(crate) fn has_diff_layout_preference(&self) -> bool {
        self.settings_workspace.diff_side_by_side.is_some()
            || self.settings_global.diff_side_by_side.is_some()
    }

    pub(crate) fn save_diff_layout_preference(&mut self) {
        let side_by_side = match self.diff_mode {
            DiffMode::Off => return,
            DiffMode::SideBySide => true,
            DiffMode::Inline => false,
        };
        self.preferred_diff_mode = self.diff_mode;
        // A layout choice follows the user unless the workspace explicitly
        // overrides it. The currently selected Settings page is unrelated.
        let scope = if self.settings_workspace.diff_side_by_side.is_some() {
            crate::settings::SettingsScope::Workspace
        } else {
            crate::settings::SettingsScope::Global
        };
        if let Err(error) =
            self.patch_settings_scope(scope, "diffEditor.renderSideBySide", |settings| {
                settings.diff_side_by_side = Some(side_by_side);
            })
        {
            self.notify_error(format!("Could not save diff layout: {error}"));
        }
    }

    pub(crate) fn clear_diff_state(&mut self) {
        self.clear_diff_selection();
        self.diff_scope_source
            .forget_original_view(&mut self.animations);
        self.diff_scope_source = Default::default();
        let diff_target_path = self.diff_target_path.clone();
        self.git_compare_generation = self.git_compare_generation.wrapping_add(1);
        self.diff_refresh_generation = self.diff_refresh_generation.wrapping_add(1);
        self.pending_git_compare_path = None;
        self.bg_git_compare_running = false;
        self.bg_diff_refresh_running = false;
        self.diff_mode = DiffMode::Off;
        self.diff_layout_toggle_area = None;
        self.diff_tab_label = None;
        self.diff_labels = None;
        self.diff_target_path = None;
        let diff_target_view = self.diff_target_view.take();
        self.compare_base_path = None;
        self.compare_base_view = None;
        self.compare_base_content = None;
        self.pending_compare_base_rope = None;
        self.compare_diff_lines.clear();
        self.diff_render_cache = std::sync::Arc::new(crate::app::DiffRenderCache::default());
        self.compare_diff_target_version = None;
        self.compare_diff_base_revision = None;
        self.diff_split_area = None;
        self.diff_divider_area = None;
        self.diff_left_code_area = None;
        self.diff_left_h_scrollbar_area = None;
        self.diff_left_horizontal_scroll = 0;
        self.diff_inline_scroll = crate::inline_diff::InlineDiffScroll::default();
        self.resizing_diff_split = false;
        self.dragging_diff_left_h_scrollbar = false;
        if diff_target_path.is_none() && diff_target_view.is_none() {
            return;
        }
        let is_target = |editor: &crate::editor::Editor| {
            diff_target_path
                .as_deref()
                .is_some_and(|path| editor.file_path.as_deref() == Some(path))
                || diff_target_view == Some(editor.navigation_id)
        };
        for tab in self.tabs.iter_mut().chain(
            self.groups
                .iter_mut()
                .flat_map(|group| group.tabs.iter_mut()),
        ) {
            if is_target(&tab.editor) {
                tab.editor.clear_git_line_status();
            }
        }
    }

    // ── Theme ──────────────────────────────────────────────────────────

    /// Discover the remaining theme catalog after the first workbench frame.
    pub(crate) fn request_external_themes_async(&mut self) {
        if self.bg_external_theme_scan_running {
            return;
        }
        self.bg_external_theme_scan_running = true;
        let sender = self.background.sender.clone();
        let pool = self.background.maintenance_sender();
        let activity = self.background.activity.start("Loading themes", None);
        if pool
            .send(Box::new(move || {
                let _activity = activity.running();
                let mut themes = crate::app_theme::load_builtin_themes();
                crate::app_theme::merge_themes(
                    &mut themes,
                    crate::app_theme::load_external_themes(),
                );
                let _ = sender.send(crate::background::BackgroundResult::ExternalThemesLoaded(
                    themes,
                ));
            }))
            .is_err()
        {
            self.bg_external_theme_scan_running = false;
        }
    }

    /// Layer discovered themes over embedded defaults and re-apply a theme
    /// requested by settings once it becomes available.
    pub(crate) fn install_external_themes(
        &mut self,
        themes: Vec<crate::app_theme::ThemeFile>,
    ) -> bool {
        self.bg_external_theme_scan_running = false;
        let previous_theme = self.theme_key.clone();
        let themes = self.filter_removed_themes(themes);
        let mut placeholder_changed = previous_theme != self.theme_key;
        if let Some(key) = self.startup_theme_placeholder.take()
            && !themes.iter().any(|theme| theme.config_key == key)
            && let Some(placeholder) = self
                .loaded_themes
                .iter_mut()
                .find(|theme| theme.config_key == key)
        {
            // Keep an unavailable user's theme choice intact on disk. The
            // fallback stays usable and no loading label remains indefinitely.
            placeholder.name = format!("Unavailable theme: {key}");
            if self.theme_key == key {
                self.theme_name = placeholder.name.clone();
            }
            placeholder_changed = true;
        }
        // An unchanged startup theme must not invalidate syntax caches or
        // manufacture another frame when the background catalog arrives.
        let themes: Vec<_> = themes
            .into_iter()
            .filter(|incoming| !self.loaded_themes.iter().any(|loaded| loaded == incoming))
            .collect();
        if themes.is_empty() {
            if placeholder_changed {
                self.refresh_palette_commands();
            }
            return placeholder_changed;
        }

        let requested_key = self
            .settings_effective
            .theme
            .clone()
            .unwrap_or_else(|| self.committed_theme_key().to_string());
        let requested_arrived = themes.iter().any(|theme| theme.config_key == requested_key);
        let palette_was_active = self.palette.active;
        let previous_generation = self.highlighter.registry_generation();
        for theme in &themes {
            if let Some(syntax_theme) = &theme.textmate_theme {
                self.highlighter
                    .register_theme(&theme.syntax_theme, syntax_theme.clone());
            }
        }
        crate::app_theme::merge_themes(&mut self.loaded_themes, themes);
        self.refresh_palette_commands();

        let theme_changed = requested_arrived && self.set_theme_by_key(&requested_key);
        self.preview_palette_theme();
        self.restart_highlights_after_theme_registration(previous_generation);
        // Merely enriching a hidden command palette must not manufacture a
        // terminal frame after startup.
        theme_changed || palette_was_active || placeholder_changed
    }

    /// Validate installed grammar sources and parse optional user/workspace
    /// overlays after the startup screen, on workspace changes, or on demand.
    /// Coalesce requests so an edit during a build gets one fresh follow-up.
    pub(crate) fn request_syntax_assets_async(&mut self) {
        if self.bg_syntax_asset_refresh_running {
            self.bg_syntax_asset_refresh_pending = true;
            return;
        }
        let candidates = vec![
            crate::portable::data_dir().join("syntaxes"),
            crate::portable::workspace_dir(&self.explorer.root).join("syntaxes"),
        ];
        let mut refresh = self.highlighter.syntax_asset_refresh(candidates);
        self.bg_syntax_asset_refresh_running = true;
        let sender = self.background.sender.clone();
        let root = self.explorer.root.clone();
        let pool = self.background.maintenance_sender();
        let activity = self.background.activity.start("Loading syntaxes", None);
        if pool
            .send(Box::new(move || {
                let _activity = activity.running();
                refresh.add_customized_grammars(crate::highlight::customized_grammars());
                let result = refresh.run_with_cached(|loaded| {
                    let _ = sender.send(
                        crate::background::BackgroundResult::StartupSyntaxCacheLoaded {
                            root: root.clone(),
                            loaded,
                        },
                    );
                });
                let _ = sender
                    .send(crate::background::BackgroundResult::SyntaxAssetsLoaded { root, result });
            }))
            .is_err()
        {
            self.bg_syntax_asset_refresh_running = false;
            self.syntax_reload_requested = false;
            self.notify_error("Could not start loading syntaxes");
        }
    }

    pub(crate) fn reload_syntaxes(&mut self) {
        self.syntax_reload_requested = true;
        self.request_syntax_assets_async();
    }

    /// Atomically publish a refreshed syntax registry. Highlight work already
    /// running against the previous immutable registry is rejected by its
    /// generation, while the currently painted cells remain stable until a
    /// fresh viewport batch is ready.
    pub(crate) fn install_syntax_assets(
        &mut self,
        root: std::path::PathBuf,
        result: Result<Option<crate::highlight::LoadedSyntaxAssets>, String>,
    ) -> bool {
        let was_running = self.bg_syntax_asset_refresh_running;
        self.bg_syntax_asset_refresh_running = false;
        if self.bg_syntax_asset_refresh_pending || root != self.explorer.root {
            self.bg_syntax_asset_refresh_pending = false;
            self.request_syntax_assets_async();
            return false;
        }
        self.syntax_reload_requested = false;
        let loaded = match result {
            Ok(Some(loaded)) => loaded,
            Ok(None) => {
                return was_running;
            }
            Err(error) => {
                log_warn!("failed to refresh syntax assets: {error}");
                self.notify_error(format!("Could not load syntaxes: {error}"));
                return true;
            }
        };
        if let Some(error) = loaded.cache_write_error.as_deref() {
            log_warn!("{error}");
            self.notify_warn(format!("Syntaxes loaded for this session, but {error}"));
        }
        if let Some(warning) = loaded.warning.as_deref() {
            self.notify_warn(warning);
        }
        self.apply_loaded_syntax_assets(loaded);
        // Redraw to remove the loading indicator and update language lists.
        true
    }

    pub(crate) fn apply_loaded_syntax_assets(
        &mut self,
        loaded: crate::highlight::LoadedSyntaxAssets,
    ) {
        self.highlighter.install_syntax_assets(loaded);
        self.refresh_scope_bubble_profiles();
        self.invalidate_visible_highlights();
        self.refresh_palette_commands();
        self.refresh_visible_highlights_async();
    }

    pub(crate) fn refresh_scope_bubble_profiles(&mut self) {
        let rules = self
            .animation_settings
            .scope_languages
            .with_automatic(self.highlighter.scope_bubble_automatic());
        self.animation_settings.scope_languages = rules.clone();
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
        {
            if tab.editor.scope_bubble_rules != rules {
                tab.editor.scope_bubble_rules = rules.clone();
            }
        }
    }

    /// Replacing even an unselected theme rejects jobs from the old registry
    /// and drops that theme's cached colors. Their viewport keys must not
    /// leave restored files or diff views waiting for a tab switch or scroll
    /// to schedule a replacement.
    pub(crate) fn restart_highlights_after_theme_registration(&mut self, previous_generation: u64) {
        let generation = self.highlighter.registry_generation();
        if generation != previous_generation && self.applied_theme_generation != Some(generation) {
            self.applied_theme_generation = Some(generation);
            self.invalidate_visible_highlights();
            self.refresh_visible_highlights_async();
        }
    }

    /// Set the active theme by config_key. Returns true if the theme was found and applied.
    pub(crate) fn set_theme_by_key(&mut self, key: &str) -> bool {
        if let Some(tf) = self.loaded_themes.iter().find(|t| t.config_key == key) {
            let mut highlights_changed = self.syntax_theme != tf.syntax_theme;
            self.theme_key = tf.config_key.clone();
            self.theme_name = tf.name.clone();
            self.syntax_theme = tf.syntax_theme.clone();
            let selected = crate::vscode_theme::customized_theme(
                tf,
                &self.settings_effective.workbench_color_customizations,
            );
            self.colors = selected.to_theme_colors();
            if let Some(syntax) = selected.textmate_theme.clone() {
                highlights_changed |= self
                    .highlighter
                    .register_theme(&selected.syntax_theme, syntax);
            }
            self.semantic_theme_colors = selected.semantic_colors.clone();
            // Every window paints from these colors. A preview in one window
            // must repaint the others even when no document changed.
            self.tab_window_redraw_pending |= self.has_detached_windows();
            // Chat display preferences also save settings. Keep editor colors
            // and in-flight work intact unless the effective syntax changed.
            // Include registrations made by background theme installation.
            let generation = self.highlighter.registry_generation();
            if highlights_changed || self.applied_theme_generation != Some(generation) {
                self.applied_theme_generation = Some(generation);
                self.invalidate_visible_highlights();
                self.refresh_visible_highlights_async();
            }
            true
        } else {
            false
        }
    }

    /// Cycle to the next theme in the loaded theme list
    pub(crate) fn next_theme(&mut self) {
        if self.loaded_themes.is_empty() {
            return;
        }
        let idx = self
            .loaded_themes
            .iter()
            .position(|t| t.config_key == self.theme_key)
            .unwrap_or(0);
        let next_idx = (idx + 1) % self.loaded_themes.len();
        let key = self.loaded_themes[next_idx].config_key.clone();
        self.set_theme_by_key(&key);
    }

    // ── Navigation & edit history ──────────────────────────────────────

    pub(crate) fn record_edit_position(&mut self) {
        if let Some(ed) = self.editor() {
            self.last_edit_position = Some((ed.navigation_id, ed.cursor_line, ed.cursor_col));
            self.last_edit_time = std::time::Instant::now();
        }
    }

    pub(crate) fn push_clipboard_history(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        // Remove duplicate if exists
        self.clipboard_history.retain(|s| s != text);
        self.clipboard_history.push_back(text.to_string());
        // Keep max 20 entries
        if self.clipboard_history.len() > 20 {
            self.clipboard_history.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn every_shortcut_command_has_one_explicit_group() {
        let mut commands: std::collections::BTreeSet<_> = crate::app::default_keybindings()
            .iter()
            .map(|binding| binding.id)
            .collect();
        for &(name, ids) in SHORTCUT_GROUPS {
            for &id in ids {
                assert!(
                    commands.remove(id),
                    "duplicate or unknown command {id} in {name}"
                );
            }
        }
        assert!(commands.is_empty(), "uncategorized commands: {commands:?}");
    }

    #[test]
    fn shortcut_settings_group_all_bindings_by_command_and_keep_their_indices() {
        let mut app = App::test_new();
        app.rebuild_keybinding_settings_cache();
        let mut groups = vec![None; app.keybindings.len()];
        let mut group = None;
        for (label, value, id) in &app.keybinding_settings_cache {
            if let Some(name) = id.strip_prefix("heading_kb_") {
                group = Some(name);
                continue;
            }
            let index = crate::ui_settings_shortcuts::binding_index(id).unwrap();
            let binding = &app.keybindings[index];
            assert_eq!(label, &format!("Shortcut: {}", binding.label));
            assert_eq!(value, &binding.display());
            assert!(groups[index].is_none(), "duplicate row {id}");
            groups[index] = group;
        }
        for (index, binding) in app.keybindings.iter().enumerate() {
            let group = groups[index].expect("missing shortcut or group");
            let expected = match binding.id {
                "new_terminal" | "toggle_terminal" => "terminal",
                "toggle_explorer" | "show_explorer" | "workspace_next" => "file_explorer",
                "fold" | "unfold" | "fold_level_9" => "folding",
                "close_tab" | "move_tab_left" | "goto_tab_1" => "tabs",
                "select_line" | "add_cursor_above" => "selection",
                "go_to_implementation" | "next_diagnostic" => "navigation",
                "format_document" | "code_action" => "code_assistance",
                "toggle_review_mode" => "source_control",
                "macro_start" => "macros",
                "show_shortcuts" | "settings" => "general",
                _ => continue,
            };
            assert_eq!(group, expected, "{}", binding.id);
        }
    }

    fn sample_global_search_result(id: usize) -> crate::app::GlobalSearchResult {
        crate::app::GlobalSearchResult {
            file_path: PathBuf::from(format!("file-{id}.txt")),
            line_num: id + 1,
            line_text: format!("match {id}").into(),
            col_start: 0,
            col_end: 5,
            context_before: None,
            context_after: None,
        }
    }

    // ── clear_drag_states ────────────────────────────────────────────

    #[test]
    fn clear_drag_states_resets_all_drag_fields() {
        let mut app = App::test_new();
        app.search_bar_layout.resizing = true;
        app.commit_input.scrollbar_drag = Some((2, 4));
        app.dragging_tab = Some(3);
        app.dragging_tab_source_group = Some(1);
        app.dragging_terminal_tab = Some(2);
        app.dragging_explorer_path = Some(PathBuf::from("foo"));
        app.explorer_drop_target_idx = Some(2);
        app.dragging_text = true;
        app.dragging_text_start = Some((1, 2));
        app.editor_selection_drag = Some(42);
        app.alt_cursor_mouse_down_active = true;
        app.resizing_explorer = true;
        app.explorer_scrollbar_drag = Some((crate::ui_chrome::ExplorerSection::Files, 2, 4));
        app.explorer_context_scrollbar_drag = Some((2, 4));
        app.resizing_panel = true;
        app.resizing_sc_graph = true;
        app.resizing_split = true;
        app.settings_scrollbar_drag = Some(crate::settings_layout::Drag { row: 0, offset: 0 });
        app.dragging_v_scrollbar = true;
        app.dragging_h_scrollbar = true;
        app.dragging_minimap = true;
        app.terminal_dock_drop_target = Some(crate::app::TerminalDock::Right);

        app.clear_drag_states();

        assert!(!app.search_bar_layout.resizing);
        assert!(app.commit_input.scrollbar_drag.is_none());
        assert_eq!(app.dragging_tab, None);
        assert_eq!(app.dragging_tab_source_group, None);
        assert_eq!(app.dragging_terminal_tab, None);
        assert_eq!(app.dragging_explorer_path, None);
        assert_eq!(app.explorer_drop_target_idx, None);
        assert!(!app.dragging_text);
        assert_eq!(app.dragging_text_start, None);
        assert_eq!(app.editor_selection_drag, None);
        assert!(!app.alt_cursor_mouse_down_active);
        assert!(app.tab_drop_zone.is_none());
        assert_eq!(app.tab_drop_target_group, None);
        assert_eq!(app.terminal_dock_drop_target, None);
        assert!(!app.resizing_explorer);
        assert!(app.explorer_scrollbar_drag.is_none());
        assert!(app.explorer_context_scrollbar_drag.is_none());
        assert!(!app.resizing_panel);
        assert!(!app.resizing_sc_graph);
        assert!(!app.resizing_split);
        assert!(app.settings_scrollbar_drag.is_none());
        assert_eq!(app.dragging_divider, None);
        assert!(!app.dragging_v_scrollbar);
        assert!(!app.dragging_h_scrollbar);
        assert!(!app.dragging_minimap);
    }

    // ── reset_hover_states ───────────────────────────────────────────

    #[test]
    fn reset_hover_states_clears_all_hover_fields() {
        let mut app = App::test_new();
        app.hovered_tab = Some(2);
        app.hovered_tab_close_btn = true;
        app.hovered_tab_scroll_left = true;
        app.hovered_tab_scroll_right = true;
        app.tab_tooltip_tab = Some(2);
        app.tab_tooltip_hover_start = Some(std::time::Instant::now());
        app.tab_tooltip_shown = true;
        app.hovered_activity = Some(1);
        app.hovered_menu = Some(0);
        app.hovered_status_item = Some(3);
        app.hovered_explorer = Some(5);
        app.hovered_close_button = true;
        app.hovered_panel_close = true;
        app.hovered_panel_tab = Some(1);
        app.hovered_terminal_plus = true;
        app.hovered_terminal_tab = Some(0);
        app.hovered_terminal_close = Some(1);
        app.hovered_new_tab_button = true;
        app.hovered_scrollbar = true;
        app.hovered_minimap = true;
        app.hovered_h_scrollbar = true;
        app.hovered_search_toggle = Some(2);
        app.hovered_gutter_line = Some(10);
        app.hovered_editor_pos = Some((1, 2));

        app.reset_hover_states();

        assert_eq!(app.hovered_tab, None);
        assert!(!app.hovered_tab_close_btn);
        assert!(!app.hovered_tab_scroll_left);
        assert!(!app.hovered_tab_scroll_right);
        assert!(app.tab_tooltip_tab.is_none());
        assert!(app.tab_tooltip_hover_start.is_none());
        assert!(!app.tab_tooltip_shown);
        assert_eq!(app.hovered_activity, None);
        assert_eq!(app.hovered_menu, None);
        assert_eq!(app.hovered_status_item, None);
        assert_eq!(app.hovered_explorer, None);
        assert!(!app.hovered_close_button);
        assert!(!app.hovered_panel_close);
        assert_eq!(app.hovered_panel_tab, None);
        assert!(!app.hovered_terminal_plus);
        assert_eq!(app.hovered_terminal_tab, None);
        assert_eq!(app.hovered_terminal_close, None);
        assert!(!app.hovered_new_tab_button);
        assert!(!app.hovered_scrollbar);
        assert!(!app.hovered_minimap);
        assert!(!app.hovered_h_scrollbar);
        assert_eq!(app.hovered_search_toggle, None);
        assert_eq!(app.hovered_gutter_line, None);
        assert_eq!(app.hovered_editor_pos, None);
    }

    // ── open_palette ─────────────────────────────────────────────────

    #[test]
    fn open_palette_activates_and_clears_query() {
        let mut app = App::test_new();
        assert!(!app.palette.active);

        app.open_palette();

        assert!(app.palette.active);
        assert!(app.palette.query.is_empty());
        assert_eq!(app.palette.cursor, 0);
        assert_eq!(app.palette.selected, 0);
        assert_eq!(app.palette.scroll_offset, 0);
    }

    #[test]
    fn open_palette_toggles_off_when_already_active() {
        let mut app = App::test_new();
        app.open_palette();
        assert!(app.palette.active);

        app.open_palette();
        assert!(!app.palette.active);
    }

    #[test]
    fn open_palette_populates_filtered_commands() {
        let mut app = App::test_new();
        app.open_palette();
        // After opening, filtered list should not be empty (commands are loaded)
        assert!(!app.palette.filtered.is_empty());
    }

    // ── update_palette_filter ────────────────────────────────────────

    #[test]
    fn update_palette_filter_empty_query_shows_available_commands() {
        let mut app = App::test_new();
        app.open_palette();
        app.palette.query.clear();
        app.update_palette_filter();
        assert_eq!(app.palette.filtered.len(), app.palette.commands.len());
        assert!(
            app.palette
                .filtered
                .iter()
                .any(|&index| app.palette.commands[index].id == "workspace_close")
        );
    }

    #[test]
    fn update_palette_filter_with_query_narrows_results() {
        let mut app = App::test_new();
        app.open_palette();
        let all_count = app.palette.filtered.len();
        app.palette.query = "theme".to_string();
        app.update_palette_filter();
        assert!(app.palette.filtered.len() < all_count);
        assert!(!app.palette.filtered.is_empty());
    }

    #[test]
    fn update_palette_filter_nonsense_query_yields_empty() {
        let mut app = App::test_new();
        app.open_palette();
        app.palette.query = "zzzxqwvnonsense999".to_string();
        app.update_palette_filter();
        assert!(app.palette.filtered.is_empty());
    }

    // ── toggle_explorer ──────────────────────────────────────────────

    #[test]
    fn toggle_explorer_flips_show_explorer() {
        let mut app = App::test_new();
        let original = app.show_explorer;
        app.toggle_explorer();
        assert_eq!(app.show_explorer, !original);
        app.toggle_explorer();
        assert_eq!(app.show_explorer, original);
    }

    #[test]
    fn toggle_explorer_resets_active_pane_when_hiding() {
        let mut app = App::test_new();
        app.show_explorer = true;
        app.active_pane = ActivePane::Explorer;
        app.toggle_explorer();
        assert!(!app.show_explorer);
        assert_eq!(app.active_pane, ActivePane::Editor);
    }

    // ── palette_recent_key_for_index ─────────────────────────────────

    #[test]
    fn palette_recent_key_returns_command_id() {
        let mut app = App::test_new();
        app.open_palette();
        if !app.palette.commands.is_empty() {
            let key = app.palette_recent_key_for_index(0);
            assert_eq!(key, app.palette.commands[0].id);
        }
    }

    // ── push_clipboard_history ───────────────────────────────────────

    #[test]
    fn push_clipboard_history_adds_entry() {
        let mut app = App::test_new();
        app.push_clipboard_history("hello");
        assert_eq!(app.clipboard_history.len(), 1);
        assert_eq!(app.clipboard_history[0], "hello");
    }

    #[test]
    fn push_clipboard_history_ignores_empty_string() {
        let mut app = App::test_new();
        app.push_clipboard_history("");
        assert!(app.clipboard_history.is_empty());
    }

    #[test]
    fn push_clipboard_history_deduplicates() {
        let mut app = App::test_new();
        app.push_clipboard_history("dup");
        app.push_clipboard_history("other");
        app.push_clipboard_history("dup");
        assert_eq!(app.clipboard_history.len(), 2);
        // "dup" should be at the back (most recent)
        assert_eq!(app.clipboard_history.back().unwrap(), "dup");
        assert_eq!(app.clipboard_history.front().unwrap(), "other");
    }

    #[test]
    fn push_clipboard_history_caps_at_20() {
        let mut app = App::test_new();
        for i in 0..25 {
            app.push_clipboard_history(&format!("item-{i}"));
        }
        assert_eq!(app.clipboard_history.len(), 20);
        // Oldest entries should have been evicted
        assert_eq!(app.clipboard_history.front().unwrap(), "item-5");
        assert_eq!(app.clipboard_history.back().unwrap(), "item-24");
    }

    // ── record_edit_position ─────────────────────────────────────────

    #[test]
    fn record_edit_position_stores_cursor() {
        let mut app = App::test_new();
        if app.editor().is_some() {
            app.record_edit_position();
            assert!(app.last_edit_position.is_some());
            let (view, _line, _col) = app.last_edit_position.unwrap();
            assert_eq!(view, app.editor().unwrap().navigation_id);
        }
    }

    // ── global search collapse ───────────────────────────────────────

    #[test]
    fn search_navigation_clamps_selection_after_results_are_replaced_or_cleared() {
        for sidebar in [false, true] {
            let mut app = App::test_new();
            app.show_explorer = sidebar;
            app.sidebar_view = SidebarView::Search;
            app.global_search_results = (0..3).map(sample_global_search_result).collect();
            app.global_search_selected = usize::MAX;
            app.global_search_select_prev_visible();
            assert_eq!(app.global_search_selected, 2);
            app.global_search_selected = usize::MAX;
            app.global_search_select_next_visible();
            assert_eq!(app.global_search_selected, 2);
            app.global_search_results.clear();
            app.global_search_select_prev_visible();
            assert_eq!(app.global_search_selected, 0);
        }
    }

    #[test]
    fn all_global_search_files_collapsed_false_when_empty() {
        let app = App::test_new();
        // No results → not "all collapsed"
        assert!(!app.all_global_search_files_collapsed());
    }

    #[test]
    fn toggle_global_search_all_files_collapsed_collapses_all() {
        let mut app = App::test_new();
        app.global_search_results = vec![
            sample_global_search_result(0),
            sample_global_search_result(1),
        ]
        .into();
        app.show_explorer = true;
        app.sidebar_view = SidebarView::Search;

        assert!(!app.all_global_search_files_collapsed());
        app.toggle_global_search_all_files_collapsed();
        assert!(app.all_global_search_files_collapsed());
    }

    #[test]
    fn toggle_global_search_all_files_collapsed_expands_when_all_collapsed() {
        let mut app = App::test_new();
        app.global_search_results = vec![
            sample_global_search_result(0),
            sample_global_search_result(1),
        ]
        .into();
        // Collapse all first
        app.global_search_results.set_all_collapsed(true);
        assert!(app.all_global_search_files_collapsed());
        app.toggle_global_search_all_files_collapsed();
        assert!(!app.all_global_search_files_collapsed());
    }

    #[test]
    fn global_search_all_files_toggle_label_shows_correct_symbol() {
        let mut app = App::test_new();
        app.global_search_results = vec![sample_global_search_result(0)].into();
        assert_eq!(app.global_search_all_files_toggle_label(), "⊟");
        app.global_search_results
            .set_collapsed(Path::new("file-0.txt"), true);
        assert_eq!(app.global_search_all_files_toggle_label(), "⊞");
    }

    #[test]
    fn toggle_global_search_file_collapsed_toggles_single_file() {
        let mut app = App::test_new();
        let path = PathBuf::from("test.rs");
        assert!(!app.is_global_search_file_collapsed(&path));
        app.toggle_global_search_file_collapsed(&path);
        assert!(app.is_global_search_file_collapsed(&path));
        app.toggle_global_search_file_collapsed(&path);
        assert!(!app.is_global_search_file_collapsed(&path));
    }

    // ── set_theme_by_key / next_theme ────────────────────────────────

    #[test]
    fn startup_theme_arrival_uses_workspace_choice_and_overrides() {
        let portable_base = tempfile::tempdir().unwrap();
        let extension = portable_base
            .path()
            .join(".vtcode/theme-extensions/publisher.theme");
        std::fs::create_dir_all(&extension).unwrap();
        std::fs::write(
            extension.join("package.json"),
            serde_json::json!({
                "publisher":"publisher", "name":"theme", "contributes":{"themes":[
                    {"label":"Startup Light","uiTheme":"vs","path":"light.json"},
                    {"label":"Other variant","path":"missing.json"}
                ]}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            extension.join("light.json"),
            r##"{"colors":{"editor.background":"#ffffff","editor.foreground":"#010203"}}"##,
        )
        .unwrap();
        let mut app = App::test_new();
        app.settings_global.theme = Some("dark".into());
        app.settings_workspace.theme = Some("vscode-publisher-theme-startup-light".into());
        app.settings_workspace
            .workbench_color_customizations
            .insert("editor.background".into(), serde_json::json!("#efeee0"));
        app.apply_effective_settings();
        let theme = crate::app_theme_loader::load_installed_theme(
            portable_base.path(),
            "vscode-publisher-theme-startup-light",
        )
        .unwrap();
        app.install_external_themes(vec![theme]);
        assert_eq!(app.theme_key, "vscode-publisher-theme-startup-light");
        let background = ratatui::style::Color::Rgb(239, 238, 224);
        assert_eq!(app.colors.bg_editor, background);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui_welcome::draw_startup_screen(frame, frame.area(), &app.colors))
            .unwrap();
        assert_eq!(
            terminal.backend().buffer().cell((0, 0)).unwrap().bg,
            background
        );

        // The catalog arrives later with the original (un-customized) theme.
        // It must neither replace the applied overrides nor reset highlighting.
        let loaded = app
            .loaded_themes
            .iter()
            .find(|t| t.config_key == app.theme_key)
            .unwrap()
            .clone();
        let (_, before) = app.highlighter.shared_sets();
        assert!(!app.install_external_themes(vec![loaded]));
        let (_, after) = app.highlighter.shared_sets();
        assert!(std::sync::Arc::ptr_eq(&before, &after));
        assert_eq!(app.colors.bg_editor, background);
    }

    #[test]
    fn missing_startup_theme_keeps_a_stable_builtin_fallback() {
        let portable_base = tempfile::tempdir().unwrap();
        let root = portable_base.path().join(".vtcode/theme-extensions");
        let extension = root.join("publisher.theme");
        std::fs::create_dir_all(&extension).unwrap();
        std::fs::write(
            extension.join("package.json"),
            serde_json::json!({
                "publisher":"publisher", "name":"theme", "contributes":{"themes":[
                    {"label":"Removed","path":"removed.json"},
                    {"label":"Remaining","path":"remaining.json"}
                ]}
            })
            .to_string(),
        )
        .unwrap();
        let content = r##"{"colors":{"editor.background":"#ffffff"}}"##;
        std::fs::write(extension.join("removed.json"), content).unwrap();
        std::fs::write(extension.join("remaining.json"), content).unwrap();
        std::fs::remove_file(extension.join("removed.json")).unwrap();
        let mut app = App::test_new();
        app.settings_workspace.theme = Some("vscode-publisher-theme-removed".into());
        app.apply_effective_settings();
        assert!(
            crate::app_theme_loader::load_installed_theme(
                portable_base.path(),
                "vscode-publisher-theme-removed"
            )
            .is_none()
        );
        assert_eq!(app.theme_key, "dark");
        assert!(!app.install_external_themes(Vec::new()));
        assert!(!app.install_external_themes(crate::vscode_theme::load_extension_themes(&root)));
        assert_eq!(app.theme_key, "dark");
        assert!(
            app.loaded_themes
                .iter()
                .any(|theme| theme.config_key == "vscode-publisher-theme-remaining")
        );
        assert!(
            !app.loaded_themes
                .iter()
                .any(|theme| theme.config_key == "vscode-publisher-theme-removed")
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
    }

    #[test]
    fn theme_customizations_override_only_the_selected_surface() {
        let mut app = App::test_new();
        let mut settings = app.settings_effective.clone();
        settings
            .workbench_color_customizations
            .insert("tab.activeForeground".into(), serde_json::json!("#123456"));
        settings.workbench_color_customizations.insert(
            "[Dark+]".into(),
            serde_json::json!({"editorLineNumber.foreground":"#654321"}),
        );
        app.apply_settings(&settings);
        assert_eq!(
            app.colors.ui.fg_tab_active,
            ratatui::style::Color::Rgb(18, 52, 86)
        );
        assert_eq!(
            app.colors.ui.fg_line_number,
            ratatui::style::Color::Rgb(101, 67, 33)
        );
        assert!(app.set_theme_by_key("light"));
        assert_eq!(
            app.colors.ui.fg_tab_active,
            ratatui::style::Color::Rgb(18, 52, 86)
        );
        assert_ne!(
            app.colors.ui.fg_line_number,
            ratatui::style::Color::Rgb(101, 67, 33)
        );
    }

    #[test]
    fn set_theme_by_key_returns_false_for_unknown_key() {
        let mut app = App::test_new();
        let result = app.set_theme_by_key("nonexistent_theme_key");
        assert!(!result);
    }

    #[test]
    fn set_theme_by_key_applies_known_theme() {
        let mut app = App::test_new();
        if let Some(tf) = app.loaded_themes.first() {
            let key = tf.config_key.clone();
            let name = tf.name.clone();
            let result = app.set_theme_by_key(&key);
            assert!(result);
            assert_eq!(app.theme_key, key);
            assert_eq!(app.theme_name, name);
        }
    }

    #[test]
    fn next_theme_cycles_through_themes() {
        let mut app = App::test_new();
        if app.loaded_themes.len() >= 2 {
            let first_key = app.loaded_themes[0].config_key.clone();
            let second_key = app.loaded_themes[1].config_key.clone();
            app.set_theme_by_key(&first_key);
            app.next_theme();
            assert_eq!(app.theme_key, second_key);
        }
    }

    #[test]
    fn next_theme_wraps_around() {
        let mut app = App::test_new();
        if !app.loaded_themes.is_empty() {
            let last_key = app.loaded_themes.last().unwrap().config_key.clone();
            let first_key = app.loaded_themes[0].config_key.clone();
            app.set_theme_by_key(&last_key);
            app.next_theme();
            assert_eq!(app.theme_key, first_key);
        }
    }

    // ── should_render_diff_for_active_editor ─────────────────────────

    #[test]
    fn should_render_diff_false_when_diff_mode_off() {
        let app = App::test_new();
        assert!(!app.should_render_diff_for_active_editor());
    }

    #[test]
    fn should_render_diff_false_when_no_base_content() {
        let mut app = App::test_new();
        app.diff_mode = DiffMode::SideBySide;
        app.compare_base_content = None;
        assert!(!app.should_render_diff_for_active_editor());
    }

    #[test]
    fn should_render_diff_true_when_conditions_met() {
        let mut app = App::test_new();
        app.diff_mode = DiffMode::SideBySide;
        app.compare_base_content = Some("base".to_string().into());
        app.diff_target_path = None; // None means "any editor matches"
        assert!(app.should_render_diff_for_active_editor());
    }

    #[test]
    fn binary_files_do_not_enter_path_or_tab_diff_views() {
        for binary_base in [false, true] {
            for already_open in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let base = root.path().join("base.dat");
                let target = root.path().join("target.dat");
                let base_content: &[u8] = if binary_base {
                    b"base\0data"
                } else {
                    b"base text\n"
                };
                let target_content: &[u8] = if binary_base {
                    b"target text\n"
                } else {
                    b"target\0data"
                };
                std::fs::write(&base, base_content).unwrap();
                std::fs::write(&target, target_content).unwrap();
                let mut app = App::new(root.path().to_path_buf());
                if already_open {
                    app.open_file(&base);
                    app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                        app.editor().is_some_and(|editor| !editor.bg_loading)
                    });
                    app.open_file(&target);
                    app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                        app.editor().is_some_and(|editor| !editor.bg_loading)
                    });
                    assert!(!app.begin_tab_compare(0));
                    assert!(app.diff_mode == DiffMode::Off);
                }
                app.begin_path_compare(base, target);
                app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                    app.editor().is_some_and(|editor| !editor.bg_loading)
                        && !app.bg_diff_refresh_running
                });
                assert!(!app.should_render_diff_for_active_editor());
                assert!(app.diff_mode == DiffMode::Off);
                assert!(app.compare_diff_lines.is_empty());
                assert!(
                    app.notification_history
                        .iter()
                        .any(|notice| { notice.0 == BINARY_DIFF_MESSAGE })
                );
            }
        }
    }

    #[test]
    fn binary_reload_clears_an_existing_text_diff() {
        for reload_base in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let base = root.path().join("base.txt");
            let target = root.path().join("target.txt");
            std::fs::write(&base, "before\n").unwrap();
            std::fs::write(&target, "after\n").unwrap();
            let mut app = App::new(root.path().to_path_buf());
            app.open_file(&base);
            app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                app.editor().is_some_and(|editor| !editor.bg_loading)
            });
            app.begin_path_compare(base.clone(), target.clone());
            app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                app.compare_diff_target_version.is_some()
            });
            assert!(app.should_render_diff_for_active_editor());
            let changed = if reload_base { base } else { target };
            std::fs::write(&changed, b"now\0binary").unwrap();
            app.queue_file_reload(changed);
            app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                app.diff_mode == DiffMode::Off
            });
            assert!(!app.should_render_diff_for_active_editor());
            assert!(app.compare_diff_lines.is_empty());
        }
    }

    #[test]
    fn new_file_and_tab_diffs_use_last_selected_layout() {
        let dir = tempfile::tempdir().unwrap();
        let base_path = dir.path().join("base.txt");
        let target_path = dir.path().join("target.txt");
        std::fs::write(&base_path, "before\n").unwrap();
        std::fs::write(&target_path, "after\n").unwrap();
        let mut app = App::test_new();
        for (path, content) in [(&base_path, "before\n"), (&target_path, "after\n")] {
            let mut editor = crate::editor::Editor::new();
            editor.file_path = Some(path.clone());
            editor.rope = ropey::Rope::from_str(content);
            app.tabs.push(crate::app::Tab::new_file(editor));
        }
        app.active_tab = 1;
        assert!(app.begin_tab_compare(0));
        app.wait_for_background(std::time::Duration::from_secs(5), |app| {
            !app.bg_diff_refresh_running
        });
        assert!(app.diff_mode == DiffMode::SideBySide);

        for mode in [DiffMode::Inline, DiffMode::SideBySide] {
            app.execute_palette_command("toggle_diff_layout");
            app.clear_diff_state();
            app.begin_path_compare(base_path.clone(), target_path.clone());
            app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                !app.bg_diff_refresh_running
            });
            assert!(app.should_render_diff_for_active_editor());
            assert!(app.diff_mode == mode);

            app.clear_diff_state();
            assert!(app.begin_tab_compare(0));
            app.wait_for_background(std::time::Duration::from_secs(5), |app| {
                !app.bg_diff_refresh_running
            });
            assert!(app.should_render_diff_for_active_editor());
            assert!(app.diff_mode == mode);
        }
    }

    #[test]
    fn refresh_compare_diff_reuses_cache_while_content_is_unchanged() {
        let mut app = App::test_new();
        let mut editor = crate::editor::Editor::new();
        editor.rope = ropey::Rope::from_str("after\n");
        app.tabs.push(crate::app::Tab::new_file(editor));
        app.active_tab = 0;
        app.diff_mode = DiffMode::SideBySide;
        app.compare_base_content = Some("before\n".to_string().into());
        app.set_compare_diff_lines(compute_file_diff("before\n", "after\n"));
        let cache = std::sync::Arc::clone(&app.diff_render_cache);

        app.refresh_compare_diff();

        assert!(std::sync::Arc::ptr_eq(&cache, &app.diff_render_cache));
    }

    #[test]
    fn classic_preference_cannot_bypass_the_large_file_diff_guard() {
        let mut app = App::test_new();
        let mut editor = crate::editor::Editor::new();
        editor.rope = ropey::Rope::from_str("after\n");
        editor.large_file_mode = true;
        app.tabs.push(crate::app::Tab::new_file(editor));
        app.active_tab = 0;
        app.diff_mode = DiffMode::SideBySide;
        app.compare_base_content = Some("before\n".into());
        app.diff_algorithm = crate::diff_algorithm::DiffAlgorithm::Classic;
        assert!(app.should_render_diff_for_active_editor());

        app.refresh_compare_diff();

        assert!(!app.bg_diff_refresh_running);
        assert!(app.compare_diff_lines.is_empty());
    }

    #[test]
    fn refresh_compare_diff_rebuilds_cache_after_target_edit() {
        let mut app = App::test_new();
        let mut editor = crate::editor::Editor::new();
        editor.rope = ropey::Rope::from_str("after\n");
        app.tabs.push(crate::app::Tab::new_file(editor));
        app.active_tab = 0;
        app.diff_mode = DiffMode::SideBySide;
        app.compare_base_content = Some("before\n".to_string().into());
        app.set_compare_diff_lines(compute_file_diff("before\n", "after\n"));
        let cache = std::sync::Arc::clone(&app.diff_render_cache);

        let editor = app.editor_mut().expect("active editor");
        editor.rope = ropey::Rope::from_str("new target\n");
        editor.content_version += 1;
        app.refresh_compare_diff();
        app.wait_for_background(std::time::Duration::from_secs(2), |app| {
            !std::sync::Arc::ptr_eq(&cache, &app.diff_render_cache)
        });

        assert!(!std::sync::Arc::ptr_eq(&cache, &app.diff_render_cache));
        assert_eq!(
            app.compare_diff_lines,
            compute_file_diff("before\n", "new target\n")
        );
    }

    // ── notify / notify_warn / notify_error ──────────────────────────

    #[test]
    fn notify_adds_info_notification() {
        let mut app = App::test_new();
        app.notify("test message");
        assert_eq!(app.notification_history.len(), 1);
        assert_eq!(app.notification_history[0].0, "test message");
    }

    #[test]
    fn notify_warn_adds_warning_level() {
        let mut app = App::test_new();
        app.notify_warn("warning msg");
        assert_eq!(app.notification_history.len(), 1);
        assert!(matches!(
            app.notification_history[0].1,
            NotifyLevel::Warning
        ));
    }

    #[test]
    fn notify_error_adds_error_level() {
        let mut app = App::test_new();
        app.notify_error("error msg");
        assert!(matches!(app.notification_history[0].1, NotifyLevel::Error));
    }

    #[test]
    fn notifications_preserve_messages_for_the_panel() {
        let mut app = App::test_new();
        for i in 0..8 {
            app.notify(format!("msg {i}"));
        }
        assert_eq!(app.notification_history.len(), 8);
        assert_eq!(app.notification_history.last().unwrap().0, "msg 7");
    }

    #[test]
    fn notify_caps_history_at_200() {
        let mut app = App::test_new();
        for i in 0..205 {
            app.notify(format!("msg {i}"));
        }
        assert_eq!(app.notification_history.len(), 200);
    }

    // ── clear_diff_state ─────────────────────────────────────────────

    #[test]
    fn clear_diff_state_resets_diff_fields() {
        let mut app = App::test_new();
        app.diff_mode = DiffMode::Inline;
        app.preferred_diff_mode = DiffMode::Inline;
        app.diff_tab_label = Some("diff-label".to_string());
        app.diff_labels = Some(crate::app::DiffLabels::new("base", "target"));
        app.selected_compare = Some(CompareSource::Path(PathBuf::from("selected.rs")));
        app.compare_base_path = Some(PathBuf::from("base.rs"));
        app.diff_target_path = Some(PathBuf::from("target.rs"));
        app.compare_base_content = Some("base content".to_string().into());
        app.set_compare_diff_lines(vec![(' ', "line".to_string())]);

        app.clear_diff_state();

        assert!(matches!(app.diff_mode, DiffMode::Off));
        assert_eq!(app.diff_tab_label, None);
        assert_eq!(app.diff_labels, None);
        assert_eq!(app.diff_target_path, None);
        assert_eq!(app.compare_base_path, None);
        assert_eq!(
            app.selected_compare,
            Some(CompareSource::Path(PathBuf::from("selected.rs")))
        );
        assert_eq!(app.compare_base_content, None);
        assert!(app.compare_diff_lines.is_empty());
        assert!(app.diff_render_cache.rows.is_empty());
        assert_eq!(app.compare_diff_target_version, None);
        assert_eq!(app.compare_diff_base_revision, None);
        assert!(app.preferred_diff_mode == DiffMode::Inline);
    }
}
