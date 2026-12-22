use super::*;
use crate::{app::Tab, remote};
use ratatui::{Terminal, backend::TestBackend};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const MB: usize = 1024 * 1024;
const WAIT: Duration = Duration::from_secs(20);

fn large_text() -> String {
    "0123456789abcde\n".repeat(2 * MB / 16)
}

fn app(root: &Path) -> App {
    let mut app = App::new_deferred(root.to_owned());
    app.source_control_enabled = false;
    app.large_file_confirmation_mb = 1;
    app
}

fn local(root: &Path) -> (App, PathBuf) {
    let path = root.join("large.txt");
    std::fs::write(&path, large_text()).unwrap();
    (app(root), path)
}

fn wait_held(app: &mut App) {
    app.wait_for_background(WAIT, |app| {
        app.editor()
            .is_some_and(|editor| editor.unconfirmed_size().is_some())
    });
}

fn wait_loaded(app: &mut App) {
    app.wait_for_background(WAIT, |app| {
        app.editor().is_some_and(|editor| !editor.bg_loading)
    });
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

fn press(app: &mut App, code: KeyCode) {
    crate::input_keyboard::handle_keyboard_event(app, KeyEvent::new(code, KeyModifiers::NONE));
}

#[test]
fn an_explorer_preview_of_a_large_file_asks_and_leaves_the_explorer_focused() {
    let root = tempfile::tempdir().unwrap();
    let (mut app, path) = local(root.path());
    app.open_file_preview(&path);
    // As the Explorer does after a click.
    app.active_pane = ActivePane::Explorer;
    wait_held(&mut app);
    assert_eq!(app.active_pane, ActivePane::Explorer);
    let editor = app.editor().unwrap();
    assert_eq!(editor.unconfirmed_size(), Some(2 * MB as u64));
    assert!(editor.rope.len_bytes() < 100, "only a placeholder");
    assert!(!editor.modified);

    let shown = screen(&mut app, 120, 30);
    for text in ["it is large (2", "Open Anyway", "Configure Limit"] {
        assert!(shown.contains(text), "{text} is missing:\n{shown}");
    }
    assert!(!shown.contains("SSH"), "{shown}");
    // Enter belongs to the Explorer while it has the focus.
    assert!(!handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
    ));
    assert!(app.editor().unwrap().unconfirmed_size().is_some());
}

#[test]
fn clicking_open_anyway_loads_and_keeps_the_tab() {
    let root = tempfile::tempdir().unwrap();
    let (mut app, path) = local(root.path());
    app.open_file_preview(&path);
    wait_held(&mut app);
    screen(&mut app, 120, 30);
    let button = app
        .large_file_open
        .buttons
        .iter()
        .find(|button| button.2 == Action::Open)
        .unwrap()
        .0;
    for kind in [
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
    ] {
        crate::mouse::handle_mouse(
            &mut app,
            crossterm::event::MouseEvent {
                kind,
                column: button.x + 2,
                row: button.y,
                modifiers: KeyModifiers::NONE,
            },
        );
    }
    wait_loaded(&mut app);
    assert_eq!(app.editor().unwrap().rope, large_text().as_str());
    assert!(
        !app.tabs[app.active_tab].preview,
        "the next click must not replace it"
    );
    assert!(!screen(&mut app, 120, 30).contains("Open Anyway"));
    // The answer lasts as long as the tab.
    assert_eq!(app.open_size_limit(&path), None);
    app.tabs.clear();
    assert_eq!(app.open_size_limit(&path), Some(MB as u64));
}

#[test]
fn the_keyboard_works_the_buttons() {
    let root = tempfile::tempdir().unwrap();
    let (mut app, path) = local(root.path());
    app.open_file(&path);
    wait_held(&mut app);
    app.active_pane = ActivePane::Editor;
    let placeholder = app.editor().unwrap().rope.clone();
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(app.editor().unwrap().rope, placeholder);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.large_file_open.focused, 1);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    wait_loaded(&mut app);
    assert_eq!(app.editor().unwrap().rope.len_bytes(), 2 * MB);

    // The other button leads to the limit itself.
    app.tabs.clear();
    app.open_file(&path);
    wait_held(&mut app);
    app.active_pane = ActivePane::Editor;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.tabs[app.active_tab].kind, TabKind::Settings);
    assert_eq!(
        app.settings_items()[app.settings_selected].2,
        "large_file_confirmation_mb"
    );
}

#[test]
fn small_files_and_a_zero_limit_never_ask() {
    let root = tempfile::tempdir().unwrap();
    let (mut app, path) = local(root.path());
    let small = root.path().join("small.txt");
    std::fs::write(&small, "x".repeat(MB)).unwrap();
    app.open_file(&small);
    wait_loaded(&mut app);
    assert_eq!(app.editor().unwrap().rope.len_bytes(), MB);
    app.large_file_confirmation_mb = 0;
    app.open_file(&path);
    wait_loaded(&mut app);
    assert_eq!(app.editor().unwrap().rope.len_bytes(), 2 * MB);
}

#[test]
fn a_held_file_is_never_written_and_asks_again_after_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let (mut app_before, path) = local(root.path());
    app_before.open_file(&path);
    wait_held(&mut app_before);
    app_before.execute_palette_command("save_file");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 2 * MB as u64);

    let session = app_before.build_session();
    let mut app_after = app(root.path());
    app_after.restore_session(&session);
    wait_held(&mut app_after);
    assert_eq!(app_after.editor().unwrap().file_path.as_ref(), Some(&path));
    app_after.open_large_file_anyway();
    wait_loaded(&mut app_after);
    assert_eq!(app_after.editor().unwrap().rope.len_bytes(), 2 * MB);
}

#[test]
fn a_large_remote_file_is_not_downloaded_before_the_user_agrees() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("large.txt"), large_text()).unwrap();
    let received = Arc::new(AtomicUsize::new(0));
    let workspace = remote::workspace::Workspace::new(remote::tests::connection_with_traffic(
        root.path(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        received.clone(),
    ));
    let path = workspace.target_key("large.txt").unwrap();
    let mut app = app(&workspace.view_root);
    app.remote_workspace = Some(workspace.clone());
    app.open_file_preview(&path);
    wait_held(&mut app);
    let shown = screen(&mut app, 120, 30);
    assert!(shown.contains("downloads it over SSH"), "{shown}");

    // A reconnect compares open files with the server, but not this one.
    app.resume_remote_services_inner(workspace.clone(), false);
    app.wait_for_background(WAIT, |app| !app.background.has_active_jobs());
    assert!(app.editor().unwrap().unconfirmed_size().is_some());
    assert!(received.load(Ordering::Relaxed) < MB / 4);

    app.open_large_file_anyway();
    wait_loaded(&mut app);
    assert_eq!(app.editor().unwrap().rope, large_text().as_str());
}

#[test]
fn a_held_file_can_be_renamed_without_loading_it() {
    let root = tempfile::tempdir().unwrap();
    let (mut app, path) = local(root.path());
    app.explorer.refresh();
    let row = app
        .explorer
        .entries
        .iter()
        .position(|entry| entry.path == path)
        .unwrap();
    app.explorer.selected = row;
    app.open_file_preview(&path);
    app.active_pane = ActivePane::Explorer;
    wait_held(&mut app);
    press(&mut app, KeyCode::F(2));
    assert!(app.editor().unwrap().unconfirmed_size().is_some());
    assert!(
        app.focused_text_input_id().is_some(),
        "F2 starts the rename in the Explorer"
    );
}

#[test]
fn the_buttons_stay_reachable_in_small_panes() {
    let root = tempfile::tempdir().unwrap();
    let (mut app, path) = local(root.path());
    app.open_file(&path);
    wait_held(&mut app);
    app.tabs.push(Tab::new_file(Editor::test_with_text("")));
    for (width, height) in [(1, 1), (12, 2), (24, 4), (40, 3), (200, 60)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                assert!(draw(frame, &mut app, area));
            })
            .unwrap();
        for (button, ..) in &app.large_file_open.buttons {
            assert!(button.right() <= width && button.bottom() <= height);
        }
        assert!(!app.large_file_open.buttons.is_empty());
    }
}
