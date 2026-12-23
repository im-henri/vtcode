//! Paint the undocked sidebar as the whole of its own window.
use crate::{app::App, settings::ActivityBarPosition};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::Style,
    widgets::{Block, Paragraph},
};

const BUTTON_WIDTH: u16 = 3;
/// Shorter icon columns need all of their rows.
const COLUMN_BUTTON_MIN_ROWS: u16 = 20;

pub(crate) fn button_at(app: &App, column: u16, row: u16) -> bool {
    app.sidebar_window
        .button
        .is_some_and(|area| area.contains((column, row).into()))
}

/// Take the right end of the docked sidebar's icon row, unless that would push
/// an icon into the overflow menu.
pub(super) fn split_header_button(app: &mut App, header: Rect) -> Rect {
    let Some(width) = header.width.checked_sub(BUTTON_WIDTH) else {
        return header;
    };
    let icons = Rect { width, ..header };
    let extensions = app.extension_activity_buttons();
    let shown = |area| {
        crate::ui_chrome::activity_layout(area, ActivityBarPosition::Top, &extensions)
            .regions
            .iter()
            .filter(|(button, _)| button.width >= BUTTON_WIDTH)
            .count()
    };
    if shown(icons) < shown(header) {
        return header;
    }
    app.sidebar_window.button = Some(Rect::new(icons.right(), header.y, BUTTON_WIDTH, 1));
    icons
}

/// Take the bottom row of the docked sidebar's icon column.
pub(super) fn split_column_button(app: &mut App, column: Rect) -> Rect {
    if column.height < COLUMN_BUTTON_MIN_ROWS {
        return column;
    }
    // The last cell of the column is its separator.
    app.sidebar_window.button = Some(Rect::new(
        column.x,
        column.bottom() - 1,
        column.width - 1,
        1,
    ));
    Rect {
        height: column.height - 1,
        ..column
    }
}

pub(super) fn draw_button(f: &mut Frame, app: &App) {
    let Some(button) = app.sidebar_window.button else {
        return;
    };
    let icon = if app.sidebar_undocked() { "↙" } else { "⧉" };
    f.render_widget(
        Paragraph::new(icon)
            .alignment(Alignment::Center)
            .style(app.colors.ui.toolbar_style(
                app.colors.ui.fg_activity,
                app.colors.bg_activitybar,
                button_at(app, app.mouse_col, app.mouse_row),
                false,
                false,
            )),
        button,
    );
}

/// Nothing of the main window can be hit while this window has the pointer.
fn clear_main_window_hits(app: &mut App) {
    app.workbench_body_area = None;
    app.menu_bar_area = None;
    app.status_bar_area = None;
    app.status_bar_items.clear();
    app.performance_area = None;
    app.sidebar_auto_hide.edge = None;
    app.split_dividers.clear();
    app.terminal_sidebar_area = None;
    app.terminal_sidebar.hide();
    app.terminal_sidebar_toggle_area = None;
    app.terminal_sidebar_plus_area = None;
    app.terminal_sidebar_tab_areas.clear();
    app.terminal_sidebar_close_areas.clear();
    crate::ui_panels::invalidate_layout(app);
    crate::ui_side_notice::hide_hits(app);
    if let Some(deletion) = &mut app.file_deletion {
        deletion.area = None;
        deletion.button = None;
    }
}

pub(super) fn draw(f: &mut Frame, app: &mut App) {
    app.avoid_duplicate_source_control_sidebar();
    let area = f.area();
    app.explorer_area = None;
    app.activity_bar_area = None;
    app.sidebar_window.button = None;
    let review = app.in_review_mode();
    if review && let Some(mode) = &mut app.review_mode {
        mode.sidebar_header = None;
        mode.queue_area = None;
        mode.actions.clear();
    }
    if !app.rendering_background_window {
        clear_main_window_hits(app);
        if review {
            app.sync_review_queue();
        }
    }
    f.render_widget(
        Block::default().style(Style::default().bg(app.colors.bg_sidebar)),
        area,
    );
    if area.width < 2 || area.height == 0 {
        return;
    }

    // Zen mode clears the main window. The sidebar keeps its usual controls.
    let show_activity = match app.zen_pre_state {
        Some((.., activity_bar)) if app.zen_mode => activity_bar,
        _ => app.show_activity_bar,
    };
    let left_activity = show_activity
        && !review
        && app.activity_bar_position == ActivityBarPosition::Left
        && area.width > super::ACTIVITY_COLUMN_WIDTH + 12;
    let mut sidebar = area;
    if left_activity {
        let activity = Rect {
            width: super::ACTIVITY_COLUMN_WIDTH,
            ..area
        };
        app.activity_bar_area = Some(activity);
        super::draw_activity_column(f, app, activity);
        sidebar.x += activity.width;
        sidebar.width -= activity.width;
    }

    // The header row always has room for the button that docks the sidebar.
    let mut content = sidebar;
    if sidebar.height > 2 {
        content.y += 1;
        content.height -= 1;
        let header = Rect {
            height: 1,
            ..sidebar
        };
        f.render_widget(
            Block::default().style(Style::default().bg(app.colors.bg_activitybar)),
            header,
        );
        let button_width = BUTTON_WIDTH.min(header.width);
        let button = Rect::new(header.right() - button_width, header.y, button_width, 1);
        let row = Rect {
            width: header.width - button_width,
            ..header
        };
        if review {
            crate::ui_review_mode::draw_sidebar_header(f, app, row);
        } else if show_activity && app.activity_bar_position == ActivityBarPosition::Top {
            app.activity_bar_area = (!row.is_empty()).then_some(row);
            if !row.is_empty() {
                super::draw_static_chrome(f, app, row, super::ChromeRegion::Activity);
            }
        }
        app.sidebar_window.button = Some(button);
        draw_button(f, app);
    }

    app.explorer_area = Some(content);
    super::draw_sidebar_view(f, app, content);
    crate::ui_loading::draw_sidebar(f, app, content);
    // Views reserve the seam that separates a docked sidebar from the editor.
    // Here it is a plain margin.
    let seam = if app.sidebar_right {
        content.x
    } else {
        content.right() - 1
    };
    let buffer = f.buffer_mut();
    for y in content.y..content.bottom() {
        if let Some(cell) = buffer.cell_mut((seam, y)) {
            cell.set_char(' ');
            cell.set_bg(app.colors.bg_sidebar);
        }
    }
    super::apply_area_gradient(
        f,
        content,
        app.colors.bg_sidebar,
        app.colors.gradients.bg_sidebar,
    );
}

/// Popups that belong to sidebar rows. Everything larger opens in the main
/// window, see `App::popup_needs_main_window`.
pub(super) fn draw_overlays(f: &mut Frame, app: &mut App) {
    app.dismiss_moved_activity_overflow();
    if app.sidebar_view == crate::app::SidebarView::Search {
        crate::ui_search_controls::draw_tooltip(
            f,
            app,
            crate::ui_search_controls::SearchScope::Workspace,
        );
    }
    crate::ui_extensions::draw_tooltip(f, app);
    crate::ui_explorer_find::draw_tooltip(f, app);
    crate::ui_source_control::draw_action_tooltip(f, app);
    crate::ui_source_control::draw_file_tooltip(f, app);
    if app.context_menu_active {
        crate::ui_dialogs::draw_context_menu(f, app);
    }
    if app.explorer_context_active {
        crate::ui_dialogs::draw_explorer_context_menu(f, app);
    }
    if app.sc_context_active {
        crate::ui_dialogs::draw_source_control_context_menu(f, app);
    }
    super::draw_explorer_tooltip(f, app);
    super::draw_drag_feedback(f, app);
    draw_button_hint(f, app);
    app.logs.finish_frame(app.background.wake_handle());
    // Names the activity icon under the pointer.
    crate::ui_status::draw_overlays(f, app);
    crate::vim::ui::place_caret(f, app);
    crate::ui_modal::draw_active(f, app);
    app.draw_text_input_context_menu(f);
    crate::ui_loading::finish_frame(app, std::time::Instant::now());
    // Last, so nothing an extension draws can cover a trusted dialog.
    crate::ui_service_prompt::draw(f, app);
}

pub(super) fn draw_button_hint(f: &mut Frame, app: &App) {
    if crate::ui_modal::active(app).is_some()
        || app.context_menu_active
        || app.palette.active
        || app.menu_open
        || !button_at(app, app.mouse_col, app.mouse_row)
    {
        return;
    }
    let Some(button) = app.sidebar_window.button else {
        return;
    };
    let hint = if app.sidebar_undocked() {
        "Dock Sidebar"
    } else {
        "Undock Sidebar into New Window"
    };
    crate::ui_widgets::Tooltip::hover(vec![ratatui::text::Line::raw(hint)], &app.colors)
        .prefer_below()
        .render(f, button.x, button.y);
}
