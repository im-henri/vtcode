use crate::app::{ActivePane, App, SidebarView, TabKind};
use ratatui::layout::Rect;
use std::path::Path;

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
        });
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
        let Some(mode) = self.review_mode.as_mut() else {
            return;
        };
        let history = view == ReviewView::History;
        mode.history = history;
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

    pub(crate) fn open_review_diff(
        &mut self,
        path: &Path,
        deleted: bool,
        staged: bool,
        repository: &Path,
    ) -> Option<TabKind> {
        let slot = self.review_mode.as_ref()?.diff_preview;
        let previous = slot.and_then(|kind| self.replaceable_review_diff(kind));
        let replace = self.open_source_control_preview_diff(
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
}
