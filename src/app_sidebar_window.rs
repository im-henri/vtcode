//! The sidebar in its own terminal window. It stays the main window's sidebar:
//! both windows present one desk, and `active_pane` decides which has focus.
use ratatui::layout::Rect;

use crate::{
    app::{ActivePane, App, SplitDirection},
    tab_windows::{Request, WindowId},
    ui_modal::Kind,
};

pub(crate) const COMMAND: &str = "toggle_sidebar_window";

/// Confirmations about sidebar rows need this much room to stay beside them.
const DIALOG_SIZE: (u16, u16) = (44, 14);

#[derive(Default)]
pub(crate) struct SidebarWindow {
    /// The connected window, only for the workspace that the main window shows.
    pub id: Option<WindowId>,
    /// Input and hit areas currently belong to the sidebar's window.
    pub focused: bool,
    pub size: (u16, u16),
    /// Undocks the sidebar, or docks it when it has its own window.
    pub button: Option<Rect>,
    return_focus: Option<ReturnFocus>,
}

/// What had the keyboard in the main window before the sidebar took it.
#[derive(Clone, Copy)]
struct ReturnFocus {
    pane: ActivePane,
    terminal: bool,
    find: bool,
}

/// The editors' areas are cells of the main window. They stay valid for
/// layout work, but must not be hit by the pointer in the sidebar's window.
pub(crate) struct EditorHits {
    active_group: usize,
    groups: Vec<[Option<Rect>; 8]>,
    active: [Option<Rect>; 8],
    shared: [Option<Rect>; 13],
    scopes: [Option<Rect>; 2],
    scroll_areas: Vec<Rect>,
    dividers: Vec<(Rect, Vec<usize>, usize, SplitDirection, Rect)>,
}

impl App {
    pub(crate) fn sidebar_undocked(&self) -> bool {
        self.sidebar_window.id.is_some()
    }

    pub(crate) fn request_sidebar_window(&mut self) {
        self.tab_window_request = Some(Request::ToggleSidebar);
    }

    /// Follow the window manager's state. An undocked sidebar has no hidden
    /// state: closing its window is what puts it away.
    pub(crate) fn set_sidebar_window(&mut self, id: Option<WindowId>, focused: bool) {
        self.sidebar_window.id = id;
        self.sidebar_window.focused = id.is_some() && focused;
        if id.is_some() {
            self.show_explorer = true;
        } else {
            self.sidebar_window.return_focus = None;
        }
    }

    /// Whether the focused view lives in the sidebar's window.
    pub(crate) fn sidebar_window_wants_focus(&self) -> bool {
        self.sidebar_undocked()
            && self.detached_window_id().is_none()
            && self.active_pane == ActivePane::Explorer
            && !self.terminal_panel_focused
            && !(self.search_active && self.search_input_focused)
            && !self.popup_needs_main_window()
    }

    /// Pickers and large dialogs open over the editor, even from the sidebar.
    pub(crate) fn popup_needs_main_window(&self) -> bool {
        let size = self.sidebar_window.size;
        let fits = size.0 >= DIALOG_SIZE.0 && size.1 >= DIALOG_SIZE.1;
        crate::ui_modal::active(self).is_some_and(|kind| {
            !(fits
                && matches!(
                    kind,
                    Kind::Delete
                        | Kind::Move
                        | Kind::Discard
                        | Kind::StageAllCommit
                        | Kind::GitOperationTarget
                        | Kind::GitOperationConfirm
                ))
        }) || crate::ui_quick_picker::active(self).is_some()
            || crate::ui_service_prompt::open_id(self).is_some()
            || self.status_details.open
            || self.change_dir_active
            || self.desks.popup.mode.is_some()
            || self.workspaces.popup.open
            || self.menu_active
            || self.tab_context_active
            || self.settings_active
            || self.shortcuts_active
            || self.shortcut_editor.is_some()
            || self.call_hierarchy_active
            || self.type_hierarchy_active
            || (self.vim.enabled
                && (self.vim.mode == crate::vim::Mode::Cmdline
                    || self
                        .vim
                        .message
                        .as_ref()
                        .is_some_and(|message| !message.lines.is_empty())))
    }

    /// Give the sidebar's window the keyboard, as clicking the docked sidebar does.
    pub(crate) fn focus_undocked_sidebar(&mut self) {
        let find = self.search_active && self.search_input_focused;
        if self.active_pane != ActivePane::Explorer || self.terminal_panel_focused || find {
            self.sidebar_window.return_focus = Some(ReturnFocus {
                pane: self.active_pane,
                terminal: self.terminal_panel_focused,
                find,
            });
        }
        self.active_pane = ActivePane::Explorer;
        self.terminal_panel_focused = false;
        self.search_input_focused = false;
    }

    /// Return the keyboard to whatever last had it in the main window.
    pub(crate) fn leave_undocked_sidebar(&mut self) {
        let previous = self.sidebar_window.return_focus.take();
        if self.active_pane != ActivePane::Explorer || self.terminal_panel_focused {
            return;
        }
        let Some(previous) = previous.filter(|previous| {
            previous.pane != ActivePane::Explorer
                && (previous.pane != ActivePane::Panel || self.show_panel)
                && (previous.pane != ActivePane::Chat || self.chat.visible)
        }) else {
            self.active_pane = ActivePane::Editor;
            return;
        };
        self.active_pane = previous.pane;
        self.terminal_panel_focused = previous.terminal;
        self.search_input_focused = previous.find && self.search_active;
    }

    /// Ctrl+B: an undocked sidebar is always visible, so move the focus instead.
    pub(crate) fn toggle_undocked_sidebar_focus(&mut self) {
        if self.active_pane == ActivePane::Explorer && !self.terminal_panel_focused {
            self.leave_undocked_sidebar();
        } else {
            self.focus_undocked_sidebar();
        }
    }

    /// Pointer gestures and hover belong to one terminal's cells.
    pub(crate) fn leave_window_surface(&mut self) {
        self.clear_drag_states();
        self.text_input_drag = None;
        self.drag_start_pos = None;
        self.middle_drag_start = None;
        self.drag_has_moved = false;
        self.wheel_scroll = None;
        self.chord_pending = false;
        self.shortcut_chord_prefix = None;
        self.clear_transient_editor_state();
        self.reset_hover_states();
        (self.mouse_col, self.mouse_row) = (u16::MAX, u16::MAX);
    }

    /// Choosing the other window dismisses menus, like clicking outside them.
    pub(crate) fn dismiss_window_popups(&mut self) {
        self.context_menu_active = false;
        self.context_menu_inner = None;
        self.context_menu_button_drag = None;
        self.explorer_context_active = false;
        self.sc_context_active = false;
        self.close_tab_context_menu();
        self.text_input_context_menu = None;
        self.menu_active = false;
        self.menu_open = false;
        self.breadcrumb_dropdown_active = false;
        self.shortcuts_active = false;
        self.desks.popup = Default::default();
        if self.workspaces.popup.open {
            crate::ui_workspaces::dismiss(self);
        }
        if self.palette.active {
            self.close_palette();
        }
        self.quick_open_active = false;
        self.symbol_list_active = false;
        self.git_branch_picker_active = false;
        self.locations.active = false;
    }

    pub(crate) fn take_editor_hits(&mut self) -> EditorHits {
        EditorHits {
            active_group: self.active_group,
            groups: self
                .groups
                .iter_mut()
                .map(|group| {
                    [
                        group.code_area.take(),
                        group.tab_bar_area.take(),
                        group.editor_area.take(),
                        group.minimap_area.take(),
                        group.gutter_area.take(),
                        group.scrollbar_area.take(),
                        group.h_scrollbar_area.take(),
                        group.breadcrumb_area.take(),
                    ]
                })
                .collect(),
            active: self.active_group_areas().map(Option::take),
            shared: self.shared_editor_areas().map(Option::take),
            scopes: std::mem::take(&mut self.settings_scope_areas),
            scroll_areas: std::mem::take(&mut self.settings_scroll_areas),
            dividers: std::mem::take(&mut self.split_dividers),
        }
    }

    /// An action can close, split or switch groups. The areas then wait for
    /// the main window's next frame, which any such change schedules.
    pub(crate) fn restore_editor_hits(&mut self, hits: EditorHits) {
        if hits.groups.len() == self.groups.len() && hits.active_group == self.active_group {
            for (group, areas) in self.groups.iter_mut().zip(hits.groups) {
                [
                    group.code_area,
                    group.tab_bar_area,
                    group.editor_area,
                    group.minimap_area,
                    group.gutter_area,
                    group.scrollbar_area,
                    group.h_scrollbar_area,
                    group.breadcrumb_area,
                ] = areas;
            }
            for (target, area) in self.active_group_areas().into_iter().zip(hits.active) {
                *target = area;
            }
            self.split_dividers = hits.dividers;
        }
        for (target, area) in self.shared_editor_areas().into_iter().zip(hits.shared) {
            *target = area;
        }
        self.settings_scope_areas = hits.scopes;
        self.settings_scroll_areas = hits.scroll_areas;
    }

    fn active_group_areas(&mut self) -> [&mut Option<Rect>; 8] {
        [
            &mut self.code_area,
            &mut self.tab_bar_area,
            &mut self.editor_area,
            &mut self.minimap_area,
            &mut self.gutter_area,
            &mut self.scrollbar_area,
            &mut self.h_scrollbar_area,
            &mut self.breadcrumb_area,
        ]
    }

    fn shared_editor_areas(&mut self) -> [&mut Option<Rect>; 13] {
        [
            &mut self.breadcrumb_markdown_preview_area,
            &mut self.diff_nav_prev_area,
            &mut self.diff_nav_next_area,
            &mut self.diff_layout_toggle_area,
            &mut self.diff_split_area,
            &mut self.diff_divider_area,
            &mut self.diff_left_code_area,
            &mut self.diff_left_h_scrollbar_area,
            &mut self.settings_category_area,
            &mut self.settings_category_picker_area,
            &mut self.settings_json_area,
            &mut self.settings_clear_search_area,
            &mut self.settings_dropdown_area,
        ]
    }
}
