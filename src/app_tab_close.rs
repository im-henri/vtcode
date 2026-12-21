use crate::app::{ActivePane, App, Tab, TabKind};

pub(crate) struct CloseTabs {
    views: Vec<u64>,
    deferred: Option<u64>,
}

struct ClosedTab {
    navigation_id: u64,
    kind: TabKind,
    file: Option<(std::path::PathBuf, usize, usize)>,
    position: Option<crate::editor_view_state::ViewState>,
    view: Option<crate::app::ExtensionViewTabRef>,
    terminal_idx: Option<usize>,
}

impl ClosedTab {
    fn new(tab: &mut Tab) -> Self {
        Self {
            navigation_id: tab.editor.navigation_id,
            kind: tab.kind,
            file: (tab.kind == TabKind::File)
                .then(|| {
                    tab.editor
                        .file_path
                        .clone()
                        .map(|path| (path, tab.editor.cursor_line, tab.editor.cursor_col))
                })
                .flatten(),
            position: (tab.kind == TabKind::File && !tab.editor.load_failed)
                .then(|| crate::editor_view_state::ViewState::capture(&mut tab.editor)),
            view: tab.extension_view.clone(),
            terminal_idx: if tab.kind == TabKind::Terminal {
                tab.terminal_idx
            } else {
                None
            },
        }
    }
}

impl App {
    pub(crate) fn tab_location(&self, view: u64) -> Option<(usize, usize)> {
        let position = |tabs: &[Tab]| tabs.iter().position(|tab| tab.editor.navigation_id == view);
        if let Some(index) = position(&self.tabs) {
            return Some((self.active_group, index));
        }
        self.groups
            .iter()
            .enumerate()
            .filter(|(group, _)| *group != self.active_group)
            .find_map(|(group, state)| position(&state.tabs).map(|index| (group, index)))
    }

    pub(crate) fn tab_kind_location(&self, kind: TabKind) -> Option<(usize, usize)> {
        let position = |tabs: &[Tab]| tabs.iter().position(|tab| tab.kind == kind);
        if let Some(index) = position(&self.tabs) {
            return Some((self.active_group, index));
        }
        self.groups
            .iter()
            .enumerate()
            .filter(|(group, _)| *group != self.active_group)
            .find_map(|(group, state)| position(&state.tabs).map(|index| (group, index)))
    }

    pub(crate) fn confirm_close_is_amend(&self) -> bool {
        self.tabs
            .get(self.confirm_close_tab)
            .is_some_and(|tab| tab.kind == TabKind::AmendCommit)
    }

    pub(crate) fn close_remote_connection_tabs(&mut self, id: u64) {
        self.close_tabs_of_kind(TabKind::RemoteConnection(id));
    }

    pub(crate) fn close_tabs_of_kind(&mut self, kind: TabKind) {
        let plan = std::iter::once(self.active_group)
            .chain((0..self.groups.len()).filter(|&group| group != self.active_group))
            .map(|group| {
                let tabs = if group == self.active_group {
                    &self.tabs
                } else {
                    &self.groups[group].tabs
                };
                (
                    group,
                    tabs.iter()
                        .enumerate()
                        .filter_map(|(index, tab)| (tab.kind == kind).then_some(index))
                        .collect(),
                )
            })
            .collect();
        self.close_tab_batch(plan);
    }

    pub(crate) fn tab_operation_pending(&self, tab: &Tab) -> bool {
        self.index_write_pending(tab)
            || self.pending_save_as.contains_key(&tab.editor.save_identity)
            || tab.editor.file_path.as_ref().is_some_and(|path| {
                self.pending_file_saves.contains_key(path)
                    || self.deferred_file_saves.contains_key(path)
            })
            || tab.extension_view.as_ref().is_some_and(|view| {
                self.extension_manager
                    .view_input_pending(&view.extension_id, &view.view_id)
            })
    }

    pub(crate) fn close_tab(&mut self, idx: usize) {
        self.sync_duplicate_file_tabs();
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        if tab.kind == TabKind::AmendCommit {
            if self
                .amend_commits
                .get(&tab.editor.navigation_id)
                .is_some_and(|draft| draft.submitting)
            {
                self.notify("Amend is already in progress.");
            } else {
                self.confirm_close_active = true;
                self.confirm_close_tab = idx;
            }
        } else if tab.pinned {
            self.notify("Tab is pinned — unpin first");
        } else if self.tab_operation_pending(tab) {
            self.notify("Wait for the current save or extension operation before closing this tab");
        } else if tab.has_unsaved_changes()
            && !self
                .tabs
                .iter()
                .chain(self.groups.iter().flat_map(|g| &g.tabs))
                .any(|peer| {
                    peer.editor.navigation_id != tab.editor.navigation_id
                        && peer.kind == TabKind::File
                        && peer.editor.save_identity == tab.editor.save_identity
                })
        {
            self.confirm_close_active = true;
            self.confirm_close_tab = idx;
        } else {
            self.request_tab_close(vec![(self.active_group, vec![idx])], None);
        }
    }

    /// Plan against the original indices, stopping at the first deferred close.
    /// Keeping the visible editor last also avoids intermediate navigation stops.
    fn plan_tab_closes(&self, matches: impl Fn(usize) -> bool) -> (Vec<usize>, Option<usize>) {
        let mut close = Vec::new();
        for idx in (0..self.tabs.len())
            .rev()
            .filter(|&i| i != self.active_tab)
            .chain((self.active_tab < self.tabs.len()).then_some(self.active_tab))
        {
            let tab = &self.tabs[idx];
            if tab.pinned || !matches(idx) {
                continue;
            }
            if tab.needs_close_confirmation() || self.tab_operation_pending(tab) {
                return (close, Some(idx));
            }
            close.push(idx);
        }
        (close, None)
    }

    pub(crate) fn close_tabs_matching(&mut self, matches: impl Fn(usize) -> bool) {
        let (close, blocked) = self.plan_tab_closes(matches);
        let deferred = blocked.map(|idx| self.tabs[idx].editor.navigation_id);
        self.request_tab_close(vec![(self.active_group, close)], deferred);
    }

    pub(crate) fn force_close_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.close_tab_batch(vec![(self.active_group, vec![idx])]);
        }
    }

    pub(crate) fn force_close_tab_view(&mut self, view: u64) {
        if let Some((group, index)) = self.tab_location(view) {
            let confirming = self
                .tabs
                .get(self.confirm_close_tab)
                .filter(|tab| self.confirm_close_active && tab.editor.navigation_id != view)
                .map(|tab| tab.editor.navigation_id);
            self.close_tab_batch(vec![(group, vec![index])]);
            if let Some((group, index)) = confirming.and_then(|id| self.tab_location(id))
                && group == self.active_group
            {
                self.confirm_close_active = true;
                self.confirm_close_tab = index;
            }
        }
    }

    pub(crate) fn close_saved_tabs_matching(&mut self, matches: impl Fn(usize) -> bool) {
        let close = self
            .tabs
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, tab)| {
                (matches(index)
                    && !tab.pinned
                    && !tab.needs_close_confirmation()
                    && !self.tab_operation_pending(tab))
                .then_some(index)
            })
            .collect();
        self.request_tab_close(vec![(self.active_group, close)], None);
    }

    fn saved_tab_closes(&self, include_active: bool) -> Vec<(usize, Vec<usize>)> {
        let eligible = |tab: &Tab| {
            !tab.pinned && !tab.needs_close_confirmation() && !self.tab_operation_pending(tab)
        };
        let mut plan = Vec::new();
        if include_active {
            plan.push((
                self.active_group,
                self.tabs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, tab)| eligible(tab).then_some(i))
                    .collect(),
            ));
        }
        for (group, state) in self.groups.iter().enumerate().rev() {
            if group == self.active_group || !self.group_in_current_desk(group) {
                continue;
            }
            plan.push((
                group,
                state
                    .tabs
                    .iter()
                    .enumerate()
                    .rev()
                    .filter_map(|(i, tab)| eligible(tab).then_some(i))
                    .collect(),
            ));
        }
        plan
    }

    pub(crate) fn close_saved_tabs(&mut self) {
        self.request_tab_close(self.saved_tab_closes(true), None);
    }

    pub(crate) fn close_all_tabs(&mut self) {
        // Preserve the existing command's policy: keep unsaved inactive views,
        // and prompt for unsaved tabs in the current pane.
        let (close, blocked) = self.plan_tab_closes(|_| true);
        let deferred = blocked.map(|idx| self.tabs[idx].editor.navigation_id);
        let mut plan = self.saved_tab_closes(false);
        plan.push((self.active_group, close));
        self.request_tab_close(plan, deferred);
    }

    fn request_tab_close(&mut self, plan: Vec<(usize, Vec<usize>)>, deferred: Option<u64>) {
        let mut terminals = Vec::new();
        let mut views = Vec::new();
        for (group, indices) in &plan {
            let tabs = if *group == self.active_group {
                &self.tabs
            } else {
                &self.groups[*group].tabs
            };
            for &index in indices {
                let tab = &tabs[index];
                views.push(tab.editor.navigation_id);
                if tab.kind == TabKind::Terminal {
                    terminals.extend(tab.terminal_idx);
                }
            }
        }
        let names = self.live_terminal_names(terminals);
        if !names.is_empty() {
            self.request_terminal_close(
                names,
                crate::app_terminal::TerminalCloseAction::Tabs(CloseTabs { views, deferred }),
            );
            return;
        }
        self.finish_tab_close(plan, deferred);
    }

    pub(crate) fn resume_terminal_tab_close(&mut self, request: CloseTabs) {
        // Background exits can remove tabs and collapse panes while the dialog
        // is open. Resolve view identities again instead of reusing old indices.
        let views: rustc_hash::FxHashSet<_> = request.views.into_iter().collect();
        let mut deferred = request.deferred;
        let mut plan = Vec::new();
        for group in std::iter::once(self.active_group)
            .chain((0..self.groups.len()).filter(|&group| group != self.active_group))
        {
            let tabs = if group == self.active_group {
                &self.tabs
            } else {
                &self.groups[group].tabs
            };
            let mut indices = Vec::new();
            for (index, tab) in tabs.iter().enumerate().rev() {
                if !views.contains(&tab.editor.navigation_id) || tab.pinned {
                    continue;
                }
                if tab.needs_close_confirmation() || self.tab_operation_pending(tab) {
                    deferred.get_or_insert(tab.editor.navigation_id);
                } else {
                    indices.push(index);
                }
            }
            plan.push((group, indices));
        }
        self.finish_tab_close(plan, deferred);
    }

    fn finish_tab_close(&mut self, plan: Vec<(usize, Vec<usize>)>, deferred: Option<u64>) {
        self.close_tab_batch(plan);
        if let Some(id) = deferred {
            if let Some((group, index)) = self.tab_location(id) {
                if group != self.active_group {
                    self.switch_group(group);
                }
                self.close_tab(index);
            }
        }
    }

    /// Tear down a set of views without repeatedly shifting the remaining
    /// editors, rebuilding navigation, or scanning all views for every file.
    fn close_tab_batch(&mut self, plan: Vec<(usize, Vec<usize>)>) -> usize {
        let count: usize = plan.iter().map(|(_, indices)| indices.len()).sum();
        if count == 0 {
            return 0;
        }
        let changing_editor = plan.iter().any(|(group, indices)| {
            *group == self.active_group && indices.contains(&self.active_tab)
        });
        if changing_editor {
            self.record_navigation();
            self.clear_transient_editor_state();
            self.blame_cache = None;
            self.blame_cache_key = None;
            self.suspend_diff_tab();
            if self.diff_mode != crate::app::DiffMode::Off {
                self.clear_diff_state();
            }
            self.clear_file_search_results();
        }
        self.remember_closed_source_control_diffs(&plan);
        let mut closed = Vec::with_capacity(count);
        for (group, indices) in plan {
            if indices.is_empty() {
                continue;
            }
            let (tabs, active, mru) = if group == self.active_group {
                (
                    &mut self.tabs,
                    &mut self.active_tab,
                    &mut self.tab_mru_order,
                )
            } else {
                let group = &mut self.groups[group];
                (
                    &mut group.tabs,
                    &mut group.active_tab,
                    &mut group.tab_mru_order,
                )
            };
            if indices.len() == 1 {
                let index = indices[0];
                closed.push(ClosedTab::new(&mut tabs[index]));
                tabs.remove(index);
                crate::tab_collection::removed(mru, index);
                if index < *active {
                    *active -= 1;
                } else if index == *active {
                    *active = mru.first().copied().unwrap_or(*active);
                }
                *active = (*active).min(tabs.len().saturating_sub(1));
                continue;
            }
            let mut remove = vec![false; tabs.len()];
            for index in indices {
                closed.push(ClosedTab::new(&mut tabs[index]));
                remove[index] = true;
            }
            crate::tab_collection::retain(tabs, active, mru, |i, _| !remove[i]);
        }

        let mut paths = rustc_hash::FxHashSet::default();
        let mut views = rustc_hash::FxHashMap::default();
        let mut terminals = Vec::new();
        let mut preview_closed = false;
        for tab in closed {
            if let Some(index) = tab.terminal_idx {
                terminals.push(index);
            }
            self.forget_editor_view_caches(tab.navigation_id);
            self.desks.membership.remove(&tab.navigation_id);
            self.desks.selected_tabs.remove(&tab.navigation_id);
            let still_open = self
                .tabs
                .iter()
                .chain(self.groups.iter().flat_map(|g| &g.tabs))
                .any(|t| t.kind == tab.kind);
            if !still_open && self.source_control_preview.tab == Some(tab.kind) {
                self.source_control_preview.tab = None;
            }
            match tab.kind {
                TabKind::RemoteTarget if !still_open => self.clear_remote_target_form(),
                // Closing the tab cancels a scan that is still running.
                TabKind::FolderSize if !still_open => self.folder_size = None,
                TabKind::RemoteConnection(id) if !still_open => {
                    if id == 0 {
                        self.remote_connection.details = false;
                        self.remote_connection.area = None;
                        self.remote_connection.buttons.clear();
                    } else if id == crate::app_remote_update::TAB {
                        // Closing the tab cancels the update.
                        self.remote_update = None;
                    } else if self
                        .remote_targets
                        .attempt
                        .as_ref()
                        .is_some_and(|attempt| attempt.id == id)
                    {
                        self.remote_targets.attempt = None;
                    }
                    self.remote_targets.connection_hits.clear();
                    self.remote_targets.connection_area = Default::default();
                }
                TabKind::Chat(key) if !still_open => {
                    self.chat.layout.editors.remove(&key);
                    if self.chat.layout.active == Some(key) {
                        self.chat.layout.active = None;
                        self.chat.switch_connection(self.chat.layout.dock_agent);
                        let selected = self.chat.dock_selected.clone();
                        self.chat.select_tab(selected);
                        self.active_pane = ActivePane::Editor;
                    }
                }
                TabKind::Settings => self.settings_editor_active = false,
                TabKind::CommitDetails if !still_open => self.reset_commit_details(),
                TabKind::AmendCommit => {
                    self.amend_commits.remove(&tab.navigation_id);
                }
                TabKind::Diff(id) if !still_open => self.forget_diff_tab(id),
                TabKind::MarkdownPreview => preview_closed = true,
                _ => {}
            }
            if let Some((path, line, col)) = tab.file {
                if let Some(position) = tab.position {
                    self.closed_file_views.insert(path.clone(), position);
                }
                paths.insert(path.clone());
                self.closed_tab_paths.push_back((path, line, col));
                if self.closed_tab_paths.len() > 20 {
                    self.closed_tab_paths.pop_front();
                }
            }
            if let Some(view) = tab.view {
                views.insert((view.extension_id.clone(), view.view_id.clone()), view);
            }
        }
        // Remove all planned views before terminating sessions so tab indices
        // stay valid throughout the batch. Close terminal indices from the end
        // so compaction cannot change which sessions are being closed.
        terminals.sort_unstable();
        terminals.dedup();
        for index in terminals.into_iter().rev() {
            self.force_close_terminal_tab_at(index);
        }
        if !self.desks.groups.is_empty() {
            let used: rustc_hash::FxHashSet<_> = self.desks.membership.values().copied().collect();
            self.desks.groups.retain(|id, _| used.contains(id));
        }
        // One remaining-document index for the entire batch, with no filesystem
        // work. Keep the path identity used by the LSP manager and open tabs.
        if paths.len() == 1 {
            self.close_lsp_document_if_unused(paths.iter().next().unwrap());
        } else if !paths.is_empty() {
            let open: rustc_hash::FxHashSet<_> = self
                .tabs
                .iter()
                .chain(self.groups.iter().flat_map(|g| &g.tabs))
                .filter(|tab| tab.kind == TabKind::File)
                .filter_map(|tab| tab.editor.file_path.as_deref())
                .collect();
            for path in paths {
                if !open.contains(path.as_path()) {
                    self.lsp_manager.did_close(&path);
                }
            }
        }
        if self.split_active()
            && (self.tabs.is_empty()
                || self
                    .groups
                    .iter()
                    .enumerate()
                    .any(|(i, group)| i != self.active_group && group.tabs.is_empty()))
        {
            self.close_empty_groups();
        }
        if preview_closed {
            self.markdown_preview = self
                .tabs
                .iter()
                .chain(self.groups.iter().flat_map(|g| &g.tabs))
                .any(|tab| tab.kind == TabKind::MarkdownPreview);
        }
        if !self
            .tabs
            .iter()
            .chain(self.groups.iter().flat_map(|g| &g.tabs))
            .any(|tab| tab.kind == TabKind::File)
        {
            self.stop_inline_work();
            self.search_active = false;
            self.search_input_focused = false;
            self.hovered_search_toggle = None;
            self.search_pre_cursor = None;
            self.search_selection_range = None;
        }
        self.confirm_close_active = false;
        self.tab_scroll_manual_anchor = None;
        self.ensure_active_tab_visible();
        self.reconcile_navigation();
        if changing_editor {
            self.record_navigation();
        }
        for view in views.into_values() {
            self.notify_extension_view_closed(&view);
        }
        self.prune_remote_file_changes();
        count
    }
}
