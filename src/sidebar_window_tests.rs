//! The undocked sidebar: focus, input routing, and hit areas in both windows.
use super::*;
use crate::{
    app::{ActivePane, SidebarView},
    editor::Editor,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use std::path::Path;

const SIDEBAR: WindowId = 7;
const MAIN_SIZE: (u16, u16) = (120, 36);
const SIDEBAR_SIZE: (u16, u16) = (48, 26);

struct Fixture {
    root: tempfile::TempDir,
    app: App,
    windows: Windows,
    main: Terminal<TestBackend>,
    side: Terminal<TestBackend>,
    // Dropping these disconnects the window.
    peer: Option<transport::Stream>,
    server: Option<std::thread::JoinHandle<io::Result<()>>>,
}

fn workbench(root: &Path) -> App {
    std::fs::create_dir(root.join("folder")).unwrap();
    for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
        std::fs::write(root.join(name), "one\ntwo\nthree\n".repeat(40)).unwrap();
    }
    let mut app = App::new(root.to_owned());
    app.terminal_has_focus = true;
    app.show_explorer = true;
    app.set_sidebar_auto_hide(false);
    app.sidebar_view = SidebarView::Explorer;
    let mut editor = Editor::test_with_text(&"some text in a line\n".repeat(200));
    editor.file_path = Some(root.join("alpha.txt"));
    app.tabs = vec![crate::app::Tab::new_file(editor)];
    app.active_pane = ActivePane::Editor;
    app.refresh_explorer_async();
    app.wait_for_background(Duration::from_secs(5), |app| {
        app.explorer.entries.len() >= 4
    });
    app
}

impl Fixture {
    fn docked() -> Self {
        let root = tempfile::tempdir().unwrap();
        let app = workbench(root.path());
        let windows = Windows::new(&app);
        Self {
            app,
            windows,
            root,
            main: Terminal::new(TestBackend::new(MAIN_SIZE.0, MAIN_SIZE.1)).unwrap(),
            side: Terminal::new(TestBackend::new(SIDEBAR_SIZE.0, SIDEBAR_SIZE.1)).unwrap(),
            peer: None,
            server: None,
        }
    }

    /// Connects a real endpoint as the sidebar's window.
    fn undocked() -> Self {
        let mut fixture = Self::docked();
        fixture.undock();
        fixture
    }

    fn undock(&mut self) {
        self.windows.windows.insert(
            SIDEBAR,
            Window {
                workspace: self.app.workspaces.active,
                source: WindowSource::Sidebar,
                surface: None,
                launch: None,
            },
        );
        let listener = transport::Listener::bind().unwrap();
        let endpoint = listener.endpoint();
        let notices = self.windows.notices.clone();
        let wake = self.windows.wake.clone();
        self.server = Some(std::thread::spawn(move || {
            let notify = move |notice| {
                notices
                    .send((SIDEBAR, notice))
                    .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
                wake.notify();
                Ok(())
            };
            let opening = Arc::new(transport::Opening::new().unwrap());
            let result = frontend::accept(listener, notify.clone(), UiWake::default(), opening);
            let _ = notify(frontend::Notice::Closed(result));
            Ok(())
        }));
        let mut peer = transport::connect(&endpoint).unwrap();
        let hello = frontend::Input::Hello {
            size: SIDEBAR_SIZE,
            host: None,
        };
        transport::write_packet(&mut peer, &serde_json::to_vec(&hello).unwrap()).unwrap();
        self.peer = Some(peer);
        let started = Instant::now();
        while !self.app.sidebar_undocked() {
            assert!(started.elapsed() < Duration::from_secs(10), "no handshake");
            self.windows.poll(&mut self.app);
            std::thread::sleep(Duration::from_millis(1));
        }
        self.draw();
    }

    /// Paints the unfocused window first, as the event loop does.
    fn draw(&mut self) {
        self.windows.poll(&mut self.app);
        let app = &mut self.app;
        if app.sidebar_window.focused {
            self.main
                .draw(|f| crate::ui::draw_background_window(f, app, MAIN_WINDOW))
                .unwrap();
            self.side.draw(|f| crate::ui::draw(f, app)).unwrap();
        } else {
            if app.sidebar_undocked() {
                self.side
                    .draw(|f| crate::ui::draw_background_window(f, app, SIDEBAR))
                    .unwrap();
            }
            self.main.draw(|f| crate::ui::draw(f, app)).unwrap();
        }
        self.windows.focused_frame_drawn();
    }

    /// One pass of the event loop: route, defer over a switch, handle, draw.
    fn send(&mut self, source: WindowId, event: Event) -> bool {
        let before = self.windows.active();
        if !self.windows.accept_focus(&mut self.app, source, &event) {
            self.draw();
            return false;
        }
        if self.windows.active() != before {
            self.draw();
        }
        match event {
            Event::Key(key) => {
                crate::input_keyboard::handle_keyboard_event(&mut self.app, key);
            }
            Event::Mouse(mouse) => {
                crate::mouse::handle_mouse(&mut self.app, mouse);
                let pump = TerminalEventPump::from_receiver(mpsc::channel().1);
                self.windows.after_mouse(&mut self.app, &pump, mouse);
            }
            _ => {}
        }
        self.draw();
        true
    }

    fn key(&mut self, source: WindowId, code: KeyCode, modifiers: KeyModifiers) -> bool {
        self.send(source, Event::Key(KeyEvent::new(code, modifiers)))
    }

    fn mouse(&mut self, source: WindowId, kind: MouseEventKind, column: u16, row: u16) -> bool {
        self.send(source, Event::Mouse(mouse(kind, column, row)))
    }

    fn click(&mut self, source: WindowId, column: u16, row: u16) {
        self.mouse(source, MouseEventKind::Down(MouseButton::Left), column, row);
        self.mouse(source, MouseEventKind::Up(MouseButton::Left), column, row);
    }

    fn row_of(&self, text: &str) -> u16 {
        screen(&self.side)
            .iter()
            .position(|line| line.contains(text))
            .unwrap_or_else(|| panic!("{text} is not in the sidebar")) as u16
    }

    #[track_caller]
    fn assert_sidebar_active(&self, active: bool) {
        assert_eq!(self.windows.is_sidebar(), active);
        assert_eq!(self.app.sidebar_window.focused, active);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.windows.close(&mut self.app, SIDEBAR);
        self.peer = None;
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn screen(terminal: &Terminal<TestBackend>) -> Vec<String> {
    let buffer = terminal.backend().buffer();
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|line| line.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

#[test]
fn the_button_and_command_ask_for_the_window_and_both_ways_back_dock_it() {
    let mut f = Fixture::docked();
    f.draw();
    f.app
        .execute_palette_command(crate::app_sidebar_window::COMMAND);
    assert!(matches!(
        f.app.tab_window_request.take(),
        Some(Request::ToggleSidebar)
    ));

    use crate::settings::ActivityBarPosition;
    for position in [ActivityBarPosition::Left, ActivityBarPosition::Top] {
        f.app.activity_bar_position = position;
        f.draw();
        let button = f.app.sidebar_window.button.unwrap();
        let bar = f.app.activity_bar_area.unwrap();
        assert!(bar.intersection(button).is_empty());
        assert!(crate::ui_chrome::activity_overflow_button(&f.app).is_none());
        crate::mouse::handle_mouse(
            &mut f.app,
            mouse(MouseEventKind::Moved, button.x + 1, button.y),
        );
        f.draw();
        assert!(
            screen(&f.main)
                .iter()
                .any(|line| line.contains("Undock Sidebar"))
        );
        crate::mouse::handle_mouse(
            &mut f.app,
            mouse(
                MouseEventKind::Down(MouseButton::Left),
                button.x + 1,
                button.y,
            ),
        );
        assert!(matches!(
            f.app.tab_window_request.take(),
            Some(Request::ToggleSidebar)
        ));
    }

    f.undock();
    // The new window's button.
    f.key(SIDEBAR, KeyCode::Down, KeyModifiers::NONE);
    let dock = f.app.sidebar_window.button.unwrap();
    // Repainting only the other window must not move this one's button.
    let app = &mut f.app;
    f.main
        .draw(|frame| crate::ui::draw_background_window(frame, app, MAIN_WINDOW))
        .unwrap();
    assert_eq!(f.app.sidebar_window.button, Some(dock));
    f.click(SIDEBAR, dock.x + 1, dock.y);
    assert!(!f.app.sidebar_undocked());
    assert!(f.windows.is_main() && f.windows.windows.is_empty());
    assert_eq!(f.app.active_pane, ActivePane::Editor);
    f.draw();
    assert!(f.app.explorer_area.is_some());

    // Closing the window with its title bar.
    f.server.take().unwrap().join().unwrap().unwrap();
    f.undock();
    f.key(SIDEBAR, KeyCode::Down, KeyModifiers::NONE);
    f.assert_sidebar_active(true);
    f.peer = None;
    let started = Instant::now();
    while f.app.sidebar_undocked() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "still undocked"
        );
        f.windows.poll(&mut f.app);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(f.windows.is_main());
    assert_eq!(f.app.active_pane, ActivePane::Editor);
    f.draw();
    assert!(f.app.explorer_area.is_some());
}

#[test]
fn the_main_window_has_no_sidebar_and_no_buttons_for_it() {
    use crate::settings::ActivityBarPosition;
    for position in [ActivityBarPosition::Top, ActivityBarPosition::Left] {
        let mut f = Fixture::docked();
        f.app.activity_bar_position = position;
        f.app.set_sidebar_auto_hide(true);
        f.undock();
        let controls = crate::ui_desks::visible_controls(&f.app).unwrap();
        for button in [controls.sidebar_toggle, controls.sidebar_auto_hide] {
            assert!(button.is_empty());
        }
        assert!(f.app.explorer_area.is_none() && f.app.activity_bar_area.is_none());
        assert_eq!(f.app.editor_area.unwrap().x, 0);
        assert!(screen(&f.side).iter().any(|line| line.contains("beta.txt")));
        assert!(!screen(&f.main).iter().any(|line| line.contains("beta.txt")));
        assert!(f.app.sidebar_window.button.is_none());
        // Neither moving to the left edge nor the menu brings one back.
        for column in [30, 5, 0] {
            f.mouse(MAIN_WINDOW, MouseEventKind::Moved, column, 12);
            assert!(f.app.explorer_area.is_none());
        }
        let items = f.app.menu_items(3);
        let has = |id: &str| items.iter().any(|(_, command)| *command == id);
        assert!(!has("toggle_sidebar") && !has("toggle_sidebar_auto_hide"));
        assert!(has(crate::app_sidebar_window::COMMAND));
    }
}

#[test]
fn clicks_and_shortcuts_move_the_focus_between_the_two_windows() {
    let mut f = Fixture::undocked();
    f.assert_sidebar_active(false);
    let row = f.row_of("beta.txt");
    f.click(SIDEBAR, 12, row);
    f.assert_sidebar_active(true);
    assert_eq!(f.app.active_pane, ActivePane::Explorer);

    // A click in the editor places its caret, using the main window's cells.
    let code = f.app.code_area.unwrap();
    f.click(MAIN_WINDOW, code.x + 3, code.y + 2);
    f.assert_sidebar_active(false);
    assert_eq!(f.app.active_pane, ActivePane::Editor);

    let ctrl_b = |f: &mut Fixture, source| f.key(source, KeyCode::Char('b'), KeyModifiers::CONTROL);
    ctrl_b(&mut f, MAIN_WINDOW);
    f.assert_sidebar_active(true);
    assert!(f.app.show_explorer);
    // The desktop may not have moved the focus: the main window's keys follow.
    assert!(ctrl_b(&mut f, MAIN_WINDOW));
    f.assert_sidebar_active(false);
    assert!(f.app.sidebar_undocked());
}

#[test]
fn double_clicking_a_file_opens_it_and_typing_continues_in_the_editor() {
    let mut f = Fixture::undocked();
    let row = f.row_of("beta.txt");
    f.click(SIDEBAR, 12, row);
    f.mouse(SIDEBAR, MouseEventKind::Down(MouseButton::Left), 12, row);
    // The release still belongs to the window that got the press.
    f.assert_sidebar_active(true);
    f.mouse(SIDEBAR, MouseEventKind::Up(MouseButton::Left), 12, row);
    f.assert_sidebar_active(false);
    f.app.wait_for_background(Duration::from_secs(5), |app| {
        !app.editor().unwrap().bg_loading
    });
    assert!(f.app.editor().unwrap().file_path.as_deref() == Some(&f.root.path().join("beta.txt")));
    assert!(f.key(SIDEBAR, KeyCode::Char('Z'), KeyModifiers::NONE));
    f.assert_sidebar_active(false);
    assert!(f.app.editor().unwrap().rope.to_string().starts_with('Z'));
}

#[test]
fn scrolling_the_other_window_keeps_the_keyboard_and_open_menus() {
    let mut f = Fixture::undocked();
    f.click(SIDEBAR, 12, f.row_of("beta.txt"));
    let code = f.app.code_area.unwrap();
    f.mouse(
        MAIN_WINDOW,
        MouseEventKind::ScrollDown,
        code.x + 2,
        code.y + 2,
    );
    f.assert_sidebar_active(false);
    f.key(SIDEBAR, KeyCode::Down, KeyModifiers::NONE);
    f.assert_sidebar_active(true);
    assert_eq!(f.app.editor().unwrap().cursor_line, 0);

    f.key(SIDEBAR, KeyCode::Char('p'), KeyModifiers::CONTROL);
    assert!(f.app.quick_open_active);
    f.assert_sidebar_active(false);
    f.mouse(SIDEBAR, MouseEventKind::ScrollDown, 12, 8);
    assert!(f.app.quick_open_active);
    // Closing the picker returns to the sidebar, where it was opened.
    f.key(MAIN_WINDOW, KeyCode::Esc, KeyModifiers::NONE);
    f.assert_sidebar_active(true);
    f.key(SIDEBAR, KeyCode::Char('p'), KeyModifiers::CONTROL);
    f.click(SIDEBAR, 12, f.row_of("gamma.txt"));
    assert!(!f.app.quick_open_active);
    f.assert_sidebar_active(true);
}

#[test]
fn quitting_from_the_sidebar_asks_in_the_main_window() {
    let mut f = Fixture::undocked();
    f.click(SIDEBAR, 12, f.row_of("beta.txt"));
    f.key(SIDEBAR, KeyCode::Char('q'), KeyModifiers::CONTROL);
    assert!(f.app.exit_confirm_active);
    f.assert_sidebar_active(false);
    assert!(f.app.sidebar_undocked());
    assert!(!f.mouse(SIDEBAR, MouseEventKind::Down(MouseButton::Left), 12, 5));
    f.key(MAIN_WINDOW, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!f.app.exit_confirm_active);
    f.assert_sidebar_active(true);
}

#[test]
fn every_view_and_layout_command_keeps_the_sidebar_in_its_window() {
    let mut f = Fixture::undocked();
    for command in [
        "global_search",
        "source_control",
        "source_control",
        "extensions",
        "extensions",
        "remote",
        "show_explorer",
        "toggle_sidebar",
        "toggle_sidebar",
        "toggle_sidebar_auto_hide",
        "toggle_sidebar_position",
        "toggle_activity_bar_position",
        "toggle_maximized",
        "toggle_maximized",
        "toggle_zen",
        "show_explorer",
        "toggle_zen",
        "toggle_review_mode",
        "toggle_review_mode",
        "split_editor",
        "desk_new",
    ] {
        f.app.execute_palette_command(command);
        f.draw();
        assert!(f.app.sidebar_undocked(), "{command}");
        assert!(f.app.sidebar_is_visible(), "{command}");
        if f.windows.is_main() {
            assert!(f.app.explorer_area.is_none(), "{command}");
        } else {
            let area = f.app.explorer_area.unwrap();
            assert!(area.right() <= SIDEBAR_SIZE.0, "{command}");
            assert_eq!(f.app.sidebar_window.button.unwrap().y, 0, "{command}");
        }
    }
}

/// Everything a stray hit in the wrong window could change.
fn editor_state(app: &App) -> String {
    let editor = app.editor().unwrap();
    format!(
        "{:?}",
        (
            (editor.cursor_line, editor.cursor_col, editor.scroll_offset),
            (editor.navigation_id, app.tabs.len(), app.groups.len()),
            (app.show_panel, app.panel_height, app.explorer_width),
            (app.menu_active, app.settings_active, app.tab_context_active),
            (app.show_terminal_sidebar, app.chat.visible, app.zen_mode),
            (app.status_details.open, app.desks.items.len()),
            (app.hovered_gutter_line, app.hovered_editor_pos),
        )
    )
}

#[test]
fn no_cell_of_the_sidebar_window_reaches_the_editor_behind_it() {
    let mut f = Fixture::undocked();
    f.click(SIDEBAR, 12, f.row_of("folder"));
    for view in [SidebarView::Extensions, SidebarView::Remote] {
        f.app.sidebar_view = view;
        f.app.sync_activity_bar_selection();
        f.draw();
        // The header and its icons are left out: they switch views.
        for row in 1..SIDEBAR_SIZE.1 {
            for column in (0..SIDEBAR_SIZE.0).step_by(3) {
                let before = editor_state(&f.app);
                for kind in [
                    MouseEventKind::Moved,
                    MouseEventKind::ScrollDown,
                    MouseEventKind::ScrollUp,
                    MouseEventKind::Down(MouseButton::Middle),
                    MouseEventKind::Up(MouseButton::Middle),
                    MouseEventKind::Down(MouseButton::Right),
                    MouseEventKind::Up(MouseButton::Right),
                ] {
                    f.mouse(SIDEBAR, kind, column, row);
                }
                f.app.dismiss_window_popups();
                assert_eq!(before, editor_state(&f.app), "{view:?} {column},{row}");
                f.assert_sidebar_active(true);
            }
        }
    }
    assert!(f.app.code_area.is_some(), "layout still knows the editor");
}

#[test]
fn painting_the_sidebar_in_the_background_leaves_no_hits_in_the_main_window() {
    let mut painted = Fixture::undocked();
    let mut reference = Fixture::undocked();
    let press = |f: &mut Fixture, column, row, paint: bool| {
        if paint {
            f.draw();
        } else {
            f.windows.poll(&mut f.app);
            let app = &mut f.app;
            f.main.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        }
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::ScrollDown,
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            crate::mouse::handle_mouse(&mut f.app, mouse(kind, column, row));
        }
        let pane = f.app.active_pane;
        let view = f.app.sidebar_view;
        let context = f.app.explorer_context_active || f.app.context_menu_active;
        f.app.dismiss_window_popups();
        (pane, view, context)
    };
    for view in [
        SidebarView::Explorer,
        SidebarView::Search,
        SidebarView::Extensions,
        SidebarView::Remote,
    ] {
        for f in [&mut painted, &mut reference] {
            f.app.sidebar_view = view;
            f.app.active_pane = ActivePane::Editor;
        }
        // Rows and columns that both windows have, below the tab strip.
        let code = painted.app.code_area.unwrap();
        for row in code.y..SIDEBAR_SIZE.1 {
            for column in (code.x..SIDEBAR_SIZE.0).step_by(5) {
                assert_eq!(
                    press(&mut painted, column, row, true),
                    press(&mut reference, column, row, false),
                    "{view:?} {column},{row}"
                );
                let caret = |f: &Fixture| {
                    let editor = f.app.editor().unwrap();
                    (editor.cursor_line, editor.cursor_col, editor.scroll_offset)
                };
                assert_eq!(caret(&painted), caret(&reference));
            }
        }
    }
}

#[test]
fn a_file_dragged_out_of_the_sidebar_never_becomes_a_move() {
    let mut f = Fixture::undocked();
    let row = f.row_of("beta.txt");
    f.click(SIDEBAR, 12, row);
    let path = f.root.path().join("beta.txt");
    f.app.dragging_explorer_path = Some(path.clone());
    assert!(DragItem::current(&f.app, true) == Some(DragItem::File(path)));
    assert!(DragItem::current(&f.app, false).is_none());
    f.windows
        .cancel_drag(&mut f.app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(f.app.dragging_explorer_path.is_none());
}

#[test]
fn a_focus_request_shares_a_packet_with_its_frame() {
    let packet = frontend::with_focus_request(0x1234, b"\x1b[H");
    assert_eq!(
        frontend::split_focus_request(&packet),
        (Some(0x1234), &b"\x1b[H"[..])
    );
    assert_eq!(
        frontend::split_focus_request(b"\x1b[2J plain frame"),
        (None, &b"\x1b[2J plain frame"[..])
    );
}

#[test]
fn an_idle_pair_of_windows_stops_painting() {
    let mut f = Fixture::undocked();
    f.windows.invalidate_sidebar_peer();
    assert!(f.windows.background_draw_ready());
    f.windows.paint_background(&mut f.app);
    assert!(!f.windows.background_draw_ready());
    f.click(SIDEBAR, 12, f.row_of("beta.txt"));
    f.windows.invalidate_sidebar_peer();
    let mut main = Terminal::new(TestBackend::new(MAIN_SIZE.0, MAIN_SIZE.1)).unwrap();
    f.windows
        .paint_main_background(&mut main, &mut f.app)
        .unwrap();
    assert!(!f.windows.background_draw_ready());
}
