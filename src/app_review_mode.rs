use crate::app::{ActivePane, App, DiffMode, DiffRenderCache, SidebarView, TabKind};
use crate::diff_context::ContextExpansion;
use ratatui::layout::Rect;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReviewView {
    Changes,
    Files,
    History,
}

impl ReviewView {
    pub(crate) const ALL: [Self; 3] = [Self::Changes, Self::Files, Self::History];
}

pub(crate) struct ReviewMode {
    sidebar: (SidebarView, bool),
    pane: ActivePane,
    terminal_focused: bool,
    graph_focused: bool,
    editor_view: Option<u64>,
    history: bool,
    diff_preview: Option<TabKind>,
    pub(crate) sidebar_header: Option<Rect>,
    pub(crate) queue: crate::review_queue::Queue,
    pub(crate) patch: Patch,
    pub(crate) queue_area: Option<Rect>,
    pub(crate) actions: Vec<(Rect, crate::ui_review_mode::Action)>,
    section_anchor: Option<u64>,
    editor_previews: rustc_hash::FxHashSet<u64>,
    browser_previews: Vec<u64>,
}

#[derive(Default)]
pub(crate) struct Patch {
    pub(crate) full_file: bool,
    full: Option<Arc<DiffRenderCache>>,
}

impl Patch {
    pub(crate) fn context_lines(&self) -> Option<usize> {
        (!self.full_file).then_some(3)
    }
}

impl App {
    pub(crate) fn in_review_mode(&self) -> bool {
        self.review_mode.is_some() && self.detached_window_id().is_none()
    }

    pub(crate) fn editor_sidebar(&self) -> (SidebarView, bool) {
        self.review_mode
            .as_ref()
            .map_or((self.sidebar_view, self.show_explorer), |mode| mode.sidebar)
    }

    pub(crate) fn set_editor_sidebar_visible(&mut self, visible: bool) {
        if let Some(mode) = &mut self.review_mode {
            mode.sidebar.1 = visible;
        } else {
            self.show_explorer = visible;
        }
    }

    pub(crate) fn review_view(&self) -> Option<ReviewView> {
        let mode = self
            .review_mode
            .as_ref()
            .filter(|_| self.in_review_mode())?;
        match self.sidebar_view {
            SidebarView::Explorer => Some(ReviewView::Files),
            SidebarView::SourceControl if mode.history => Some(ReviewView::History),
            SidebarView::SourceControl => Some(ReviewView::Changes),
            _ => None,
        }
    }

    pub(crate) fn reviewing_source_control(&self) -> bool {
        self.in_review_mode() && self.source_control_sidebar_visible()
    }

    pub(crate) fn toggle_review_mode(&mut self) {
        if self.detached_window_id().is_some() {
            return;
        }
        if self.review_mode.is_some() {
            self.exit_review_mode();
            return;
        }
        if self.zen_mode {
            self.execute_view_command("toggle_zen");
        }
        self.review_mode = Some(ReviewMode {
            sidebar: (self.sidebar_view, self.show_explorer),
            pane: self.active_pane,
            terminal_focused: self.terminal_panel_focused,
            graph_focused: self.sc_graph_focused,
            editor_view: self
                .tabs
                .get(self.active_tab)
                .map(|tab| tab.editor.navigation_id),
            history: false,
            diff_preview: None,
            sidebar_header: None,
            queue: Default::default(),
            patch: Default::default(),
            queue_area: None,
            actions: Vec::new(),
            section_anchor: None,
            editor_previews: self
                .tabs
                .iter()
                .chain(self.groups.iter().flat_map(|group| &group.tabs))
                .filter(|tab| tab.preview)
                .map(|tab| tab.editor.navigation_id)
                .collect(),
            browser_previews: Vec::new(),
        });
        for group in &mut self.groups {
            group.clear_hit_areas();
        }
        self.clear_drag_states();
        self.dismiss_vtcomplete();
        self.select_review_view(ReviewView::Changes);
    }

    pub(crate) fn exit_review_mode(&mut self) {
        if !self.in_review_mode() {
            return;
        }
        let Some(mode) = self.review_mode.take() else {
            return;
        };
        (self.sidebar_view, self.show_explorer) = mode.sidebar;
        self.sync_activity_bar_selection();
        self.sc_graph_focused = mode.graph_focused;
        self.source_control_input_mode = false;
        self.sc_context_active = false;
        self.clear_drag_states();
        if let Some((_, id)) = mode
            .diff_preview
            .and_then(|kind| self.replaceable_review_diff(kind))
        {
            self.force_close_tab_view(id);
        }
        for id in mode.browser_previews {
            if let Some((group, index)) = self.tab_location(id) {
                let tab = if group == self.active_group {
                    &self.tabs[index]
                } else {
                    &self.groups[group].tabs[index]
                };
                if tab.preview && !tab.has_unsaved_changes() {
                    self.force_close_tab_view(id);
                }
            }
        }
        if let Some((group, index)) = mode.editor_view.and_then(|id| self.tab_location(id))
            && self.group_in_current_desk(group)
        {
            self.switch_group(group);
            crate::vim::app_host::activate_tab(self, index);
        }
        self.active_pane = mode.pane;
        self.terminal_panel_focused = mode.terminal_focused;
        self.global_search_active = self.show_explorer && self.sidebar_view == SidebarView::Search;
    }

    pub(crate) fn select_review_view(&mut self, view: ReviewView) {
        let changed = self.review_view() != Some(view);
        let Some(mode) = self.review_mode.as_mut() else {
            return;
        };
        let history = view == ReviewView::History;
        mode.history = history;
        if changed {
            mode.section_anchor = self
                .tabs
                .get(self.active_tab)
                .map(|tab| tab.editor.navigation_id);
        }
        if view == ReviewView::Changes {
            mode.queue.dirty = true;
        }
        self.sc_graph_focused = history;
        self.source_control_input_mode = false;
        self.sc_context_active = false;
        self.context_menu_active = false;
        self.terminal_panel_focused = false;
        self.search_input_focused = false;
        self.active_pane = ActivePane::Explorer;
        if view == ReviewView::Files {
            self.show_explorer_view();
        } else {
            self.show_source_control_sidebar();
        }
    }

    pub(crate) fn review_browse_waiting(&self) -> bool {
        matches!(
            self.review_view(),
            Some(ReviewView::Files | ReviewView::History)
        ) && self.review_mode.as_ref().is_some_and(|mode| {
            self.tabs
                .get(self.active_tab)
                .map(|tab| tab.editor.navigation_id)
                == mode.section_anchor
                && self.active_pane == ActivePane::Explorer
        })
    }

    pub(crate) fn protect_editor_preview(&self, id: u64) -> bool {
        self.in_review_mode()
            && self
                .review_mode
                .as_ref()
                .is_some_and(|mode| mode.editor_previews.contains(&id))
    }

    pub(crate) fn record_review_browser_preview(&mut self, id: u64) {
        if self.in_review_mode()
            && let Some(mode) = &mut self.review_mode
        {
            mode.browser_previews.push(id);
        }
    }

    pub(crate) fn cycle_review_view(&mut self, backwards: bool) {
        let Some(view) = self.review_view() else {
            return;
        };
        let next = match (view, backwards) {
            (ReviewView::Changes, false) | (ReviewView::History, true) => ReviewView::Files,
            (ReviewView::Files, false) | (ReviewView::Changes, true) => ReviewView::History,
            (ReviewView::History, false) | (ReviewView::Files, true) => ReviewView::Changes,
        };
        self.select_review_view(next);
    }

    pub(crate) fn is_review_diff_preview(&self, kind: TabKind) -> bool {
        self.review_mode
            .as_ref()
            .is_some_and(|mode| mode.diff_preview == Some(kind))
    }

    pub(crate) fn keep_review_diff_open(&mut self, kind: TabKind) {
        if let Some(mode) = &mut self.review_mode
            && mode.diff_preview == Some(kind)
        {
            mode.diff_preview = None;
        }
    }

    fn replaceable_review_diff(&self, kind: TabKind) -> Option<(TabKind, u64)> {
        let (group, index) = self.tab_kind_location(kind)?;
        let tab = if group == self.active_group {
            &self.tabs[index]
        } else {
            &self.groups[group].tabs[index]
        };
        (!tab.pinned && self.group_in_current_desk(group))
            .then_some((kind, tab.editor.navigation_id))
    }

    pub(crate) fn close_review_diff(&mut self) {
        let slot = self
            .review_mode
            .as_mut()
            .and_then(|mode| mode.diff_preview.take());
        if let Some((_, id)) = slot.and_then(|kind| self.replaceable_review_diff(kind)) {
            self.force_close_tab_view(id);
        }
    }

    pub(crate) fn open_review_diff(
        &mut self,
        path: &Path,
        deleted: bool,
        staged: bool,
        repository: &Path,
    ) -> Option<TabKind> {
        let slot = self.review_mode.as_ref()?.diff_preview;
        let previous = slot.and_then(|kind| self.replaceable_review_diff(kind));
        let replace = self.open_review_preview_diff(
            path,
            deleted,
            staged,
            repository,
            previous.map(|(kind, _)| kind),
        );
        let kind = self.tabs.get(self.active_tab)?.kind;
        if replace {
            if let Some((old, id)) = previous
                && old != kind
            {
                self.force_close_tab_view(id);
            }
            if let Some(mode) = &mut self.review_mode {
                mode.diff_preview = Some(kind);
            }
        }
        Some(kind)
    }

    pub(crate) fn prepare_review_patch(&mut self) {
        if !self.in_change_review() || !self.should_render_diff_for_active_editor() {
            return;
        }
        let mode = self.review_mode.as_mut().unwrap();
        self.diff_mode = DiffMode::Inline;
        if self.diff_render_cache.context_lines.is_none() {
            mode.patch.full = Some(self.diff_render_cache.clone());
        }
        let Some(full) = &mode.patch.full else {
            return;
        };
        let compact = self.diff_render_cache.context_lines.is_some();
        if mode.patch.full_file == compact {
            self.diff_render_cache = if let Some(lines) = mode.patch.context_lines() {
                Arc::new(full.with_expanded_context(lines, None, &[]))
            } else {
                full.clone()
            };
            self.diff_inline_scroll = Default::default();
        }
    }

    pub(crate) fn expand_review_gap(
        &mut self,
        layout_id: u64,
        aligned_row: usize,
        expansion: ContextExpansion,
    ) {
        let cache = &self.diff_render_cache;
        // The queue may have refreshed or switched versions since the last paint.
        if cache.layout_id != layout_id || !self.should_render_diff_for_active_editor() {
            return;
        }
        let Some(full) = self
            .review_mode
            .as_ref()
            .and_then(|mode| mode.patch.full.as_ref())
        else {
            return;
        };
        let (Some(lines), Some(gap)) = (cache.context_lines, cache.context_gap(aligned_row)) else {
            return;
        };
        let mut expanded = cache.expanded_context.clone();
        expansion.apply(&mut expanded, gap);
        self.diff_render_cache = Arc::new(full.with_expanded_context(lines, None, &expanded));

        // A visible gap can only insert rows at or below the viewport's top.
        // Keep that visual row even when the gap itself was the scroll anchor.
        let mut scroll = std::mem::take(&mut self.diff_inline_scroll);
        let top = scroll.row;
        let cache = self.diff_render_cache.clone();
        if let Some(editor) = self.editor_mut() {
            scroll.layout(cache, editor);
            scroll.row = top.min(scroll.max_row());
            scroll.sync_editor(editor);
            editor.diff_display_rows = None;
        }
        self.diff_inline_scroll = scroll;
    }
}
