use crate::app::{App, TerminalDock};
use crossterm::event::KeyModifiers;

fn docked_terminal_at(app: &App, col: u16, row: u16) -> Option<usize> {
    if app.show_terminal_sidebar
        && app.terminal_sidebar_area.is_some_and(|area| {
            col >= area.x
                && col < area.x + area.width
                && row >= area.y
                && row < area.y + area.height
        })
    {
        return app.active_terminal_in_dock(TerminalDock::Right);
    }
    None
}

/// Wheel input belongs to the strip under the pointer, including unfocused
/// panes. Manual movement must survive the active-tab reveal on the next frame.
fn scroll_tabs_at(app: &mut App, col: u16, row: u16, down: bool, switch: bool) -> bool {
    let point = (col, row).into();
    let mut target = app
        .tab_bar_area
        .filter(|area| area.contains(point))
        .map(|area| (app.active_group, area));
    if target.is_none() && app.split_active() {
        target = app.groups.iter().enumerate().find_map(|(index, group)| {
            if index == app.active_group || group.desk != app.desks.active {
                return None;
            }
            group
                .tab_bar_area
                .filter(|area| area.contains(point))
                .map(|area| (index, area))
        });
    }
    let Some((index, area)) = target else {
        return false;
    };
    if !switch {
        let distance = app.scroll_speed.max(1).min(isize::MAX as usize) as isize;
        crate::ui_chrome_tabs::scroll_strip_by(
            app,
            area,
            index,
            if down { distance } else { -distance },
        );
    } else if index == app.active_group {
        if !app.tabs.is_empty() {
            app.active_tab = if down {
                (app.active_tab + 1) % app.tabs.len()
            } else if app.active_tab == 0 {
                app.tabs.len() - 1
            } else {
                app.active_tab - 1
            };
            app.validate_diff_state_for_active_tab();
            app.tab_scroll_manual_anchor = None;
            app.ensure_active_tab_visible();
        }
    } else if let Some(group) = app.groups.get_mut(index)
        && !group.tabs.is_empty()
    {
        group.active_tab = if down {
            (group.active_tab + 1) % group.tabs.len()
        } else if group.active_tab == 0 {
            group.tabs.len() - 1
        } else {
            group.active_tab - 1
        };
        crate::ui_chrome_tabs::reveal_strip_tab(app, area, index);
    }
    true
}

/// Settings panes register their rendered content even when another group has
/// keyboard focus. Wheel input belongs to the visible pane under the pointer.
fn scroll_settings_at(app: &mut App, col: u16, row: u16, down: bool) -> bool {
    if app.settings_scroll_areas.is_empty() {
        return false;
    }
    let point = (col, row).into();
    if app.settings_dropdown_open
        && let Some(area) = app
            .settings_dropdown_area
            .filter(|area| area.contains(point))
    {
        app.settings_dropdown_scroll = if down {
            let max = app
                .settings_dropdown_options
                .len()
                .saturating_sub(area.height as usize);
            app.settings_dropdown_scroll.saturating_add(3).min(max)
        } else {
            app.settings_dropdown_scroll.saturating_sub(3)
        };
        return true;
    }
    if let Some(area) = app
        .settings_category_area
        .filter(|area| area.contains(point))
    {
        let max = app
            .settings_category_visual_rows()
            .len()
            .saturating_sub(area.height as usize);
        app.settings_category_scroll = if down {
            app.settings_category_scroll.saturating_add(3).min(max)
        } else {
            app.settings_category_scroll.saturating_sub(3)
        };
        return true;
    }
    let Some(area) = app
        .settings_scroll_areas
        .iter()
        .find(|area| area.contains(point))
        .copied()
    else {
        return false;
    };
    let max = app
        .settings_line_layout(area.width.saturating_sub(3) as usize)
        .max_scroll(area.height as usize);
    app.settings_editor_scroll = if down {
        app.settings_editor_scroll.saturating_add(app.scroll_speed)
    } else {
        app.settings_editor_scroll.saturating_sub(app.scroll_speed)
    }
    .min(max);
    true
}

fn inactive_split_at(app: &App, col: u16, row: u16) -> Option<usize> {
    if !app.split_active() {
        return None;
    }
    app.groups.iter().enumerate().find_map(|(index, group)| {
        if index == app.active_group || group.desk != app.desks.active {
            return None;
        }
        let code = group.code_area?;
        let area = group.editor_area.unwrap_or(code);
        (col >= area.x && col < area.right() && row >= code.y && row < code.bottom())
            .then_some(index)
    })
}

fn scroll_split_editor_at(app: &mut App, col: u16, row: u16, delta: isize) -> bool {
    let Some(index) = inactive_split_at(app, col, row) else {
        return false;
    };
    let group = &mut app.groups[index];
    if let Some(tab) = group.tabs.get_mut(group.active_tab) {
        crate::smooth_scroll::scroll_rows(app.wheel_scroll.as_mut(), tab, None, delta);
    }
    true
}

fn scroll_editor_horizontally_at(
    app: &mut App,
    col: u16,
    row: u16,
    delta: isize,
    respect_word_wrap: bool,
) {
    let (editor, max_width) = if let Some(index) = inactive_split_at(app, col, row) {
        let group = &mut app.groups[index];
        let Some(tab) = group.tabs.get_mut(group.active_tab) else {
            return;
        };
        let editor = &mut tab.editor;
        editor.refresh_document();
        let max_width = editor.viewport_max_line_width;
        (editor, max_width)
    } else {
        let max_width = app.cached_max_line_width;
        let Some(editor) = app.editor_mut() else {
            return;
        };
        (editor, max_width)
    };
    if respect_word_wrap && editor.word_wrap {
        return;
    }
    let scroll = editor.horizontal_scroll.saturating_add_signed(delta);
    editor.horizontal_scroll = if delta > 0 {
        scroll.min(max_width.saturating_sub(editor.viewport_width))
    } else {
        scroll
    };
}

fn scroll_active_editor(app: &mut App, delta: isize) {
    let row_diff = app.row_diff_active();
    if row_diff {
        // A fallback outside the rendered diff scrolls the source position.
        app.cancel_wheel_scroll();
    }
    if let Some(tab) = app.tabs.get_mut(app.active_tab) {
        let driver = if row_diff {
            None
        } else {
            app.wheel_scroll.as_mut()
        };
        crate::smooth_scroll::scroll_rows(driver, tab, None, delta);
    }
}

/// Handle scroll-up events in the main editor view.
pub(crate) fn handle_scroll_up(app: &mut App, col: u16, row: u16, modifiers: KeyModifiers) {
    let shift_scroll = modifiers.contains(KeyModifiers::SHIFT);
    let spd = app.scroll_speed;
    // Change directory dialog scroll (mouse-first modal behavior)
    if app.change_dir_active {
        app.scroll_folder_browser(col, row, true);
        return;
    }
    if scroll_settings_at(app, col, row, false) {
        return;
    }
    if crate::ui_source_control::scroll(app, col, row, false) {
        return;
    }
    if scroll_tabs_at(app, col, row, false, shift_scroll) {
        return;
    }
    if app.handle_extension_view_scroll_input(col, row, -1, modifiers, "vertical") {
        return;
    }
    if app.scroll_markdown_preview_at(col, row, -(spd as isize)) {
        return;
    }
    if shift_scroll {
        app.cancel_wheel_scroll();
    }
    if app.scroll_diff_at(
        col,
        row,
        shift_scroll,
        if shift_scroll { -6 } else { -(spd as isize) },
    ) {
        return;
    }
    if shift_scroll {
        // Shift+ScrollUp = scroll left
        if crate::ui_chrome::scroll_explorer_horizontal_at(app, col, row, -6) {
            return;
        }
        scroll_editor_horizontally_at(app, col, row, -6, true);
        return;
    }
    if let Some(exp_area) = app.explorer_area {
        if col >= exp_area.x
            && col < exp_area.x + exp_area.width
            && row >= exp_area.y
            && row < exp_area.y + exp_area.height
        {
            if app.sidebar_view == crate::app::SidebarView::Settings {
                if app.settings_selected > 0 {
                    app.settings_selected -= 1;
                }
            } else if app.sidebar_view == crate::app::SidebarView::Search {
                let results_y = crate::ui_search_panel::search_results_start_y(app, exp_area);
                if row >= results_y {
                    app.global_search_scroll = app.global_search_scroll.saturating_sub(spd);
                }
            } else if app.sidebar_view == crate::app::SidebarView::Extensions {
                app.extensions_scroll = app.extensions_scroll.saturating_sub(spd);
            } else if !crate::ui_chrome::scroll_open_editors(app, exp_area, row, false) {
                app.explorer.scroll_up(spd);
            }
            return;
        }
    }
    if scroll_split_editor_at(app, col, row, -(spd as isize)) {
        return;
    }
    // Terminal dock scrollback (scroll up)
    if let Some(index) = docked_terminal_at(app, col, row) {
        if let Some(ref mut pty) = app.terminals[index].terminal_pty {
            pty.scroll_up(spd);
        }
        return;
    }
    scroll_active_editor(app, -(spd as isize));
}

/// Handle scroll-down events in the main editor view.
pub(crate) fn handle_scroll_down(app: &mut App, col: u16, row: u16, modifiers: KeyModifiers) {
    let shift_scroll = modifiers.contains(KeyModifiers::SHIFT);
    let spd = app.scroll_speed;
    // Change directory dialog scroll (mouse-first modal behavior)
    if app.change_dir_active {
        app.scroll_folder_browser(col, row, false);
        return;
    }
    if scroll_settings_at(app, col, row, true) {
        return;
    }
    if crate::ui_source_control::scroll(app, col, row, true) {
        return;
    }
    if scroll_tabs_at(app, col, row, true, shift_scroll) {
        return;
    }
    if app.handle_extension_view_scroll_input(col, row, 1, modifiers, "vertical") {
        return;
    }
    if app.scroll_markdown_preview_at(col, row, spd as isize) {
        return;
    }
    if shift_scroll {
        app.cancel_wheel_scroll();
    }
    if app.scroll_diff_at(
        col,
        row,
        shift_scroll,
        if shift_scroll { 6 } else { spd as isize },
    ) {
        return;
    }
    if shift_scroll {
        // Shift+ScrollDown = scroll right
        if crate::ui_chrome::scroll_explorer_horizontal_at(app, col, row, 6) {
            return;
        }
        scroll_editor_horizontally_at(app, col, row, 6, true);
        return;
    }
    if let Some(exp_area) = app.explorer_area {
        if col >= exp_area.x
            && col < exp_area.x + exp_area.width
            && row >= exp_area.y
            && row < exp_area.y + exp_area.height
        {
            if app.sidebar_view == crate::app::SidebarView::Settings {
                let items_count = app.settings_items().len();
                if app.settings_selected < items_count.saturating_sub(1) {
                    app.settings_selected += 1;
                }
            } else if app.sidebar_view == crate::app::SidebarView::Search {
                let results_y = crate::ui_search_panel::search_results_start_y(app, exp_area);
                if row >= results_y {
                    app.global_search_scroll = app.global_search_scroll.saturating_add(spd);
                }
            } else if app.sidebar_view == crate::app::SidebarView::Extensions {
                let max = crate::ui_extensions::max_scroll(
                    &crate::ui_extensions::items(app),
                    app.ext_sidebar.list_area.height,
                );
                app.extensions_scroll = app.extensions_scroll.saturating_add(spd).min(max);
            } else if !crate::ui_chrome::scroll_open_editors(app, exp_area, row, true) {
                app.explorer.scroll_down(spd);
            }
            return;
        }
    }
    if scroll_split_editor_at(app, col, row, spd as isize) {
        return;
    }
    // Terminal dock scrollback (scroll down)
    if let Some(index) = docked_terminal_at(app, col, row) {
        if let Some(ref mut pty) = app.terminals[index].terminal_pty {
            pty.scroll_down(spd);
        }
        return;
    }
    scroll_active_editor(app, spd as isize);
}

/// Handle scroll-left events.
pub(crate) fn handle_scroll_left(app: &mut App, col: u16, row: u16, modifiers: KeyModifiers) {
    if scroll_tabs_at(
        app,
        col,
        row,
        false,
        modifiers.contains(KeyModifiers::SHIFT),
    ) {
        return;
    }
    if crate::ui_chrome::scroll_explorer_horizontal_at(app, col, row, -6) {
        return;
    }
    if app.handle_extension_view_scroll_input(col, row, -1, modifiers, "horizontal") {
        return;
    }
    if app.scroll_diff_at(col, row, true, -6) {
        return;
    }
    scroll_editor_horizontally_at(app, col, row, -6, false);
}

/// Handle scroll-right events.
pub(crate) fn handle_scroll_right(app: &mut App, col: u16, row: u16, modifiers: KeyModifiers) {
    if scroll_tabs_at(app, col, row, true, modifiers.contains(KeyModifiers::SHIFT)) {
        return;
    }
    if crate::ui_chrome::scroll_explorer_horizontal_at(app, col, row, 6) {
        return;
    }
    if app.handle_extension_view_scroll_input(col, row, 1, modifiers, "horizontal") {
        return;
    }
    if app.scroll_diff_at(col, row, true, 6) {
        return;
    }
    scroll_editor_horizontally_at(app, col, row, 6, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, GitFileChange, GlobalSearchResult, SidebarView, Tab};
    use crate::editor::Editor;
    use crossterm::event::KeyModifiers;
    use std::path::PathBuf;

    fn make_app() -> App {
        let mut app = App::new(PathBuf::from("."));
        app.tabs = vec![
            Tab::new_file(Editor::new()),
            Tab::new_file(Editor::new()),
            Tab::new_file(Editor::new()),
        ];
        app.active_tab = 0;
        app.scroll_speed = 3;
        app
    }

    // --- Editor scroll up/down ---

    #[test]
    fn scroll_up_decrements_editor_scroll_offset() {
        let mut app = make_app();
        app.editor_mut().unwrap().scroll_offset = 10;
        handle_scroll_up(&mut app, 50, 10, KeyModifiers::NONE);
        assert!(app.editor().unwrap().scroll_offset < 10);
    }

    #[test]
    fn scroll_down_increments_editor_scroll_offset() {
        let mut app = make_app();
        app.editor_mut().unwrap().scroll_offset = 0;
        app.editor_mut().unwrap().rope = ropey::Rope::from_str(&"line\n".repeat(100));
        handle_scroll_down(&mut app, 50, 10, KeyModifiers::NONE);
        assert!(app.editor().unwrap().scroll_offset > 0);
    }

    #[test]
    fn scroll_up_at_zero_stays_zero() {
        let mut app = make_app();
        app.editor_mut().unwrap().scroll_offset = 0;
        handle_scroll_up(&mut app, 50, 10, KeyModifiers::NONE);
        assert_eq!(app.editor().unwrap().scroll_offset, 0);
    }

    // --- Shift+scroll = horizontal ---

    #[test]
    fn shift_scroll_up_scrolls_left() {
        let mut app = make_app();
        app.editor_mut().unwrap().horizontal_scroll = 20;
        handle_scroll_up(&mut app, 50, 10, KeyModifiers::SHIFT);
        assert!(app.editor().unwrap().horizontal_scroll < 20);
    }

    #[test]
    fn shift_scroll_down_scrolls_right() {
        let mut app = make_app();
        app.cached_max_line_width = 200;
        app.editor_mut().unwrap().horizontal_scroll = 0;
        handle_scroll_down(&mut app, 50, 10, KeyModifiers::SHIFT);
        assert!(app.editor().unwrap().horizontal_scroll > 0);
    }

    #[test]
    fn horizontal_wheel_scrolls_the_split_under_the_pointer() {
        use crate::app::TabDropZone;
        use crossterm::event::{MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = App::test_new();
        app.tabs = vec![Tab::new_file(Editor::test_with_text(&"a".repeat(200)))];
        app.show_explorer = false;
        app.show_activity_bar = false;
        app.show_panel = false;
        app.show_minimap = false;
        app.open_tab_in_split(
            Tab::new_file(Editor::test_with_text(&"b".repeat(90))),
            TabDropZone::Right,
        );
        app.open_tab_in_split(
            Tab::new_file(Editor::test_with_text(&"c".repeat(120))),
            TabDropZone::Bottom,
        );
        app.switch_group(0);
        let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        app.cached_max_line_width = 200;
        app.editor_mut().unwrap().horizontal_scroll = 10;

        for (index, line_width, right, left, modifiers) in [
            (
                1,
                90,
                MouseEventKind::ScrollDown,
                MouseEventKind::ScrollUp,
                KeyModifiers::SHIFT,
            ),
            (
                2,
                120,
                MouseEventKind::ScrollRight,
                MouseEventKind::ScrollLeft,
                KeyModifiers::NONE,
            ),
        ] {
            let group = &mut app.groups[index];
            let code = group.code_area.unwrap();
            let editor = &mut group.tabs[group.active_tab].editor;
            let max_scroll = line_width - editor.viewport_width;
            editor.horizontal_scroll = max_scroll - 2;
            let other = 3 - index;
            let other_tab = app.groups[other].active_tab;
            let other_scroll = app.groups[other].tabs[other_tab].editor.horizontal_scroll;

            for (kind, expected) in [(right, max_scroll), (left, max_scroll - 6)] {
                crate::mouse::handle_mouse(
                    &mut app,
                    MouseEvent {
                        kind,
                        column: code.x + 2,
                        row: code.y + 1,
                        modifiers,
                    },
                );
                let group = &app.groups[index];
                let editor = &group.tabs[group.active_tab].editor;
                assert_eq!(editor.horizontal_scroll, expected);
                assert_eq!(editor.scroll_offset, 0);
                assert_eq!(
                    app.groups[other].tabs[other_tab].editor.horizontal_scroll,
                    other_scroll
                );
                assert_eq!(app.active_group, 0);
                assert_eq!(app.editor().unwrap().horizontal_scroll, 10);
            }
        }
    }

    // --- Tab bar scroll ---

    #[test]
    fn scroll_up_on_tab_bar_moves_columns_and_survives_active_tab_reveal() {
        let mut app = make_app();
        let area = ratatui::layout::Rect::new(0, 0, 20, 1);
        app.tab_bar_area = Some(area);
        crate::ui_chrome_tabs::scroll_strip_by(&mut app, area, 0, 10);
        handle_scroll_up(&mut app, 10, 0, KeyModifiers::NONE);
        assert_eq!(app.tab_strip_scroll.unwrap().columns, 7);
        app.ensure_active_tab_visible();
        assert_eq!(app.tab_strip_scroll.unwrap().columns, 7);
        assert_eq!(app.active_tab, 0);
    }

    #[test]
    fn scroll_down_on_tab_bar_moves_columns_without_switching_tabs() {
        let mut app = make_app();
        app.tab_bar_area = Some(ratatui::layout::Rect::new(0, 0, 20, 1));
        handle_scroll_down(&mut app, 10, 0, KeyModifiers::NONE);
        assert_eq!(app.tab_strip_scroll.unwrap().columns, 3);
        assert_eq!(app.active_tab, 0);
    }

    #[test]
    fn shift_scroll_up_on_tab_bar_switches_to_prev_tab() {
        let mut app = make_app();
        app.tab_bar_area = Some(ratatui::layout::Rect::new(0, 0, 200, 1));
        app.active_tab = 1;
        handle_scroll_up(&mut app, 10, 0, KeyModifiers::SHIFT);
        assert_eq!(app.active_tab, 0);
    }

    #[test]
    fn shift_scroll_down_on_tab_bar_switches_to_next_tab() {
        let mut app = make_app();
        app.tab_bar_area = Some(ratatui::layout::Rect::new(0, 0, 200, 1));
        app.active_tab = 0;
        handle_scroll_down(&mut app, 10, 0, KeyModifiers::SHIFT);
        assert_eq!(app.active_tab, 1);
    }

    #[test]
    fn shift_scroll_up_on_tab_bar_wraps_around() {
        let mut app = make_app();
        app.tab_bar_area = Some(ratatui::layout::Rect::new(0, 0, 200, 1));
        app.active_tab = 0;
        handle_scroll_up(&mut app, 10, 0, KeyModifiers::SHIFT);
        assert_eq!(app.active_tab, 2); // wraps to last tab
    }

    #[test]
    fn shift_scroll_down_on_tab_bar_wraps_around() {
        let mut app = make_app();
        app.tab_bar_area = Some(ratatui::layout::Rect::new(0, 0, 200, 1));
        app.active_tab = 2;
        handle_scroll_down(&mut app, 10, 0, KeyModifiers::SHIFT);
        assert_eq!(app.active_tab, 0); // wraps to first tab
    }

    // --- Horizontal scroll left/right ---

    #[test]
    fn scroll_left_decrements_horizontal_scroll() {
        let mut app = make_app();
        app.editor_mut().unwrap().horizontal_scroll = 20;
        handle_scroll_left(&mut app, 50, 10, KeyModifiers::NONE);
        assert_eq!(app.editor().unwrap().horizontal_scroll, 14); // 20 - 6
    }

    #[test]
    fn scroll_right_increments_horizontal_scroll() {
        let mut app = make_app();
        app.cached_max_line_width = 200;
        app.editor_mut().unwrap().horizontal_scroll = 0;
        handle_scroll_right(&mut app, 50, 10, KeyModifiers::NONE);
        assert_eq!(app.editor().unwrap().horizontal_scroll, 6);
    }

    #[test]
    fn scroll_left_at_zero_stays_zero() {
        let mut app = make_app();
        app.editor_mut().unwrap().horizontal_scroll = 0;
        handle_scroll_left(&mut app, 50, 10, KeyModifiers::NONE);
        assert_eq!(app.editor().unwrap().horizontal_scroll, 0);
    }

    #[test]
    fn scroll_right_clamps_to_max_width() {
        let mut app = make_app();
        app.cached_max_line_width = 85;
        app.editor_mut().unwrap().viewport_width = 80;
        app.editor_mut().unwrap().horizontal_scroll = 2;
        handle_scroll_right(&mut app, 50, 10, KeyModifiers::NONE);
        assert_eq!(app.editor().unwrap().horizontal_scroll, 5); // max = 85-80=5
    }

    // --- Shift+horizontal scroll on tab bar cycles tabs ---

    #[test]
    fn shift_scroll_left_on_tab_bar_switches_to_prev_tab() {
        let mut app = make_app();
        app.tab_bar_area = Some(ratatui::layout::Rect::new(0, 0, 200, 1));
        app.active_tab = 2;
        handle_scroll_left(&mut app, 10, 0, KeyModifiers::SHIFT);
        assert_eq!(app.active_tab, 1);
    }

    #[test]
    fn shift_scroll_right_on_tab_bar_switches_to_next_tab() {
        let mut app = make_app();
        app.tab_bar_area = Some(ratatui::layout::Rect::new(0, 0, 200, 1));
        app.active_tab = 0;
        handle_scroll_right(&mut app, 10, 0, KeyModifiers::SHIFT);
        assert_eq!(app.active_tab, 1);
    }

    // --- Settings scroll ---

    fn settings_split_app(zone: crate::app::TabDropZone) -> App {
        let mut app = make_app();
        app.tabs = vec![Tab::new_file(Editor::test_with_text(&"line\n".repeat(200)))];
        app.show_explorer = false;
        app.show_activity_bar = false;
        app.show_panel = false;
        app.show_minimap = false;
        app.open_settings_tab();
        app.settings_category_selected = 2;
        app.ensure_settings_selection_visible();
        app.create_split_group_at(app.active_tab, zone);
        app.switch_group(0);
        app
    }

    fn wheel(app: &mut App, down: bool, col: u16, row: u16) {
        crate::mouse::handle_mouse(
            app,
            crossterm::event::MouseEvent {
                kind: if down {
                    crossterm::event::MouseEventKind::ScrollDown
                } else {
                    crossterm::event::MouseEventKind::ScrollUp
                },
                column: col,
                row,
                modifiers: KeyModifiers::NONE,
            },
        );
    }

    #[test]
    fn settings_split_scrolls_without_taking_focus() {
        use crate::app::{ActivePane, TabDropZone};
        use ratatui::{Terminal, backend::TestBackend};
        for (zone, name) in [
            (TabDropZone::Left, "left"),
            (TabDropZone::Right, "right"),
            (TabDropZone::Top, "top"),
            (TabDropZone::Bottom, "bottom"),
        ] {
            for width in [90, 160] {
                for focus in [ActivePane::Editor, ActivePane::Explorer] {
                    let mut app = settings_split_app(zone);
                    app.active_pane = focus;
                    app.show_explorer = focus == ActivePane::Explorer;
                    let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
                    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
                    assert!(!app.settings_editor_active);
                    let pane = app.groups[1].editor_area.unwrap();
                    let (col, row) = (pane.right() - 8, pane.bottom() - 3);
                    let editor_scroll = app.editor().unwrap().scroll_offset;
                    wheel(&mut app, true, col, row);
                    assert_eq!(
                        app.settings_editor_scroll, app.scroll_speed,
                        "Settings must scroll under the pointer: {name}, width {width}, focus {focus:?}"
                    );
                    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
                    wheel(&mut app, false, col, row);
                    assert_eq!(app.settings_editor_scroll, 0);
                    assert_eq!(app.active_group, 0);
                    assert_eq!(app.active_tab, 0);
                    assert_eq!(app.active_pane, focus);
                    assert_eq!(app.editor().unwrap().scroll_offset, editor_scroll);
                    assert!(!app.settings_editor_active);
                }
            }
        }
    }

    #[test]
    fn settings_scroll_targets_follow_resizing_and_disappear_with_the_view() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = settings_split_app(crate::app::TabDropZone::Right);
        let mut terminal = Terminal::new(TestBackend::new(90, 40)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let old_pane = app.groups[1].editor_area.unwrap();
        let (old_col, row) = (old_pane.right() - 8, old_pane.bottom() - 3);
        wheel(&mut app, true, old_col, row);
        let settings_scroll = app.settings_editor_scroll;

        terminal.backend_mut().resize(200, 40);
        terminal.autoresize().unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        assert_eq!(app.settings_scroll_areas.len(), 1);
        // The old location now belongs to the file pane.
        wheel(&mut app, true, old_col, row);
        assert_eq!(app.settings_editor_scroll, settings_scroll);
        assert!(app.editor().unwrap().scroll_offset > 0);
        let pane = app.groups[1].editor_area.unwrap();
        let col = pane.right() - 8;
        wheel(&mut app, true, col, row);
        assert_eq!(
            app.settings_editor_scroll,
            settings_scroll + app.scroll_speed
        );

        app.groups[1]
            .tabs
            .push(Tab::new_file(Editor::test_with_text(&"line\n".repeat(200))));
        app.groups[1].active_tab = 1;
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        assert!(app.settings_scroll_areas.is_empty());
        let settings_scroll = app.settings_editor_scroll;
        wheel(&mut app, true, col, row);
        assert_eq!(app.settings_editor_scroll, settings_scroll);
        assert!(app.groups[1].tabs[1].editor.scroll_offset > 0);
        assert_eq!(app.active_group, 0);
    }

    #[test]
    fn unfocused_settings_dropdown_scrolls_before_the_settings_page() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = settings_split_app(crate::app::TabDropZone::Right);
        app.switch_group(1);
        app.settings_category_selected = App::settings_categories().len() - 1;
        app.open_settings_category_dropdown();
        app.switch_group(0);
        let mut terminal = Terminal::new(TestBackend::new(90, 12)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        assert!(!app.settings_editor_active);
        let menu = app.settings_dropdown_area.unwrap();
        let before = app.settings_dropdown_scroll;
        assert!(before > 0);
        let page_scroll = app.settings_editor_scroll;
        wheel(&mut app, false, menu.x, menu.y);
        assert!(app.settings_dropdown_scroll < before);
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        wheel(&mut app, true, menu.x, menu.y);
        assert_eq!(app.settings_dropdown_scroll, before);
        assert_eq!(app.settings_editor_scroll, page_scroll);
        assert_eq!(app.active_group, 0);
        assert_eq!(app.active_pane, crate::app::ActivePane::Editor);
    }

    #[test]
    fn scroll_up_on_settings_decrements_settings_scroll() {
        let mut app = make_app();
        app.settings_editor_active = true;
        app.settings_scroll_areas
            .push(ratatui::layout::Rect::new(0, 0, 40, 30));
        app.settings_editor_scroll = 10;
        handle_scroll_up(&mut app, 5, 5, KeyModifiers::NONE);
        assert!(app.settings_editor_scroll < 10);
    }

    #[test]
    fn scroll_down_on_settings_increments_settings_scroll() {
        let mut app = make_app();
        app.settings_editor_active = true;
        app.settings_scroll_areas
            .push(ratatui::layout::Rect::new(0, 0, 40, 30));
        app.settings_editor_scroll = 0;
        handle_scroll_down(&mut app, 5, 5, KeyModifiers::NONE);
        assert!(app.settings_editor_scroll > 0);
    }

    // --- Explorer sidebar scroll ---

    #[test]
    fn scroll_up_on_explorer_with_settings_sidebar_decrements_selected() {
        let mut app = make_app();
        app.explorer_area = Some(ratatui::layout::Rect::new(0, 0, 40, 30));
        app.sidebar_view = SidebarView::Settings;
        app.settings_selected = 3;
        handle_scroll_up(&mut app, 5, 5, KeyModifiers::NONE);
        assert_eq!(app.settings_selected, 2);
    }

    fn search_results(count: usize) -> Vec<GlobalSearchResult> {
        (0..count)
            .map(|idx| GlobalSearchResult {
                file_path: PathBuf::from("src/main.rs"),
                line_num: idx + 1,
                line_text: format!("match {idx}").into(),
                col_start: 0,
                col_end: 5,
                context_before: None,
                context_after: None,
            })
            .collect()
    }

    #[test]
    fn wheel_down_scrolls_search_results_without_moving_selection() {
        let mut app = make_app();
        app.explorer_area = Some(ratatui::layout::Rect::new(0, 0, 40, 30));
        app.sidebar_view = SidebarView::Search;
        app.global_search_results = search_results(20).into();
        app.global_search_selected = 4;
        app.global_search_scroll = 2;

        handle_scroll_down(&mut app, 5, 12, KeyModifiers::NONE);

        assert_eq!(app.global_search_scroll, 5);
        assert_eq!(app.global_search_selected, 4);
    }

    #[test]
    fn wheel_up_scrolls_search_results_without_moving_selection() {
        let mut app = make_app();
        app.explorer_area = Some(ratatui::layout::Rect::new(0, 0, 40, 30));
        app.sidebar_view = SidebarView::Search;
        app.global_search_results = search_results(20).into();
        app.global_search_selected = 10;
        app.global_search_scroll = 7;

        handle_scroll_up(&mut app, 5, 12, KeyModifiers::NONE);

        assert_eq!(app.global_search_scroll, 4);
        assert_eq!(app.global_search_selected, 10);
    }

    #[test]
    fn wheel_over_search_fields_does_not_scroll_results() {
        let mut app = make_app();
        app.explorer_area = Some(ratatui::layout::Rect::new(0, 0, 40, 30));
        app.sidebar_view = SidebarView::Search;
        app.global_search_scroll = 6;

        handle_scroll_down(&mut app, 5, 3, KeyModifiers::NONE);

        assert_eq!(app.global_search_scroll, 6);
    }

    fn source_control_changes(count: usize) -> Vec<GitFileChange> {
        (0..count)
            .map(|index| GitFileChange {
                directory: false,
                original_path: None,
                path: format!("src/file_{index}.rs"),
                status: 'M',
                staged: false,
            })
            .collect()
    }

    #[test]
    fn wheel_down_does_not_scroll_source_control_files_that_fit() {
        let mut app = make_app();
        app.explorer_area = Some(ratatui::layout::Rect::new(0, 0, 40, 12));
        app.sidebar_view = SidebarView::SourceControl;
        app.source_control_repository_state = crate::app::SourceControlRepositoryState::Available;
        app.sc_graph_collapsed = true;
        app.source_control_files = source_control_changes(2);

        handle_scroll_down(&mut app, 5, 7, KeyModifiers::NONE);

        assert_eq!(app.source_control_scroll, 0);
    }

    #[test]
    fn wheel_down_scrolls_overflowing_source_control_files() {
        let mut app = make_app();
        app.explorer_area = Some(ratatui::layout::Rect::new(0, 0, 40, 12));
        app.sidebar_view = SidebarView::SourceControl;
        app.source_control_repository_state = crate::app::SourceControlRepositoryState::Available;
        app.sc_graph_collapsed = true;
        app.source_control_files = source_control_changes(10);

        handle_scroll_down(&mut app, 5, 7, KeyModifiers::NONE);

        assert_eq!(app.source_control_scroll, app.scroll_speed);
    }

    #[test]
    fn scroll_up_moves_wrapped_rows_immediately() {
        let mut app = make_app();
        let editor = app.editor_mut().unwrap();
        editor.rope = ropey::Rope::from_str(&"abcdefghij\n".repeat(100));
        editor.word_wrap = true;
        editor.viewport_width = 4;
        editor.set_wrap_scroll_offset(10);
        handle_scroll_up(&mut app, 50, 10, KeyModifiers::NONE);
        let editor = app.editor().unwrap();
        assert_eq!(editor.wrap_scroll_offset, 7);
        assert_eq!(editor.scroll_offset, 2);
    }

    #[test]
    fn scroll_down_moves_wrapped_rows_immediately() {
        let mut app = make_app();
        let editor = app.editor_mut().unwrap();
        editor.rope = ropey::Rope::from_str(&"abcdefghij\n".repeat(100));
        editor.word_wrap = true;
        editor.viewport_width = 4;
        handle_scroll_down(&mut app, 50, 10, KeyModifiers::NONE);
        let editor = app.editor().unwrap();
        assert_eq!(editor.wrap_scroll_offset, 3);
        assert_eq!(editor.scroll_offset, 1);
    }
}
