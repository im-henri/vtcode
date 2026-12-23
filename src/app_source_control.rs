use crate::app::{App, GitFileChange};
use crate::source_control_rows::{Group, Layout, Visibility};
use rustc_hash::FxHashSet;
use std::path::{Path, PathBuf};

#[path = "app_source_control_untracked.rs"]
mod untracked;
pub(crate) use untracked::{FolderFiles, UntrackedFolders};

type ChangeKey = (String, bool);

pub(crate) struct FileClick {
    change: ChangeKey,
    repository: PathBuf,
    position: (u16, u16),
    time: std::time::Instant,
    serial: u64,
    workspace: u64,
}

pub(crate) struct SourceControlSender {
    sender: crate::background::BackgroundResultSender,
    cancel: crate::background::CancellationToken,
    repository: Option<(PathBuf, u64)>,
}

impl SourceControlSender {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub(crate) fn cancellation(&self) -> &crate::background::CancellationToken {
        &self.cancel
    }

    pub(crate) fn send(&self, result: crate::background::BackgroundResult) -> Result<(), ()> {
        if self.is_cancelled() {
            return Ok(());
        }
        let result = if let Some((root, generation)) = &self.repository {
            crate::background::BackgroundResult::RepositoryRead {
                root: root.clone(),
                generation: *generation,
                result: Box::new(result),
            }
        } else {
            result
        };
        self.sender
            .send(crate::background::BackgroundResult::SourceControlRead {
                cancel: self.cancel.clone(),
                result: Box::new(result),
            })
            .map_err(|_| ())
    }
}

#[derive(Default)]
pub(crate) struct SourceControlSelection {
    // Separate sets allow lookups by &str, without cloning paths to construct
    // temporary (String, bool) keys on every painted row or selection scan.
    keys: [FxHashSet<String>; 2],
    anchor: Option<ChangeKey>,
    explicit: bool,
}

pub(crate) struct DiscardRequest {
    pub root: PathBuf,
    pub changes: Vec<GitFileChange>,
    pub all: bool,
}

fn key(change: &GitFileChange) -> ChangeKey {
    (change.path.clone(), change.staged)
}

impl SourceControlSelection {
    pub(crate) fn retain_visible(
        &mut self,
        files: &mut Vec<GitFileChange>,
        selected: usize,
        visibility: Visibility,
    ) -> usize {
        let focused = files.get(selected).map(key);
        files.retain(|file| visibility.shows(Group::of(file)));
        self.reconcile_focused(focused, selected, files, visibility)
    }

    pub(crate) fn reconcile(
        &mut self,
        previous: &[GitFileChange],
        selected: usize,
        files: &[GitFileChange],
        visibility: Visibility,
    ) -> usize {
        let focused = previous.get(selected).map(key);
        self.reconcile_focused(focused, selected, files, visibility)
    }

    pub(crate) fn update_worktree(
        &mut self,
        files: &mut Vec<GitFileChange>,
        selected: usize,
        changed: Vec<GitFileChange>,
        paths: &crate::app_git::refresh::WorktreePaths,
        visibility: Visibility,
    ) -> usize {
        let focused = files.get(selected).map(key);
        // The index did not change. In particular a staged rename must keep
        // its original path even when only its destination was edited.
        crate::app_git::refresh::merge_worktree(files, changed, paths);
        self.reconcile_focused(focused, selected, files, visibility)
    }

    fn reconcile_focused(
        &mut self,
        focused: Option<ChangeKey>,
        mut selected: usize,
        files: &[GitFileChange],
        visibility: Visibility,
    ) -> usize {
        if self.explicit {
            let mut available = [FxHashSet::default(), FxHashSet::default()];
            for file in files
                .iter()
                .filter(|file| visibility.shows(Group::of(file)))
            {
                available[usize::from(file.staged)].insert(file.path.as_str());
            }
            for (selected, available) in self.keys.iter_mut().zip(&available) {
                selected.retain(|path| available.contains(path.as_str()));
            }
            if self
                .anchor
                .as_ref()
                .is_some_and(|key| !available[usize::from(key.1)].contains(key.0.as_str()))
            {
                self.anchor = None;
            }
        }
        selected = focused
            .and_then(|focused| {
                files
                    .iter()
                    .position(|file| file.staged == focused.1 && file.path == focused.0)
            })
            .unwrap_or(selected.min(files.len().saturating_sub(1)));
        if !files
            .get(selected)
            .is_some_and(|file| visibility.shows(Group::of(file)))
        {
            selected = Layout::new(files, visibility, [false; 4])
                .file_at(0)
                .unwrap_or(0);
        }
        selected
    }
}

#[derive(Default)]
pub(crate) struct SourceControlPreview {
    pub(crate) tab: Option<crate::app::TabKind>,
    pub(crate) last_editor: Option<u64>,
}

impl App {
    pub(crate) fn source_control_tab_active(&self) -> bool {
        self.tabs
            .get(self.active_tab)
            .is_some_and(|tab| tab.kind == crate::app::TabKind::SourceControl)
    }

    pub(crate) fn source_control_sidebar_visible(&self) -> bool {
        self.sidebar_view == crate::app::SidebarView::SourceControl && self.sidebar_is_visible()
    }

    pub(crate) fn source_control_has_focus(&self) -> bool {
        if self.rendering_inactive_editor {
            return false;
        }
        match self.active_pane {
            crate::app::ActivePane::Editor => {
                self.source_control_tab_active() && !self.docked_terminal_has_focus()
            }
            crate::app::ActivePane::Explorer => self.source_control_sidebar_visible(),
            _ => false,
        }
    }

    pub(crate) fn source_control_view_area(&self) -> Option<ratatui::layout::Rect> {
        self.source_control_tab_surface()
            .map(|(_, area)| area)
            .or_else(|| {
                self.explorer_area
                    .filter(|_| self.source_control_sidebar_visible())
            })
    }

    pub(crate) fn source_control_tab_surface(&self) -> Option<(usize, ratatui::layout::Rect)> {
        let (view, area) = self.source_control_tab_area?;
        Some((
            self.visible_tab_group(view, crate::app::TabKind::SourceControl)?,
            area,
        ))
    }

    pub(crate) fn focus_source_control_surface(&mut self) {
        if let Some((group, _)) = self.source_control_tab_surface() {
            self.switch_group(group);
            self.active_pane = crate::app::ActivePane::Editor;
        } else {
            self.active_pane = crate::app::ActivePane::Explorer;
        }
        self.terminal_panel_focused = false;
    }

    fn source_control_tab(&self) -> Option<(usize, usize)> {
        self.tab_kind_location(crate::app::TabKind::SourceControl)
    }

    /// Select the preview in its destination pane while keeping Source Control
    /// selected in the pane and window receiving input.
    pub(crate) fn with_source_control_preview(
        &mut self,
        open: impl FnOnce(&mut Self, Option<crate::app::TabKind>) -> bool,
    ) -> Option<crate::app::TabKind> {
        use crate::app::{ActivePane, SplitDirection, TabKind};
        use crate::tab_windows::MAIN_WINDOW;

        if self.reviewing_source_control() || !self.source_control_tab_active() {
            return None;
        }
        let window = self.detached_window_id().unwrap_or(MAIN_WINDOW);
        let origin = self.tabs[self.active_tab].editor.navigation_id;
        let source_group = self.active_group;
        let last_editor = self.source_control_preview.last_editor;
        let main = (window != MAIN_WINDOW && self.main_window_in_background)
            .then(|| self.window_desk(MAIN_WINDOW))
            .flatten();
        let main_id = main.map(|desk| desk.id);
        let main_group =
            main.and_then(|desk| desk.layout.as_ref().map(|layout| layout.active_group));
        let previous = self.source_control_preview.tab.and_then(|kind| {
            let (group, index) = self.tab_kind_location(kind)?;
            let tab = if group == source_group {
                &self.tabs[index]
            } else {
                &self.groups[group].tabs[index]
            };
            (!tab.pinned).then_some((kind, group, tab.editor.navigation_id))
        });
        let sibling = |group: usize| group != source_group && self.group_in_current_desk(group);
        let target = previous
            .map(|(_, group, _)| group)
            .filter(|&group| {
                sibling(group)
                    || self
                        .groups
                        .get(group)
                        .is_some_and(|pane| Some(pane.desk) == main_id)
            })
            .or_else(|| {
                let other = last_editor
                    .and_then(|view| self.tab_location(view))
                    .map(|(group, _)| group)
                    .filter(|&group| sibling(group));
                other.or_else(|| self.desk_panes().into_iter().find(|&group| sibling(group)))
            })
            .or(main_group);
        if let Some(group) = target {
            self.switch_group(group);
        }
        let replace_preview = open(self, previous.map(|(kind, _, _)| kind));
        if target.is_none() {
            self.create_split_group_dir(self.active_tab, SplitDirection::Horizontal);
        }
        let result = &self.tabs[self.active_tab];
        let kind = result.kind;
        let view = result.editor.navigation_id;
        let cross_window = self.tab_window(view) != Some(window);
        if replace_preview
            && let Some((previous_kind, _, old_view)) = previous
            && previous_kind != kind
        {
            if let Some((group, index)) = self.tab_location(old_view)
                && group == self.active_group
            {
                self.move_tab(self.active_tab, index);
            }
            self.force_close_tab_view(old_view);
        }
        if replace_preview && matches!(kind, TabKind::Diff(_) | TabKind::CommitDetails) {
            self.source_control_preview.tab = Some(kind);
        }
        if let Some((group, index)) = self.tab_location(origin) {
            self.switch_group(group);
            self.active_tab = index;
            self.active_pane = ActivePane::Editor;
            self.terminal_panel_focused = false;
            self.sync_diff_tab();
        }
        self.source_control_preview.last_editor = last_editor;
        self.tab_window_redraw_pending |= cross_window;
        Some(kind)
    }

    pub(crate) fn avoid_duplicate_source_control_sidebar(&mut self) {
        if !self.in_review_mode()
            && self.sidebar_view == crate::app::SidebarView::SourceControl
            && self
                .source_control_tab()
                .is_some_and(|(group, _)| self.group_in_current_desk(group))
        {
            self.sidebar_view = crate::app::SidebarView::Explorer;
            self.activity_bar_selected = 0;
        }
    }

    pub(crate) fn toggle_source_control_view(&mut self) {
        if self.in_review_mode() {
            self.select_review_view(crate::app_review_mode::ReviewView::Changes);
        } else if self.source_control_tab().is_some() || self.detached_window_id().is_some() {
            self.open_source_control_tab(false);
        } else if self.source_control_sidebar_visible() && !self.sidebar_undocked() {
            self.show_explorer = false;
            if self.active_pane == crate::app::ActivePane::Explorer {
                self.active_pane = crate::app::ActivePane::Editor;
            }
        } else {
            self.show_source_control_sidebar();
        }
    }

    pub(crate) fn show_source_control_sidebar(&mut self) {
        self.sidebar_view = crate::app::SidebarView::SourceControl;
        self.activity_bar_selected = 2;
        self.global_search_active = false;
        self.reveal_sidebar();
        self.active_pane = crate::app::ActivePane::Explorer;
        self.terminal_panel_focused = false;
        self.source_control_input_mode = false;
        if self.in_review_mode() {
            self.refresh_source_control_for_navigation();
            if self.has_open_folder()
                && self.review_view() == Some(crate::app_review_mode::ReviewView::History)
                && self.git_log.is_empty()
                && !self.bg_git_log_running
            {
                self.refresh_git_log_async();
            }
        } else {
            self.refresh_source_control_async();
            self.refresh_git_log_async();
        }
    }

    pub(crate) fn open_source_control_tab(&mut self, detach: bool) {
        use crate::app::{ActivePane, Tab};
        use crate::tab_windows::{MAIN_WINDOW, Request};

        self.exit_review_mode();
        let (group, index) = if let Some((group, index)) = self.source_control_tab() {
            let tabs = if group == self.active_group {
                &self.tabs
            } else {
                &self.groups[group].tabs
            };
            let view = tabs[index].editor.navigation_id;
            let window = self.tab_window(view).unwrap_or(MAIN_WINDOW);
            if detach && window == MAIN_WINDOW {
                self.tab_window_request = Some(Request::Open { view, point: None });
            }
            if window != self.detached_window_id().unwrap_or(MAIN_WINDOW) {
                if !detach || window != MAIN_WINDOW {
                    self.tab_window_request = Some(Request::FocusSourceControl { view, window });
                }
                return;
            }
            let in_closed_desk = !self.group_in_current_desk(group)
                && self
                    .desks
                    .items
                    .iter()
                    .any(|desk| desk.id == self.groups[group].desk && desk.closed);
            if in_closed_desk {
                if !self.move_tab_between_groups(group, index, self.active_group) {
                    return;
                }
                let Some(location) = self.tab_location(view) else {
                    return;
                };
                location
            } else {
                (group, index)
            }
        } else {
            let tab = Tab::new_source_control(self.new_editor());
            let view = tab.editor.navigation_id;
            let index = self.insert_tab_after_active(tab);
            if detach {
                self.tab_window_request = Some(Request::Open { view, point: None });
            }
            (self.active_group, index)
        };
        self.switch_group(group);
        self.clear_transient_editor_state();
        self.active_tab = index;
        self.active_pane = ActivePane::Editor;
        self.terminal_panel_focused = false;
        self.source_control_input_mode = false;
        self.avoid_duplicate_source_control_sidebar();
        self.touch_tab_mru(index);
        self.validate_diff_state_for_active_tab();
        self.tab_scroll_manual_anchor = None;
        self.ensure_active_tab_visible();
        self.refresh_source_control_async();
        self.refresh_git_log_async();
    }

    pub(crate) fn move_source_control_to_sidebar(&mut self) {
        if self.detached_window_id().is_none() && self.source_control_tab_active() {
            self.force_close_tab(self.active_tab);
            self.show_source_control_sidebar();
        }
    }

    pub(crate) fn source_control_sender(&self) -> SourceControlSender {
        SourceControlSender {
            sender: self.background.sender.clone(),
            cancel: self.source_control_cancel.clone(),
            repository: None,
        }
    }

    pub(crate) fn repository_sender(&self) -> SourceControlSender {
        let mut sender = self.source_control_sender();
        sender.repository = Some((
            self.source_control_root().to_owned(),
            self.repositories.view_generation,
        ));
        sender
    }

    pub(crate) fn save_source_control_enabled(
        &mut self,
        scope: crate::settings::SettingsScope,
        enabled: bool,
    ) {
        if let Err(error) = self.patch_settings_scope(scope, "sourceControlEnabled", |settings| {
            settings.source_control_enabled = Some(enabled);
        }) {
            self.notify_error(format!("Could not save Source Control setting: {error}"));
        }
    }

    pub(crate) fn toggle_workspace_source_control(&mut self) {
        if !self.has_open_folder() {
            return;
        }
        self.save_source_control_enabled(
            crate::settings::SettingsScope::Workspace,
            !self.source_control_enabled,
        );
    }

    pub(crate) fn save_source_control_show_untracked(
        &mut self,
        scope: crate::settings::SettingsScope,
        show: bool,
    ) {
        if let Err(error) =
            self.patch_settings_scope(scope, "sourceControlShowUntracked", |settings| {
                settings.source_control_show_untracked = Some(show);
            })
        {
            self.notify_error(format!("Could not save Show untracked files: {error}"));
        }
    }

    pub(crate) fn set_source_control_enabled(&mut self, enabled: bool) {
        // The Explorer may have been replaced by a folder switch even when
        // the effective preference did not change.
        self.explorer.set_source_control_enabled(enabled);
        if self.source_control_enabled == enabled {
            if !self.has_open_folder() {
                self.source_control_repository_state =
                    crate::app::SourceControlRepositoryState::NoFolder;
            } else if !enabled {
                self.source_control_repository_state =
                    crate::app::SourceControlRepositoryState::Disabled;
            }
            return;
        }
        self.source_control_enabled = enabled;
        let pending_compare = self.pending_git_compare_path.clone();
        self.cancel_source_control_reads();
        // Keep an interrupted comparison attached to its view so re-enabling
        // resumes it; a folder switch uses cancel_source_control_reads alone.
        self.pending_git_compare_path = pending_compare;
        self.source_control_last_refresh = None;
        self.git_branch_picker_active = false;
        self.commit_details.generation = self.commit_details.generation.wrapping_add(1);
        self.commit_details.loading = false;
        if self.commit_details.diff_loading && self.commit_details.diff_full_cache.is_none() {
            self.commit_details.diff_file = None;
        }
        self.commit_details.diff_loading = false;
        self.commit_details.review.pending = None;
        self.clear_git_history();
        self.cached_git_branch.clear();
        self.blame_cache = None;
        self.blame_cache_key = None;
        self.blame_requested_path = None;
        self.blame_documents.clear();
        self.inline_blame_hover = None;
        self.update_source_control_files(Vec::new());
        self.source_control_input_mode = false;
        self.source_control_toggle_area = None;
        self.source_control_actions_area = None;
        self.source_control_refresh_area = None;
        self.repositories.reopen_button = None;
        self.source_control_initialize_area = None;
        self.source_control_selection = Default::default();
        self.source_control_scroll = 0;
        self.resizing_sc_graph = false;
        self.sc_graph_click_start = None;
        self.commit_input.scrollbar_drag = None;
        self.sc_context_active = false;
        self.sc_context_target = None;
        self.sc_context_targets.clear();
        self.sc_discard_confirm_active = false;
        self.sc_discard_request = None;
        self.sc_stage_all_commit_request = None;
        if self.source_control_action_menu_open() || self.source_control_filter_menu_open() {
            self.context_menu_active = false;
        }
        if self.hunk_popup_status != 'N' {
            self.close_hunk_popup();
        }
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
        {
            // Snapshot diffs keep their comparison markers; normal documents
            // keep their independent saved-buffer/undo tracking.
            if tab.kind == crate::app::TabKind::File {
                tab.editor.set_git_line_status(Vec::new());
            }
            tab.editor.blame.enabled = false;
            tab.editor.blame.selected = None;
        }
        self.source_control_repository_state = if !self.has_open_folder() {
            crate::app::SourceControlRepositoryState::NoFolder
        } else if enabled {
            crate::app::SourceControlRepositoryState::Checking
        } else {
            crate::app::SourceControlRepositoryState::Disabled
        };
        if !enabled && self.bg_explorer_refresh_running {
            // Replace a partial ignore-decorated snapshot, without starting an
            // otherwise unnecessary filesystem refresh when already idle.
            self.refresh_explorer_tree_async();
        }
        if enabled {
            self.refresh_source_control_async();
            self.refresh_git_branch_async();
            self.refresh_git_line_status_async();
            self.refresh_git_log_async();
            self.refresh_explorer_tree_async();
            if let Some(path) = self.pending_git_compare_path.clone() {
                self.start_pending_git_compare_for_path(&path);
            }
            if self.commit_details.active {
                self.load_commit_details();
            }
        }
    }

    pub(crate) fn cancel_source_control_reads(&mut self) {
        // A commit, discard, checkout or remote operation that has already
        // started must finish normally; only optional readers are cancelled.
        self.source_control_cancel.cancel();
        self.clear_untracked_folder_views();
        self.commit_details.cancel_open_diff();
        self.source_control_file_click = None;
        self.source_control_file_hover.clear_target();
        self.repositories.loading_root = None;
        self.repositories.pending_history_file = None;
        self.source_control_cancel = crate::background::CancellationToken::new();
        if !self.source_control_enabled {
            self.source_control_cancel.cancel();
        }
        self.bg_git_status_running = false;
        self.bg_git_status_passive = false;
        self.git_watcher_refresh = Default::default();
        self.bg_git_status_pending = false;
        self.pending_git_status_paths = None;
        self.bg_git_branch_running = false;
        self.bg_git_branch_pending = false;
        self.bg_git_diff_running = false;
        self.bg_git_diff_pending = false;
        self.bg_blame_running = false;
        crate::git_blame::interrupt(self);
        self.bg_git_branch_picker_running = false;
        self.git_compare_generation = self.git_compare_generation.wrapping_add(1);
        self.bg_git_compare_running = false;
        self.pending_git_compare_path = None;
        self.cancel_source_control_diff_refresh();
    }

    pub(crate) fn source_control_layout(&self) -> Layout {
        Layout::new(
            self.source_control_view_files(),
            self.sc_visibility,
            [
                self.sc_merge_collapsed,
                self.sc_staged_collapsed,
                self.sc_changes_collapsed,
                self.sc_untracked_collapsed,
            ],
        )
    }

    pub(crate) fn source_control_group_collapsed(&self, group: Group) -> bool {
        match group {
            Group::Merge => self.sc_merge_collapsed,
            Group::Staged => self.sc_staged_collapsed,
            Group::Unstaged => self.sc_changes_collapsed,
            Group::Untracked => self.sc_untracked_collapsed,
        }
    }

    pub(crate) fn set_source_control_group_collapsed(&mut self, group: Group, collapsed: bool) {
        match group {
            Group::Merge => self.sc_merge_collapsed = collapsed,
            Group::Staged => self.sc_staged_collapsed = collapsed,
            Group::Unstaged => self.sc_changes_collapsed = collapsed,
            Group::Untracked => self.sc_untracked_collapsed = collapsed,
        }
    }

    pub(crate) fn source_control_file_visible(&self, index: usize) -> bool {
        self.source_control_view_files()
            .get(index)
            .is_some_and(|file| self.sc_visibility.shows(Group::of(file)))
    }

    pub(crate) fn explorer_git_badge_visibility(&self) -> crate::explorer::GitBadgeVisibility {
        use crate::explorer::GitBadgeVisibility;
        if !self.source_control_enabled {
            GitBadgeVisibility::None
        } else if self.sc_visibility.untracked {
            GitBadgeVisibility::All
        } else {
            GitBadgeVisibility::Tracked
        }
    }

    pub(crate) fn set_source_control_visibility(&mut self, visibility: Visibility) {
        if self.sc_visibility == visibility {
            return;
        }
        self.sc_visibility = visibility;
        if !visibility.untracked {
            self.clear_untracked_folder_views();
        }
        // A previous multi-selection must not silently retain newly hidden paths.
        self.source_control_selection = SourceControlSelection::default();
        if !self.source_control_file_visible(self.source_control_selected) {
            self.source_control_selected = self.source_control_layout().file_at(0).unwrap_or(0);
        }
        self.source_control_scroll = 0;
        self.sc_context_active = false;
        self.sc_context_targets.clear();
        self.source_control_stage_all_area = None;
        self.source_control_unstage_all_area = None;
        self.source_control_discard_all_area = None;
        self.source_control_untracked_stage_area = None;
        self.source_control_untracked_discard_area = None;
        if !visibility.untracked {
            for tab in self
                .tabs
                .iter_mut()
                .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
            {
                if tab.kind == crate::app::TabKind::File && tab.editor.git_line_status_untracked {
                    tab.editor.clear_git_line_status();
                }
            }
        }
        if self.repositories.discovered || self.repositories.active.is_some() {
            if visibility.untracked {
                // A tracked-only or path-limited snapshot cannot populate
                // the newly visible group. Coalesce a complete refresh.
                if self.source_control_enabled {
                    self.refresh_source_control_async();
                }
            } else {
                self.clear_untracked_source_control_cache();
            }
        }
        self.refresh_git_line_status_async();
    }

    pub(crate) fn source_control_group_changes(&self, group: Group) -> Vec<GitFileChange> {
        self.source_control_files
            .iter()
            .filter(|file| self.sc_visibility.shows(group) && Group::of(file) == group)
            .cloned()
            .collect()
    }

    pub(crate) fn source_control_file_selected(&self, index: usize) -> bool {
        self.source_control_view_files()
            .get(index)
            .filter(|file| self.sc_visibility.shows(Group::of(file)))
            .is_some_and(|file| {
                if self.source_control_selection.explicit {
                    self.source_control_selection.keys[usize::from(file.staged)]
                        .contains(file.path.as_str())
                } else {
                    index == self.source_control_selected
                }
            })
    }

    pub(crate) fn selected_source_control_changes(&self) -> Vec<GitFileChange> {
        self.source_control_view_files()
            .iter()
            .enumerate()
            .filter(|(index, _)| self.source_control_file_selected(*index))
            .filter(|(_, file)| {
                file.staged
                    || file.status != '?'
                    || !self.source_control_selection.explicit
                    || !self
                        .source_control_expanded_parent(Path::new(&file.path))
                        .and_then(Path::to_str)
                        .is_some_and(|parent| {
                            self.source_control_selection.keys[0].contains(parent)
                        })
            })
            .map(|(_, file)| file.clone())
            .collect()
    }

    pub(crate) fn click_source_control_file(&mut self, index: usize, column: u16, row: u16) {
        if !self.source_control_file_visible(index) {
            return;
        }
        let Some(change) = self.source_control_view_files().get(index).map(key) else {
            return;
        };
        let repository = self.source_control_root().to_owned();
        let position = (column, row);
        let time = std::time::Instant::now();
        let keep_open = self.source_control_file_click.as_ref().is_some_and(|last| {
            last.serial.wrapping_add(1) == self.mouse_press_serial
                && last.position == position
                && last.workspace == self.workspace_generation
                && last.repository == repository
                && last.change == change
                && time.duration_since(last.time) < std::time::Duration::from_millis(400)
        });
        self.source_control_file_click = Some(FileClick {
            change,
            repository,
            position,
            time,
            serial: self.mouse_press_serial,
            workspace: self.workspace_generation,
        });
        self.select_source_control_file(index, false, false);
        self.open_source_control_change(index, keep_open);
    }

    pub(crate) fn select_source_control_file(&mut self, index: usize, toggle: bool, range: bool) {
        if !self.source_control_file_visible(index) {
            return;
        }
        let files = self.untracked_folders.rows(&self.source_control_files);
        let Some(target) = files.get(index).map(key) else {
            return;
        };
        if !self.source_control_selection.explicit {
            if let Some(current) = files
                .get(self.source_control_selected)
                .filter(|file| self.sc_visibility.shows(Group::of(file)))
            {
                self.source_control_selection.keys[usize::from(current.staged)]
                    .insert(current.path.clone());
                self.source_control_selection.anchor = Some(key(current));
            }
            self.source_control_selection.explicit = true;
        }
        if range {
            let anchor = self
                .source_control_selection
                .anchor
                .as_ref()
                .and_then(|anchor| {
                    files
                        .iter()
                        .position(|file| file.staged == anchor.1 && file.path == anchor.0)
                })
                .unwrap_or(index);
            if !toggle {
                self.source_control_selection
                    .keys
                    .iter_mut()
                    .for_each(FxHashSet::clear);
            }
            for file in &files[anchor.min(index)..=anchor.max(index)] {
                if self.sc_visibility.shows(Group::of(file))
                    && !self.source_control_group_collapsed(Group::of(file))
                {
                    self.source_control_selection.keys[usize::from(file.staged)]
                        .insert(file.path.clone());
                }
            }
        } else {
            if toggle
                && self.source_control_selection.keys[usize::from(target.1)]
                    .contains(target.0.as_str())
            {
                self.source_control_selection.keys[usize::from(target.1)].remove(target.0.as_str());
            } else {
                if !toggle {
                    self.source_control_selection
                        .keys
                        .iter_mut()
                        .for_each(FxHashSet::clear);
                }
                self.source_control_selection.keys[usize::from(target.1)].insert(target.0.clone());
            }
            self.source_control_selection.anchor = Some(target);
        }
        self.source_control_selected = index;
        self.source_control_input_mode = false;
        self.sc_graph_focused = false;
    }

    pub(crate) fn preserve_source_control_selection(&mut self, index: usize) {
        if !self.source_control_file_selected(index) {
            self.select_source_control_file(index, false, false);
        } else {
            self.source_control_selected = index;
        }
        self.focus_source_control_surface();
        self.source_control_input_mode = false;
        self.sc_graph_focused = false;
    }

    pub(crate) fn select_all_source_control_files(&mut self) {
        self.source_control_selection.explicit = true;
        self.source_control_selection
            .keys
            .iter_mut()
            .for_each(FxHashSet::clear);
        for file in self.untracked_folders.rows(&self.source_control_files) {
            if self.sc_visibility.shows(Group::of(file))
                && !self.source_control_group_collapsed(Group::of(file))
            {
                self.source_control_selection.keys[usize::from(file.staged)]
                    .insert(file.path.clone());
            }
        }
        self.source_control_selection.anchor = self
            .source_control_view_files()
            .get(self.source_control_selected)
            .filter(|file| self.sc_visibility.shows(Group::of(file)))
            .map(key);
    }

    pub(crate) fn update_source_control_files(&mut self, files: Vec<GitFileChange>) {
        let focused = self.focused_source_control_change();
        self.source_control_files = files;
        self.refresh_untracked_folders(focused, None);
    }

    pub(crate) fn merge_source_control_files(
        &mut self,
        files: Vec<GitFileChange>,
        paths: &crate::app_git::refresh::WorktreePaths,
    ) {
        let focused = self.focused_source_control_change();
        crate::app_git::refresh::merge_worktree(&mut self.source_control_files, files, paths);
        self.refresh_untracked_folders(focused, Some(paths));
    }

    pub(crate) fn request_source_control_discard(
        &mut self,
        mut changes: Vec<GitFileChange>,
        all: bool,
    ) {
        if !self.source_control_enabled {
            return;
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path).then(b.staged.cmp(&a.staged)));
        changes.dedup_by(|a, b| a.path == b.path);
        if changes.is_empty() {
            return;
        }
        if self.bg_git_action_running || self.bg_git_remote_running {
            self.notify("Another git operation is already running");
            return;
        }
        self.sc_discard_request = Some(DiscardRequest {
            root: self.source_control_root().to_owned(),
            changes,
            all,
        });
        self.sc_discard_confirm_active = true;
        self.modal = crate::ui_modal::ModalState::default();
    }

    pub(crate) fn request_source_control_discard_all(&mut self) {
        let changes = self
            .source_control_files
            .iter()
            .filter(|file| !file.staged)
            .cloned()
            .collect();
        self.request_source_control_discard(changes, true);
    }

    pub(crate) fn execute_source_control_discard_confirm(&mut self, confirmed: bool) {
        let request = self.sc_discard_request.take();
        self.sc_discard_confirm_active = false;
        if !confirmed {
            return;
        }
        if let Some(request) = request {
            if !self.current_repository_matches(&request.root) {
                self.notify("Workspace changed; discard cancelled");
                return;
            }
            self.git_discard_changes(request.changes);
        }
    }
}

#[cfg(test)]
#[path = "app_source_control_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "app_source_control_enabled_tests.rs"]
mod enabled_tests;
