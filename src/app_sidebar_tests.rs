use super::*;
use crate::app::{SidebarView, Tab};
use crate::editor::Editor;
use crate::text_input::TextInputId;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton};
use ratatui::{Terminal, backend::TestBackend};

fn fixture() -> App {
    let mut app = App::test_new();
    app.tabs = vec![Tab::new_file(Editor::test_with_text(
        "unchanged document\n",
    ))];
    app.active_tab = 0;
    app.active_pane = ActivePane::Editor;
    app.show_minimap = false;
    app.mouse_col = 80;
    app.mouse_row = 15;
    app
}

fn instant_fixture() -> App {
    let mut app = fixture();
    app.sidebar_auto_hide.animation_enabled = false;
    app
}

fn draw(app: &mut App) {
    let mut terminal = Terminal::new(TestBackend::new(140, 35)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn hover(app: &mut App, column: u16, row: u16) {
    crate::mouse::handle_mouse(app, mouse(MouseEventKind::Moved, column, row));
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    crate::input_keyboard::handle_keyboard_event(app, KeyEvent::new(code, modifiers));
}

fn click(app: &mut App, column: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        crate::mouse::handle_mouse(app, mouse(kind, column, row));
    }
}

#[test]
fn top_sidebar_toggle_beside_new_desk_reopens_the_same_view() {
    use crate::settings::ActivityBarPosition;
    use crate::ui_desks::{controls, visible_controls};

    for (sidebar_right, width) in [(false, 38), (true, 38), (false, 100), (true, 100)] {
        let mut app = fixture();
        app.sidebar_right = sidebar_right;
        app.sidebar_view = SidebarView::Remote;
        app.sync_activity_bar_selection();
        app.active_pane = ActivePane::Explorer;
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();

        for visible in [true, false, true] {
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            assert_eq!(app.explorer_area.is_some(), visible);
            assert_eq!(app.sidebar_view, SidebarView::Remote);
            let button = visible_controls(&app).unwrap().sidebar_toggle;
            let tab_bar = app.tab_bar_area.unwrap();
            let controls = controls(&app, tab_bar, app.desks.host);
            let new_desk = controls.new_desk;
            assert_eq!(button.right(), controls.sidebar_auto_hide.x);
            assert_eq!(controls.sidebar_auto_hide.right(), new_desk.x);
            let x = button.x + button.width / 2;
            let icon = match (visible, sidebar_right) {
                (false, _) => "◫",
                (true, false) => "◧",
                (true, true) => "◨",
            };
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(x, button.y)].symbol(), icon);
            assert_eq!(buffer[(new_desk.x + 1, button.y)].symbol(), "+");

            hover(&mut app, x, button.y);
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let tooltip: String = (0..width)
                .map(|x| terminal.backend().buffer()[(x, button.bottom())].symbol())
                .collect();
            assert!(tooltip.contains(if visible {
                "Hide Sidebar"
            } else {
                "Show Sidebar"
            }));
            click(&mut app, x, button.y);
            assert_eq!(app.sidebar_is_visible(), !visible);
            assert!(app.desks.popup.mode.is_none());
            assert_eq!(app.tabs.len(), 1);
        }

        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let new_desk = controls(&app, app.tab_bar_area.unwrap(), app.desks.host).new_desk;
        click(&mut app, new_desk.x + 1, new_desk.y);
        assert_eq!(app.desks.popup.mode, Some(crate::ui_desks::Mode::New));
        app.desks.popup = Default::default();
        app.activity_bar_position = ActivityBarPosition::Left;
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(visible_controls(&app).unwrap().sidebar_toggle.is_empty());
    }
}

#[test]
fn top_sidebar_toggle_stays_visible_in_the_active_compact_split() {
    let mut app = fixture();
    app.tabs
        .push(Tab::new_file(Editor::test_with_text("second document\n")));
    app.create_split_group_dir(1, crate::app::SplitDirection::Horizontal);
    app.switch_group(0);
    let mut terminal = Terminal::new(TestBackend::new(64, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.split_active());
    assert_eq!(app.desks.host, app.active_group);
    let toggle = crate::ui_desks::visible_controls(&app)
        .unwrap()
        .sidebar_toggle;
    assert_eq!(toggle.width, 1);
    assert_eq!(
        terminal.backend().buffer()[(toggle.x, toggle.y)].symbol(),
        "◧"
    );
    click(&mut app, toggle.x, toggle.y);
    assert!(!app.show_explorer);
}

#[test]
fn top_sidebar_toggle_can_open_an_auto_hidden_sidebar() {
    let mut app = instant_fixture();
    app.set_sidebar_auto_hide(true);
    draw(&mut app);
    assert!(!app.sidebar_is_visible());

    let button = crate::ui_desks::visible_controls(&app)
        .unwrap()
        .sidebar_toggle;
    assert_eq!(button.x, app.sidebar_auto_hide.edge.unwrap().x);
    hover(&mut app, button.x, button.y);
    assert!(!app.sidebar_is_visible());
    click(&mut app, button.x, button.y);
    assert!(app.sidebar_is_visible());
    draw(&mut app);

    let button = crate::ui_desks::visible_controls(&app)
        .unwrap()
        .sidebar_toggle;
    hover(&mut app, button.x, button.y);
    assert!(app.sidebar_is_visible());
    click(&mut app, button.x, button.y);
    assert!(!app.show_explorer);
}

#[test]
fn sidebar_auto_hide_button_toggles_the_preference_while_the_sidebar_is_open_or_hidden() {
    use crate::settings::ActivityBarPosition;
    use crate::ui_desks::visible_controls;

    for (position, right, width) in [
        (ActivityBarPosition::Top, false, 100),
        (ActivityBarPosition::Top, true, 38),
        (ActivityBarPosition::Left, false, 38),
    ] {
        let mut app = instant_fixture();
        app.activity_bar_position = position;
        app.sidebar_right = right;
        app.sidebar_view = SidebarView::Remote;
        // Enabling while the sidebar has focus should still hide it on leave.
        app.active_pane = ActivePane::Explorer;
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();

        for enabled in [false, true] {
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            assert_eq!(app.explorer_area.is_none(), enabled);
            let button = visible_controls(&app).unwrap().sidebar_auto_hide;
            assert!(!button.is_empty());
            let x = button.x + button.width / 2;
            assert_eq!(
                terminal.backend().buffer()[(x, button.y)].symbol(),
                if enabled { "⇔" } else { "↔" }
            );
            hover(&mut app, x, button.y);
            assert_eq!(app.sidebar_is_visible(), !enabled);
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let tooltip: String = (0..width)
                .map(|x| terminal.backend().buffer()[(x, button.bottom())].symbol())
                .collect();
            assert!(tooltip.contains(if enabled {
                "Disable Sidebar Auto-hide"
            } else {
                "Enable Sidebar Auto-hide"
            }));
            click(&mut app, x, button.y);
            assert_eq!(app.sidebar_auto_hide.enabled, !enabled);
            assert!(app.show_explorer);
            assert_eq!(app.sidebar_view, SidebarView::Remote);
            assert!(app.desks.popup.mode.is_none());

            let editor = app.code_area.unwrap();
            hover(&mut app, editor.x + editor.width / 2, editor.y + 2);
            assert_eq!(app.sidebar_is_visible(), enabled);
            assert_eq!(app.active_pane, ActivePane::Editor);
        }
    }
}

#[test]
fn sidebar_auto_hide_is_off_by_default_and_disabled_hover_preserves_layout() {
    let mut app = fixture();
    assert!(!app.sidebar_auto_hide.enabled);
    assert_eq!(app.current_settings().sidebar_auto_hide, Some(false));
    assert_eq!(
        app.current_settings().sidebar_auto_hide_animation,
        Some(true)
    );
    assert_eq!(
        app.current_settings()
            .sidebar_auto_hide_animation_duration_ms,
        Some(180)
    );
    draw(&mut app);
    let sidebar = app
        .explorer_area
        .expect("sidebar remains visible by default");
    let editor = app.code_area.unwrap();
    hover(&mut app, 0, sidebar.y + 2);
    hover(&mut app, editor.right() - 2, editor.y + 2);
    draw(&mut app);
    assert_eq!(app.explorer_area, Some(sidebar));
    assert_eq!(app.code_area, Some(editor));
}

#[test]
fn sidebar_hover_reveals_every_view_and_restores_editor_space_without_taking_focus() {
    for view in [
        SidebarView::Explorer,
        SidebarView::Search,
        SidebarView::SourceControl,
        SidebarView::Settings,
        SidebarView::Extensions,
        SidebarView::Remote,
    ] {
        for right in [false, true] {
            for activity_bar in [false, true] {
                let mut app = instant_fixture();
                app.sidebar_view = view;
                app.global_search_active = view == SidebarView::Search;
                app.sidebar_right = right;
                app.show_activity_bar = activity_bar;
                app.set_sidebar_auto_hide(true);
                draw(&mut app);
                assert!(app.explorer_area.is_none(), "initially hidden, {view:?}");
                let editor = app.code_area.unwrap();
                let edge = app.sidebar_auto_hide.edge.unwrap();
                hover(&mut app, edge.x, edge.y + 2);
                assert!(app.sidebar_is_visible(), "reveal {view:?}");
                assert_eq!(app.active_pane, ActivePane::Editor);
                draw(&mut app);
                let sidebar = app.explorer_area.expect("hover reveals sidebar");
                assert!(app.code_area.unwrap().width < editor.width);
                hover(&mut app, sidebar.x + sidebar.width / 2, sidebar.y + 2);
                assert!(app.sidebar_is_visible(), "keep open while entering it");
                let code = app.code_area.unwrap();
                hover(&mut app, code.x + code.width / 2, code.y + 2);
                draw(&mut app);
                assert!(app.explorer_area.is_none(), "hide after leaving, {view:?}");
                assert_eq!(app.code_area.unwrap().width, editor.width);
                assert!(
                    app.show_explorer,
                    "hover does not change the visibility preference"
                );
                assert!(app.build_session().show_explorer);
                assert_eq!(app.tabs[0].editor.rope.to_string(), "unchanged document\n");
                for field in [
                    TextInputId::GlobalSearch(0),
                    TextInputId::GlobalSearch(1),
                    TextInputId::GlobalSearch(2),
                    TextInputId::GlobalSearch(3),
                    TextInputId::ExtensionsFilter,
                ] {
                    assert!(app.text_input_area(field).is_none());
                }
            }
        }
    }
}

#[test]
fn activity_bar_reveals_sidebar_and_menu_and_status_edges_do_not() {
    let mut app = instant_fixture();
    app.activity_bar_position = crate::settings::ActivityBarPosition::Left;
    app.set_sidebar_auto_hide(true);
    draw(&mut app);
    let activity = app.activity_bar_area.unwrap();
    hover(&mut app, activity.x + 2, activity.y);
    draw(&mut app);
    assert!(app.explorer_area.is_some());
    let code = app.code_area.unwrap();
    hover(&mut app, code.right() - 2, code.y + 2);
    draw(&mut app);
    for row in [app.menu_bar_area.unwrap().y, app.status_bar_area.unwrap().y] {
        hover(&mut app, 0, row);
        assert!(!app.sidebar_is_visible());
    }
    assert_eq!(app.active_pane, ActivePane::Editor);
}

#[test]
fn top_activity_bar_follows_the_auto_hidden_sidebar() {
    let mut app = instant_fixture();
    app.set_sidebar_auto_hide(true);
    draw(&mut app);
    assert!(app.activity_bar_area.is_none());
    let editor_y = app.tab_bar_area.unwrap().y;

    let edge = app.sidebar_auto_hide.edge.unwrap();
    hover(&mut app, edge.x, edge.y + 1);
    draw(&mut app);
    let activity = app.activity_bar_area.unwrap();
    assert_eq!(activity.y, editor_y);
    hover(&mut app, activity.x + 2, activity.y);
    draw(&mut app);
    assert!(app.explorer_area.is_some());

    let editor = app.code_area.unwrap();
    hover(&mut app, editor.x + 5, editor.y);
    draw(&mut app);
    assert!(app.explorer_area.is_none());
    assert!(app.activity_bar_area.is_none());
    assert_eq!(app.tab_bar_area.unwrap().y, editor_y);
}

#[test]
fn keyboard_opened_sidebar_search_stays_focused_until_the_pointer_enters_and_leaves() {
    let mut app = instant_fixture();
    app.set_sidebar_auto_hide(true);
    app.focus_global_search();
    draw(&mut app);
    let code = app.code_area.unwrap();
    hover(&mut app, code.x + 10, code.y + 2);
    draw(&mut app);
    assert!(app.explorer_area.is_some());
    key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(app.global_search_query, "x");
    assert_eq!(app.tabs[0].editor.rope.to_string(), "unchanged document\n");
    let field = app.text_input_area(TextInputId::GlobalSearch(0)).unwrap();
    click(&mut app, field.x + 2, field.y);
    assert_eq!(
        app.focused_text_input_id(),
        Some(TextInputId::GlobalSearch(0))
    );
    hover(&mut app, code.x + 10, code.y + 2);
    draw(&mut app);
    assert!(app.explorer_area.is_none());
    assert_eq!(app.active_pane, ActivePane::Editor);
    assert!(app.focused_text_input_id().is_none());
    key(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    assert_eq!(app.global_search_query, "x");
    assert!(app.tabs[0].editor.rope.to_string().contains('y'));
    key(
        &mut app,
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    draw(&mut app);
    assert!(
        app.explorer_area.is_some(),
        "keyboard shortcut reveals Search again"
    );
    assert_eq!(
        app.focused_text_input_id(),
        Some(TextInputId::GlobalSearch(0))
    );
}

#[test]
fn clicked_explorer_hides_and_returns_focus_when_the_pointer_leaves() {
    fn finish_slide(app: &mut App) {
        draw(app);
        if let Some(motion) = &mut app.sidebar_auto_hide.slide.motion {
            motion.elapsed = motion.duration;
            motion.last_frame = None;
            draw(app);
        }
    }

    for (right, animated) in [(false, true), (true, false)] {
        let mut app = fixture();
        app.sidebar_right = right;
        app.show_open_editors = false;
        app.set_sidebar_auto_hide(true);
        app.sidebar_auto_hide.animation_enabled = animated;
        draw(&mut app);
        let edge = app.sidebar_auto_hide.edge.unwrap();
        hover(&mut app, edge.x, edge.y + 2);
        finish_slide(&mut app);
        let sidebar = app.explorer_area.unwrap();
        click(&mut app, sidebar.x + 3, sidebar.y);
        assert_eq!(app.active_pane, ActivePane::Explorer);
        hover(&mut app, sidebar.x + 4, sidebar.y);
        assert!(app.sidebar_is_visible());

        let editor = app.code_area.unwrap();
        hover(&mut app, editor.x + editor.width / 2, editor.y + 2);
        assert_eq!(app.active_pane, ActivePane::Editor);
        assert!(!app.sidebar_is_visible());
        if animated {
            draw(&mut app);
            assert!(app.sidebar_animation_wait(Instant::now()).is_some());
        }
        finish_slide(&mut app);
        assert!(app.explorer_area.is_none());
        assert!(app.show_explorer);
        hover(&mut app, edge.x, edge.y + 2);
        finish_slide(&mut app);
        assert!(app.explorer_area.is_some());
        assert_eq!(app.active_pane, ActivePane::Editor);
    }
}

#[test]
fn sidebar_context_menu_and_resize_keep_the_sidebar_stable() {
    let mut app = instant_fixture();
    app.set_sidebar_auto_hide(true);
    draw(&mut app);
    let edge = app.sidebar_auto_hide.edge.unwrap();
    hover(&mut app, edge.x, edge.y + 2);
    draw(&mut app);
    let sidebar = app.explorer_area.unwrap();
    let code = app.code_area.unwrap();
    app.open_explorer_workspace_context_menu(sidebar.x + 2, sidebar.y + 2);
    hover(&mut app, code.right() - 2, code.y + 2);
    draw(&mut app);
    assert_eq!(app.explorer_area, Some(sidebar));
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.explorer_context_active);
    app.resizing_explorer = true;
    hover(&mut app, code.right() - 2, code.y + 2);
    assert!(app.sidebar_is_visible());
    app.resizing_explorer = false;
    hover(&mut app, code.right() - 2, code.y + 2);
    draw(&mut app);
    assert!(app.explorer_area.is_none());
    app.open_palette();
    hover(&mut app, edge.x, edge.y + 2);
    assert!(!app.sidebar_is_visible(), "do not reveal behind a popup");
}

#[test]
fn hidden_source_control_does_not_keep_repository_hit_regions_over_the_editor() {
    let mut app = instant_fixture();
    app.sidebar_view = SidebarView::SourceControl;
    app.set_sidebar_auto_hide(true);
    app.reveal_sidebar();
    draw(&mut app);
    let sidebar = app.explorer_area.unwrap();
    let code = app.code_area.unwrap();
    // Repository headers keep a separate detail rectangle while rendered.
    app.repositories.detail_area = Some(sidebar);
    hover(&mut app, code.right() - 2, code.y + 2);
    draw(&mut app);
    assert!(app.explorer_area.is_none());
    assert!(app.source_control_detail_area().is_none());
    crate::mouse::handle_mouse(
        &mut app,
        mouse(
            MouseEventKind::Down(MouseButton::Right),
            sidebar.x + 10,
            sidebar.y + 8,
        ),
    );
    assert!(!app.sc_context_active);
    assert!(
        app.context_menu_active,
        "the editor owns the context menu after auto-hide"
    );
}

#[test]
fn sidebar_toggle_and_keyboard_focus_work_while_auto_hidden_and_manual_hiding_is_respected() {
    let mut app = instant_fixture();
    app.set_sidebar_auto_hide(true);
    draw(&mut app);
    let edge = app.sidebar_auto_hide.edge.unwrap();
    key(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL);
    draw(&mut app);
    assert!(
        app.explorer_area.is_some(),
        "Ctrl+B reveals an auto-hidden sidebar"
    );
    key(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL);
    hover(&mut app, edge.x, edge.y + 2);
    draw(&mut app);
    assert!(
        app.explorer_area.is_none(),
        "explicitly hidden stays hidden"
    );
    key(
        &mut app,
        KeyCode::Char('E'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    draw(&mut app);
    assert!(app.explorer_area.is_some());
    assert_eq!(app.active_pane, ActivePane::Explorer);
    app.set_sidebar_auto_hide(false);
    app.active_pane = ActivePane::Editor;
    let code = app.code_area.unwrap();
    hover(&mut app, code.right() - 2, code.y + 2);
    draw(&mut app);
    assert!(
        app.explorer_area.is_some(),
        "turning the option off restores normal visibility"
    );
}

#[test]
fn sidebar_auto_hide_opens_from_palette_and_the_view_menu_and_is_a_workbench_checkbox() {
    let mut app = fixture();
    assert_eq!(App::setting_field_kind("sidebar_auto_hide"), "checkbox");
    assert_eq!(App::settings_category_for_id("sidebar_auto_hide"), 2);
    assert_eq!(
        App::settings_section_for_id("sidebar_auto_hide"),
        Some("Layout")
    );
    for query in ["autohide", "auto hide", "sidebarAutoHide"] {
        app.settings_editor_search = query.into();
        let items = app.settings_items();
        assert!(
            app.settings_filtered_indices_with_items(0, &items)
                .iter()
                .any(|&index| items[index].2 == "sidebar_auto_hide"),
            "query={query}"
        );
    }
    app.open_palette();
    assert!(app.paste_into_focused_text_input("View: Toggle Sidebar Auto-hide"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!app.palette.active);
    assert!(app.sidebar_auto_hide.enabled);
    app.menu_active = true;
    app.menu_open = true;
    app.menu_selected = 3;
    let items = app.menu_items(3);
    app.menu_item_selected = items
        .iter()
        .position(|(_, id)| *id == "toggle_sidebar_auto_hide")
        .unwrap();
    assert!(items[app.menu_item_selected].0.starts_with('✓'));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!app.sidebar_auto_hide.enabled);
    assert!(!app.menu_active && !app.menu_open);
}

#[test]
fn sidebar_hover_layout_changes_request_a_redraw_even_for_repeated_pointer_coordinates() {
    let mut app = instant_fixture();
    app.set_sidebar_auto_hide(true);
    draw(&mut app);
    let edge = app.sidebar_auto_hide.edge.unwrap();
    let point = (edge.x, edge.y + 2);
    app.mouse_col = point.0;
    app.mouse_row = point.1;
    let (_sender, receiver) = std::sync::mpsc::channel();
    let mut pump = crate::app_event_loop::TerminalEventPump::from_receiver(receiver);
    assert!(crate::app_event_loop::handle_mouse_input(
        &mut app,
        &mut pump,
        mouse(MouseEventKind::Moved, point.0, point.1)
    ));
    draw(&mut app);
    assert!(app.explorer_area.is_some());
    let code = app.code_area.unwrap();
    app.mouse_col = code.right() - 2;
    app.mouse_row = code.y + 2;
    let event = mouse(MouseEventKind::Moved, app.mouse_col, app.mouse_row);
    assert!(crate::app_event_loop::handle_mouse_input(
        &mut app, &mut pump, event
    ));
    draw(&mut app);
    assert!(app.explorer_area.is_none());
}

#[test]
fn sidebar_auto_hide_respects_zen_and_small_viewports() {
    for (width, height) in [(40, 12), (16, 5), (3, 3), (1, 1)] {
        let mut app = fixture();
        app.set_sidebar_auto_hide(true);
        for zen in [false, true] {
            app.zen_mode = zen;
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            if let Some(edge) = app.sidebar_auto_hide.edge {
                hover(&mut app, edge.x, edge.y);
            }
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            if zen {
                assert!(app.explorer_area.is_none());
            }
        }
    }
}

#[test]
fn sidebar_animation_uses_the_configured_duration_and_pauses_during_gestures() {
    let mut app = fixture();
    app.set_sidebar_auto_hide(true);
    app.sidebar_auto_hide.animation_duration_ms = 400;
    let area = Rect::new(0, 0, 120, 25);
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    assert_eq!(app.sidebar_width_for_frame(area, 40, start), 0);
    assert_eq!(app.sidebar_animation_wait(start), None);

    app.reveal_sidebar();
    assert_eq!(app.sidebar_width_for_frame(area, 40, start), 0);
    assert_eq!(app.sidebar_animation_wait(start), Some(FRAME_INTERVAL));
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(200)), 20);
    app.drag_start_pos = Some((10, 5));
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(215)), 20);
    assert_eq!(app.sidebar_animation_wait(at(800)), None);
    app.drag_start_pos = None;
    assert_eq!(app.sidebar_animation_wait(at(800)), Some(Duration::ZERO));
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(800)), 20);
    assert!(app.sidebar_width_for_frame(area, 40, at(950)) < 40);
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(1000)), 40);
    assert_eq!(app.sidebar_animation_wait(at(1000)), None);

    app.set_sidebar_auto_hide(false);
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(1100)), 40);
    app.set_sidebar_auto_hide(true);
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(1100)), 40);
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(1300)), 20);
    app.sidebar_auto_hide.animation_enabled = false;
    assert_eq!(app.sidebar_width_for_frame(area, 40, at(1300)), 0);
    assert_eq!(app.sidebar_animation_wait(at(1300)), None);
}

#[test]
fn sidebar_slides_on_both_edges_and_reverses_without_jumping() {
    let advance = |app: &mut App, progress: f32| {
        let motion = app.sidebar_auto_hide.slide.motion.as_mut().unwrap();
        motion.elapsed = motion.duration.mul_f32(progress);
        motion.last_frame = None;
        draw(app);
    };
    for (view, right) in [
        (SidebarView::Explorer, false),
        (SidebarView::Search, true),
        (SidebarView::SourceControl, false),
        (SidebarView::Settings, true),
        (SidebarView::Extensions, false),
        (SidebarView::Remote, true),
    ] {
        let mut app = fixture();
        app.sidebar_right = right;
        app.sidebar_view = view;
        app.explorer_width = 40;
        app.set_sidebar_auto_hide(true);
        draw(&mut app);
        let editor = app.code_area.unwrap();
        let edge = app.sidebar_auto_hide.edge.unwrap();
        hover(&mut app, edge.x, edge.y + 2);
        draw(&mut app);
        advance(&mut app, 0.1);
        assert_eq!(app.explorer_area.unwrap().width, 1);
        let open = app.sidebar_auto_hide.open_area.unwrap();
        hover(&mut app, open.x + 20, open.y + 2);
        assert!(
            app.sidebar_is_visible(),
            "keep opening as the pointer enters {view:?}"
        );
        advance(&mut app, 0.5);
        let halfway = app.explorer_area.unwrap();
        assert_eq!(halfway.width, 20);
        assert!(app.code_area.unwrap().width < editor.width);

        let away = (editor.x + editor.width / 2, editor.y + 2);
        hover(&mut app, away.0, away.1);
        draw(&mut app);
        assert_eq!(app.explorer_area.unwrap().width, halfway.width);
        advance(&mut app, 0.5);
        let closing = app.explorer_area.unwrap();
        assert_eq!(closing.width, 10);
        hover(&mut app, closing.x + closing.width / 2, closing.y + 2);
        draw(&mut app);
        assert_eq!(app.explorer_area.unwrap().width, closing.width);
        advance(&mut app, 1.0);
        assert_eq!(app.explorer_area.unwrap().width, 40);

        hover(&mut app, away.0, away.1);
        draw(&mut app);
        advance(&mut app, 1.0);
        assert!(app.explorer_area.is_none());
        assert_eq!(app.code_area, Some(editor));
        assert_eq!(app.active_pane, ActivePane::Editor);
    }
}
