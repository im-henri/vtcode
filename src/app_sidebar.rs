use crossterm::event::{MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

use crate::app::{ActivePane, App, ContextMenuItem, SidebarView};
use crate::ui_chrome::{
    ACTIVITY_SETTINGS_INDEX, CUSTOM_ACTIVITY_INDEX, TOP_ACTIVITY_ICONS, activity_overflow_button,
};

pub(crate) const DEFAULT_AUTO_HIDE_ANIMATION_MS: u64 = 180;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

const ACTIVITY_MENU_ITEMS: [(&str, &str); 6] = [
    ("Explorer", "activity_bar_explorer"),
    ("Search", "activity_bar_search"),
    ("Source Control", "activity_bar_source_control"),
    ("Remote", "activity_bar_remote"),
    ("Extensions", "activity_bar_extensions"),
    ("Settings", "activity_bar_settings"),
];
/// Menu rows for extensions share this ID and are told apart by position.
const ACTIVITY_EXTENSION_ID: &str = "activity_bar_custom";

pub(crate) fn activity_menu_index(id: &str) -> Option<usize> {
    ACTIVITY_MENU_ITEMS
        .iter()
        .position(|&(_, item_id)| item_id == id)
}

/// Hover visibility is transient; `show_explorer` remains the saved preference.
pub(crate) struct AutoHide {
    pub enabled: bool,
    pub animation_enabled: bool,
    pub animation_duration_ms: u64,
    pub edge: Option<Rect>,
    open_area: Option<Rect>,
    revealed: bool,
    pointer_inside: bool,
    slide: Slide,
}

impl Default for AutoHide {
    fn default() -> Self {
        Self {
            enabled: false,
            animation_enabled: true,
            animation_duration_ms: DEFAULT_AUTO_HIDE_ANIMATION_MS,
            edge: None,
            open_area: None,
            revealed: false,
            pointer_inside: false,
            slide: Slide::default(),
        }
    }
}

#[derive(Default)]
struct Slide {
    layout: Option<(u64, bool)>,
    visible: bool,
    fraction: f32,
    motion: Option<Motion>,
}

struct Motion {
    from: f32,
    duration: Duration,
    elapsed: Duration,
    last_frame: Option<Instant>,
}

impl Slide {
    fn paint(
        &mut self,
        layout: (u64, bool),
        visible: bool,
        duration: Option<Duration>,
        paused: bool,
        now: Instant,
    ) -> f32 {
        let target = if visible { 1.0 } else { 0.0 };
        let Some(duration) = duration.filter(|_| self.layout == Some(layout)) else {
            self.layout = Some(layout);
            self.visible = visible;
            self.fraction = target;
            self.motion = None;
            return self.fraction;
        };
        if self.visible != visible {
            self.visible = visible;
            // Reverse from the last presented width, with a shorter trip when close to the edge.
            let distance = (target - self.fraction).abs();
            self.motion = (distance > 0.0).then(|| Motion {
                from: self.fraction,
                duration: duration.mul_f32(distance).max(Duration::from_nanos(1)),
                elapsed: Duration::ZERO,
                last_frame: None,
            });
        }
        if let Some(motion) = &mut self.motion {
            if paused {
                motion.last_frame = None;
            } else {
                if let Some(previous) = motion.last_frame.replace(now) {
                    motion.elapsed += now.saturating_duration_since(previous);
                }
                if motion.elapsed >= motion.duration {
                    self.fraction = target;
                    self.motion = None;
                } else {
                    let t = motion.elapsed.as_secs_f32() / motion.duration.as_secs_f32();
                    let eased = t * t * (3.0 - 2.0 * t);
                    self.fraction = motion.from + (target - motion.from) * eased;
                }
            }
        }
        self.fraction
    }
}

impl App {
    pub(crate) fn sidebar_is_visible(&self) -> bool {
        self.detached_window_id().is_none()
            && self.show_explorer
            && (self.sidebar_undocked()
                || self.in_review_mode()
                || !self.sidebar_auto_hide.enabled
                || (!self.zen_mode
                    && (self.sidebar_auto_hide.revealed
                        || (self.active_pane == ActivePane::Explorer
                            && !self.docked_terminal_has_focus()))))
    }

    pub(crate) fn set_sidebar_auto_hide(&mut self, enabled: bool) {
        if self.sidebar_auto_hide.enabled != enabled {
            self.sidebar_auto_hide.enabled = enabled;
            self.sidebar_auto_hide.revealed = false;
            self.sidebar_auto_hide.pointer_inside = false;
        }
    }

    fn sidebar_can_animate(&self) -> bool {
        self.sidebar_auto_hide.enabled
            && self.sidebar_auto_hide.animation_enabled
            && self.show_explorer
            && !self.zen_mode
            && !self.in_review_mode()
            && !self.sidebar_undocked()
            && !self.resizing_explorer
            && self.detached_window_id().is_none()
    }

    pub(crate) fn sidebar_width_for_frame(
        &mut self,
        area: Rect,
        full_width: u16,
        now: Instant,
    ) -> u16 {
        if self.sidebar_undocked() {
            // Docking again starts from a settled layout, without a slide.
            self.sidebar_auto_hide.slide = Slide::default();
            self.sidebar_auto_hide.open_area = None;
            return 0;
        }
        let visible = !self.zen_mode && self.sidebar_is_visible();
        if self.in_review_mode() {
            return if visible { full_width } else { 0 };
        }
        if self.rendering_background_window {
            return if visible { full_width } else { 0 };
        }
        if !visible {
            self.sidebar_auto_hide.pointer_inside = false;
        }
        self.sidebar_auto_hide.open_area = (full_width > 0 && !area.is_empty()).then(|| {
            Rect::new(
                if self.sidebar_right {
                    area.right() - full_width
                } else {
                    area.x
                },
                area.y,
                full_width,
                area.height,
            )
        });
        let duration = (self.sidebar_can_animate() && full_width > 1 && !area.is_empty())
            .then(|| Duration::from_millis(self.sidebar_auto_hide.animation_duration_ms));
        let paused = duration.is_some() && self.sidebar_interaction_active();
        let fraction = self.sidebar_auto_hide.slide.paint(
            (self.desks.active, self.sidebar_right),
            visible,
            duration,
            paused,
            now,
        );
        (f32::from(full_width) * fraction).round() as u16
    }

    pub(crate) fn sidebar_animation_wait(&self, now: Instant) -> Option<Duration> {
        let motion = self.sidebar_auto_hide.slide.motion.as_ref()?;
        if !self.sidebar_can_animate() || self.sidebar_interaction_active() {
            return None;
        }
        let interval = FRAME_INTERVAL.min(motion.duration.saturating_sub(motion.elapsed));
        Some(motion.last_frame.map_or(Duration::ZERO, |last| {
            interval.saturating_sub(now.saturating_duration_since(last))
        }))
    }

    /// Zen mode hides a docked sidebar. An undocked one stays in use.
    pub(crate) fn sidebar_in_zen(&self) -> bool {
        self.zen_mode && !self.sidebar_undocked()
    }

    pub(crate) fn reveal_sidebar(&mut self) {
        self.show_explorer = true;
        if !self.in_review_mode() {
            self.sidebar_auto_hide.revealed = true;
        }
    }

    pub(crate) fn show_explorer_view(&mut self) {
        let returning_from_search = self.sidebar_view == SidebarView::Search;
        self.sidebar_view = SidebarView::Explorer;
        self.activity_bar_selected = 0;
        self.global_search_active = false;
        self.reveal_sidebar();
        if returning_from_search {
            self.reveal_active_file_in_explorer();
        }
    }

    pub(crate) fn activate_activity_item(&mut self, index: usize) {
        if index == 2 {
            self.toggle_source_control_view();
            return;
        }
        if index == ACTIVITY_SETTINGS_INDEX {
            self.execute_palette_command("settings");
            return;
        }
        let view = match index {
            0 => SidebarView::Explorer,
            1 => SidebarView::Search,
            3 => SidebarView::Remote,
            4 => SidebarView::Extensions,
            _ if self
                .extension_activity_buttons()
                .iter()
                .any(|button| button.index == index) =>
            {
                SidebarView::Custom
            }
            _ => return,
        };
        let same_extension =
            view != SidebarView::Custom || index == self.active_extension_activity();
        self.activity_bar_selected = index;
        if view != SidebarView::Search {
            self.global_search_active = false;
        }
        let search_focused = self.global_search_active
            && self.active_pane == ActivePane::Explorer
            && self.search_focus_field == 0;
        if self.sidebar_is_visible()
            && self.sidebar_view == view
            && same_extension
            && (view != SidebarView::Search || search_focused)
        {
            if self.sidebar_undocked() {
                return;
            }
            self.show_explorer = false;
            if matches!(view, SidebarView::Search | SidebarView::Custom) {
                self.global_search_active = false;
                self.active_pane = ActivePane::Editor;
            }
            return;
        }

        match view {
            SidebarView::Explorer => return self.show_explorer_view(),
            SidebarView::Search => self.focus_global_search(),
            SidebarView::Remote => self.open_remote_sidebar(),
            SidebarView::Extensions => self.open_extensions_sidebar(),
            SidebarView::Custom => self.open_extension_sidebar(index - CUSTOM_ACTIVITY_INDEX),
            SidebarView::Settings | SidebarView::SourceControl => unreachable!(),
        }
        if self.show_explorer {
            self.reveal_sidebar();
        }
    }

    pub(crate) fn open_activity_overflow(&mut self) {
        let Some((button, hidden)) = activity_overflow_button(self) else {
            return;
        };
        // Align titles after the widest short name, up to three cells.
        let cells = hidden
            .iter()
            .filter(|&&index| index >= CUSTOM_ACTIVITY_INDEX)
            .map(|&index| self.extension_activity_icon(index).width())
            .max()
            .unwrap_or(1);
        self.context_menu_items = hidden
            .into_iter()
            .map(|index| {
                let (label, id) = ACTIVITY_MENU_ITEMS.get(index).copied().unwrap_or_else(|| {
                    (self.extension_activity_title(index), ACTIVITY_EXTENSION_ID)
                });
                let icon = TOP_ACTIVITY_ICONS
                    .get(index)
                    .copied()
                    .unwrap_or_else(|| self.extension_activity_icon(index));
                let gap = " ".repeat(cells + 2 - icon.width());
                ContextMenuItem {
                    label: format!("{icon}{gap}{label}"),
                    shortcut: String::new(),
                    id,
                    separator_after: false,
                }
            })
            .collect();
        self.context_menu_pos = self.activity_overflow_anchor(button);
        self.context_menu_inner = None;
        self.context_menu_selected = 0;
        self.context_menu_scroll = 0;
        self.context_menu_active = true;
        crate::mouse_overlay::capture_context_menu_button(self, button);
    }

    /// Drop below the top bar, and open beside the left one.
    fn activity_overflow_anchor(&self, button: Rect) -> (u16, u16) {
        match self.activity_bar_position {
            crate::settings::ActivityBarPosition::Top => (button.x, button.bottom()),
            crate::settings::ActivityBarPosition::Left => (button.right(), button.y),
        }
    }

    /// The bar item behind the selected row of the overflow menu.
    pub(crate) fn selected_activity_menu_item(&self, id: &str) -> Option<usize> {
        if id != ACTIVITY_EXTENSION_ID {
            return activity_menu_index(id);
        }
        let (_, hidden) = activity_overflow_button(self)?;
        hidden.get(self.context_menu_selected).copied()
    }

    pub(crate) fn activity_overflow_menu_open(&self) -> bool {
        self.context_menu_active
            && self.context_menu_items.first().is_some_and(|item| {
                item.id == ACTIVITY_EXTENSION_ID || activity_menu_index(item.id).is_some()
            })
    }

    pub(crate) fn dismiss_moved_activity_overflow(&mut self) {
        if self.activity_overflow_menu_open()
            && activity_overflow_button(self).is_none_or(|(button, hidden)| {
                self.context_menu_pos != self.activity_overflow_anchor(button)
                    || self.context_menu_items.len() != hidden.len()
            })
        {
            self.context_menu_active = false;
            self.context_menu_inner = None;
            self.context_menu_button_drag = None;
        }
    }

    /// Hover reveals without taking keyboard focus. Leaving a focused sidebar
    /// returns focus to the editor once gestures and popups release the pointer.
    pub(crate) fn update_sidebar_auto_hide(&mut self, mouse: MouseEvent) -> bool {
        if !self.sidebar_auto_hide.enabled
            || self.detached_window_id().is_some()
            || self.zen_mode
            || self.in_review_mode()
            || self.sidebar_undocked()
            || !self.show_explorer
            || !matches!(
                mouse.kind,
                MouseEventKind::Moved | MouseEventKind::Down(_) | MouseEventKind::Up(_)
            )
            || self.sidebar_interaction_active()
        {
            return false;
        }
        let visible = self.sidebar_is_visible();
        let position = (mouse.column, mouse.row).into();
        let animating = self.sidebar_auto_hide.animation_enabled;
        let sidebar = if visible && animating {
            self.sidebar_auto_hide.open_area.or(self.explorer_area)
        } else {
            self.explorer_area.filter(|_| visible || animating)
        };
        // A tab-strip button can sit on the reveal edge. Hovering the button
        // should keep it under the pointer as the sidebar opens or closes.
        let over_sidebar_button = crate::ui_desks::visible_controls(self)
            .is_some_and(|controls| controls.sidebar_button_at(position).is_some());
        let inside = if over_sidebar_button {
            visible
        } else {
            self.sidebar_auto_hide
                .edge
                .is_some_and(|area| area.contains(position))
                || crate::ui::sidebar_window::button_at(self, mouse.column, mouse.row)
                || self
                    .activity_bar_area
                    .is_some_and(|area| area.contains(position))
                || sidebar.is_some_and(|area| area.contains(position))
        };
        let left_sidebar = self.sidebar_auto_hide.pointer_inside && !inside;
        self.sidebar_auto_hide.pointer_inside = inside;
        self.sidebar_auto_hide.revealed = inside;
        if left_sidebar
            && self.active_pane == ActivePane::Explorer
            && !self.docked_terminal_has_focus()
        {
            self.active_pane = ActivePane::Editor;
            if self.sidebar_view == SidebarView::Search {
                self.close_global_search();
            }
        }
        let changed = visible != self.sidebar_is_visible();
        if changed {
            self.reset_hover_states();
            self.mouse_hover_changed = true;
        }
        changed
    }

    fn sidebar_interaction_active(&self) -> bool {
        crate::ui_modal::active(self).is_some()
            || self.palette.active
            || self.quick_open_active
            || self.change_dir_active
            || self.symbol_list_active
            || self.git_branch_picker_active
            || self.menu_active
            || self.tab_context_active
            || self.explorer_context_active
            || self.sc_context_active
            || self.context_menu_active
            || crate::ui_logs::dropdown_open(self)
            || self.desks.popup.mode.is_some()
            || self.workspaces.popup.open
            || self.text_input_context_menu.is_some()
            || self.settings_dropdown_open
            || self.rename.active
            || self.text_input_drag.is_some()
            || self.drag_start_pos.is_some()
            || self.middle_drag_start.is_some()
            || self.dragging_tab.is_some()
            || self.dragging_terminal_tab.is_some()
            || self.dragging_explorer_path.is_some()
            || self.dragging_text
            || self.resizing_explorer
            || self.search_bar_layout.resizing
            || self.explorer_scrollbar_drag.is_some()
            || self.global_search_scroll_drag.is_some()
            || self.resizing_split
            || self.resizing_diff_split
            || self.resizing_panel
            || self.minimap_resize.dragging()
            || self.terminal_sidebar.dragging()
            || self.resizing_sc_graph
            || self.chat.resizing
    }
}

#[cfg(test)]
#[path = "app_sidebar_tests.rs"]
mod tests;
