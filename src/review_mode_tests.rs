use super::*;
use crate::app::{ActivePane, SidebarView, SourceControlRepositoryState, TabKind};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::{path::Path, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(15);

fn draw(terminal: &mut Terminal<TestBackend>, app: &mut App) {
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
}

fn click(app: &mut App, column: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        crate::mouse::handle_mouse(
            app,
            MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
        );
    }
}

fn click_mode(app: &mut App) {
    let button = crate::ui_chrome::review_button_area(app.menu_bar_area.unwrap()).unwrap();
    click(app, button.x + button.width / 2, button.y);
}

fn click_view(app: &mut App, view: ReviewView) {
    let header = app.review_mode.as_ref().unwrap().sidebar_header.unwrap();
    let (_, button) = tabs(header)
        .find(|(candidate, _)| *candidate == view)
        .unwrap();
    click(app, button.x + button.width / 2, button.y);
}

fn line(buffer: &Buffer, area: Rect, row: u16) -> String {
    (area.x..area.right())
        .map(|x| buffer[(x, row)].symbol())
        .collect()
}

#[test]
fn review_mode_switches_by_click_and_shortcut_without_saving_its_layout() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = App::new_deferred(temp.path().to_owned());
    app.show_panel = true;
    app.show_activity_bar = true;
    app.activity_bar_position = crate::settings::ActivityBarPosition::Left;
    app.show_explorer = false;
    app.sidebar_view = SidebarView::Search;
    app.new_file();
    let mut terminal = Terminal::new(TestBackend::new(120, 25)).unwrap();
    draw(&mut terminal, &mut app);
    assert!(app.panel_area.is_some() && app.activity_bar_area.is_some());
    click_mode(&mut app);
    draw(&mut terminal, &mut app);

    let title = line(terminal.backend().buffer(), app.menu_bar_area.unwrap(), 0);
    assert!(
        title.contains("Editor") && title.contains("Agent Chat"),
        "{title}"
    );
    assert!(app.review_view() == Some(ReviewView::Changes));
    assert!(app.panel_area.is_none() && app.activity_bar_area.is_none());
    assert!(app.explorer_area.is_some());
    let saved = app.build_session();
    assert!(!saved.show_explorer && saved.show_panel && saved.show_activity_bar);
    assert_eq!(saved.sidebar_view.as_deref(), Some("search"));

    crate::input_keyboard::handle_keyboard_event(
        &mut app,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
    );
    assert!(app.review_view() == Some(ReviewView::Files));
    crate::input_keyboard::handle_keyboard_event(
        &mut app,
        KeyEvent::new(
            KeyCode::Char('R'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
    );
    draw(&mut terminal, &mut app);
    assert!(!app.in_review_mode());
    assert_eq!(app.sidebar_view, SidebarView::Search);
    assert_eq!(app.active_pane, ActivePane::Editor);
    assert!(app.explorer_area.is_none());
    assert!(app.panel_area.is_some() && app.activity_bar_area.is_some());
}

#[test]
fn review_mode_keeps_the_mode_switch_and_sidebar_tabs_usable_in_narrow_windows() {
    let temp = tempfile::tempdir().unwrap();
    for width in [24, 42, 56, 80] {
        let mut app = App::new_deferred(temp.path().to_owned());
        app.sidebar_right = true;
        app.set_sidebar_auto_hide(true);
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        draw(&mut terminal, &mut app);
        let title = app.menu_bar_area.unwrap();
        let chat = crate::ui_chrome::agent_chat_button_area(title).unwrap();
        let mode = crate::ui_chrome::review_button_area(title).unwrap();
        assert!(mode.right() < chat.x);
        click_mode(&mut app);
        draw(&mut terminal, &mut app);
        click_view(&mut app, ReviewView::History);
        assert!(app.review_view() == Some(ReviewView::History));
        draw(&mut terminal, &mut app);
        click_view(&mut app, ReviewView::Files);
        assert!(app.review_view() == Some(ReviewView::Files));
        draw(&mut terminal, &mut app);
        click_mode(&mut app);
        assert!(!app.in_review_mode());
        assert!(app.sidebar_auto_hide.enabled);
    }
}

#[test]
fn review_mode_opens_live_diffs_and_historical_commits_from_the_sidebar() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let repo = git2::Repository::init(&root).unwrap();
    let path = root.join("source.txt");
    let editor_path = root.join("editor.txt");
    let new_path = root.join("created.txt");
    std::fs::write(&path, "committed text\n").unwrap();
    std::fs::write(&editor_path, "same\n").unwrap();
    let mut index = repo.index().unwrap();
    for name in ["source.txt", "editor.txt"] {
        index.add_path(Path::new(name)).unwrap();
    }
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("Review Test", "review@example.com").unwrap();
    let commit = repo
        .commit(Some("HEAD"), &signature, &signature, "Baseline", &tree, &[])
        .unwrap();
    std::fs::write(&path, "latest committed text\n").unwrap();
    index.add_path(Path::new("source.txt")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let baseline = repo.find_commit(commit).unwrap();
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "Second version",
        &tree,
        &[&baseline],
    )
    .unwrap();
    let mut app = App::new_deferred(root.clone());
    app.workspace_watcher_active = true;
    app.sc_graph_collapsed = true;
    app.open_file_preview(&editor_path);
    app.wait_for_background(TIMEOUT, |app| app.editor().is_some_and(|ed| !ed.bg_loading));
    let editor_view = app.editor().unwrap().navigation_id;
    assert!(app.tabs[app.active_tab].preview);

    let mut terminal = Terminal::new(TestBackend::new(128, 28)).unwrap();
    draw(&mut terminal, &mut app);
    click_mode(&mut app);
    app.wait_for_background(TIMEOUT, |app| {
        app.source_control_repository_state == SourceControlRepositoryState::Available
            && !app.bg_git_status_running
            && !app.bg_git_status_pending
    });
    assert!(app.source_control_files.is_empty());

    std::fs::write(&path, "external edit\n").unwrap();
    std::fs::write(&new_path, "new file from CLI\n").unwrap();
    workspace_changes(&mut app, &root, &[&path, &new_path]);
    app.wait_for_background(TIMEOUT, |app| app.source_control_files.len() == 2);
    draw(&mut terminal, &mut app);
    assert!(app.source_control_commit_area.is_none());
    assert!(app.source_control_actions_area.is_none());
    let panels = crate::ui_source_control::Panels::visible(&app).unwrap();
    assert!(panels.graph.is_empty());
    click_row_containing(
        &mut app,
        terminal.backend().buffer(),
        panels.changes,
        "source.txt",
    );
    app.wait_for_background(TIMEOUT, |app| app.should_render_diff_for_active_editor());
    let preview = app.active_diff_tab_id().unwrap();
    assert!(app.editor().unwrap().read_only);
    assert_eq!(app.editor().unwrap().rope.to_string(), "external edit\n");
    assert_eq!(
        app.compare_base_content.as_deref(),
        Some("latest committed text\n")
    );
    assert!(app.tab_location(editor_view).is_some());

    std::fs::write(&path, "updated while reviewing\n").unwrap();
    workspace_changes(&mut app, &root, &[&path]);
    app.wait_for_background(TIMEOUT, |app| {
        app.editor()
            .is_some_and(|ed| ed.rope == "updated while reviewing\n")
    });
    assert_eq!(app.active_diff_tab_id(), Some(preview));

    draw(&mut terminal, &mut app);
    let changes = crate::ui_source_control::Panels::visible(&app)
        .unwrap()
        .changes;
    click_row_containing(
        &mut app,
        terminal.backend().buffer(),
        changes,
        "created.txt",
    );
    app.wait_for_background(TIMEOUT, |app| app.should_render_diff_for_active_editor());
    assert!(app.tab_kind_location(TabKind::Diff(preview)).is_none());
    assert_eq!(
        app.editor().unwrap().rope.to_string(),
        "new file from CLI\n"
    );
    let working_tree_diff = app.active_diff_tab_id().unwrap();

    draw(&mut terminal, &mut app);
    click_view(&mut app, ReviewView::Files);
    app.refresh_explorer_tree_async();
    app.wait_for_background(TIMEOUT, |app| {
        app.explorer
            .entries
            .iter()
            .any(|entry| entry.path == editor_path)
    });
    draw(&mut terminal, &mut app);
    let tree = crate::ui_chrome::explorer_tree_content_area(&app, app.explorer_area.unwrap());
    click_row_containing(&mut app, terminal.backend().buffer(), tree, "editor.txt");
    assert_eq!(app.editor().unwrap().navigation_id, editor_view);

    draw(&mut terminal, &mut app);
    click_view(&mut app, ReviewView::History);
    app.wait_for_background(TIMEOUT, |app| {
        !app.git_log.is_empty() && !app.bg_git_log_running
    });
    draw(&mut terminal, &mut app);
    let panels = crate::ui_source_control::Panels::visible(&app).unwrap();
    assert!(panels.changes.is_empty());
    click_row_containing(
        &mut app,
        terminal.backend().buffer(),
        panels.graph,
        "Baseline",
    );
    app.wait_for_background(TIMEOUT, |app| {
        app.is_commit_details_tab() && !app.commit_details.loading
    });
    assert_eq!(app.commit_details.data.hash, commit.to_string());
    let file = app
        .commit_details
        .data
        .files
        .iter()
        .position(|file| file.path == "source.txt")
        .unwrap();
    assert!(
        app.sc_graph_collapsed,
        "review history does not change the editor's graph preference"
    );
    draw(&mut terminal, &mut app);
    app.open_source_control_commit_details_file_diff(file);
    app.wait_for_background(TIMEOUT, |app| {
        matches!(app.tabs[app.active_tab].kind, TabKind::Diff(_))
            && app.should_render_diff_for_active_editor()
    });
    draw(&mut terminal, &mut app);
    assert!(app.editor().unwrap().read_only);
    assert!(
        app.editor()
            .unwrap()
            .file_path
            .as_deref()
            .is_some_and(|opened| App::same_open_path(opened, &path))
    );
    assert_eq!(app.editor().unwrap().rope.to_string(), "committed text\n");

    draw(&mut terminal, &mut app);
    click_mode(&mut app);
    assert!(!app.in_review_mode());
    assert_eq!(app.editor().unwrap().navigation_id, editor_view);
    assert!(
        app.tab_kind_location(TabKind::Diff(working_tree_diff))
            .is_none()
    );
}

fn workspace_changes(app: &mut App, root: &Path, paths: &[&Path]) {
    let changes = paths
        .iter()
        .map(|path| crate::background::inspect_workspace_path(path.to_path_buf()))
        .collect();
    app.apply_workspace_file_changes(root.to_owned(), changes, false, false, false);
}

fn click_row_containing(app: &mut App, buffer: &Buffer, area: Rect, needle: &str) {
    let row = (area.y..area.bottom())
        .find(|&y| line(buffer, area, y).contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} not found in {area:?}"));
    click(app, area.x + 3, row);
}
