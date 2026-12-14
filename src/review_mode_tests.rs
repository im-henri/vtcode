use super::*;
use crate::app::{ActivePane, SidebarView, SourceControlRepositoryState, TabKind};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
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

fn click_action(app: &mut App, action: Action) {
    let mode = app.review_mode.as_ref().unwrap();
    let (area, _) = mode
        .actions
        .iter()
        .find(|(_, candidate)| *candidate == action)
        .expect("review action is enabled");
    click(app, area.x + area.width / 2, area.y);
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
    let queue = app.review_mode.as_ref().unwrap().queue_area.unwrap();
    let row = (queue.y..queue.bottom())
        .find(|&y| line(terminal.backend().buffer(), queue, y).contains("source.txt"))
        .unwrap();
    crate::ui_source_control::right_click(&mut app, queue.x + 2, row);
    let action = app
        .source_control_context_menu_items()
        .iter()
        .position(|item| *item == "Show File History")
        .unwrap();
    app.execute_source_control_context(action);
    assert!(app.review_view() == Some(ReviewView::History));
    assert!(app.sc_graph_collapsed);
    app.wait_for_background(TIMEOUT, |app| !app.bg_git_log_running);
    assert_eq!(
        app.git_history.file.as_deref(),
        Some(Path::new("source.txt"))
    );
    assert_eq!(app.git_log.len(), 2);
    draw(&mut terminal, &mut app);
    let graph = crate::ui_source_control::Panels::visible(&app)
        .unwrap()
        .graph;
    click(&mut app, graph.right() - 2, graph.y);
    assert!(app.git_history.file.is_none());
    click_view(&mut app, ReviewView::Changes);
    draw(&mut terminal, &mut app);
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

#[test]
fn review_mode_expands_one_gap_from_either_end_or_all_at_once() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let repo = git2::Repository::init(&root).unwrap();
    let path = root.join("source.txt");
    let original = (0..120).map(|i| format!("line {i}\n")).collect::<String>();
    std::fs::write(&path, &original).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("source.txt")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("Review Test", "review@example.com").unwrap();
    repo.commit(Some("HEAD"), &signature, &signature, "Baseline", &tree, &[])
        .unwrap();
    let modified = original
        .replace("line 20\n", "first edit\n")
        .replace("line 80\n", "second edit\n");
    std::fs::write(&path, modified).unwrap();

    let mut app = App::new_deferred(root);
    app.workspace_watcher_active = true;
    let mut terminal = Terminal::new(TestBackend::new(136, 56)).unwrap();
    draw(&mut terminal, &mut app);
    click_mode(&mut app);
    app.wait_for_background(TIMEOUT, |app| {
        app.source_control_files.len() == 1 && !app.bg_git_status_running
    });
    draw(&mut terminal, &mut app);
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);

    let press = |app: &mut App, terminal: &mut Terminal<TestBackend>, count, label: &str| {
        let body = app.viewport.unwrap();
        let expected = format!("+{count} common lines");
        let (x, y) = (body.y..body.bottom())
            .find_map(|y| {
                let text = line(terminal.backend().buffer(), body, y);
                if !text.contains(&expected) {
                    return None;
                }
                let (before, _) = text.split_once(label)?;
                Some((body.x + before.width() as u16, y))
            })
            .unwrap_or_else(|| panic!("missing {label} for {expected}"));
        click(app, x, y);
        draw(terminal, app);
    };
    let visible = |app: &App, line| app.diff_render_cache.visible_target_lines.contains(&line);
    assert_eq!(app.diff_render_cache.visible_target_lines.len(), 14);
    press(&mut app, &mut terminal, 53, "+10 ↓");
    assert!(visible(&app, 33) && !visible(&app, 34));
    press(&mut app, &mut terminal, 43, "↑ +10");
    assert!(!visible(&app, 66) && visible(&app, 67));
    press(&mut app, &mut terminal, 33, "+33 common lines");
    assert_eq!(
        app.diff_render_cache.visible_target_lines,
        (17..84).collect::<Vec<_>>()
    );
    assert_eq!(app.diff_inline_scroll.row, 0);

    click_action(&mut app, Action::FullFile);
    draw(&mut terminal, &mut app);
    assert!(
        !app.review_mode
            .as_ref()
            .unwrap()
            .actions
            .iter()
            .any(|(_, action)| matches!(action, Action::ExpandContext { .. }))
    );
    click_action(&mut app, Action::NextHunk);
    draw(&mut terminal, &mut app);
    let code = app.code_area.unwrap();
    assert!(
        line(terminal.backend().buffer(), code, code.y + code.height / 2).contains("second edit")
    );
    click_action(&mut app, Action::PreviousHunk);
    draw(&mut terminal, &mut app);
    click_action(&mut app, Action::FullFile);
    draw(&mut terminal, &mut app);
    assert_eq!(app.diff_render_cache.visible_target_lines.len(), 14);
    press(&mut app, &mut terminal, 17, "↑ +10");
    assert!(visible(&app, 7) && !visible(&app, 6));
    press(&mut app, &mut terminal, 7, "+7 common lines");
    assert!(visible(&app, 0));
    press(&mut app, &mut terminal, 36, "+10 ↓");
    assert!(visible(&app, 93) && !visible(&app, 94));

    // Expanded context must not change the count, even after the hunks meet.
    for (action, label) in [
        (Action::NextHunk, "Next Change · 1/2"),
        (Action::PreviousHunk, "Previous Change · 2/2"),
    ] {
        let (button, _) = app
            .review_mode
            .as_ref()
            .unwrap()
            .actions
            .iter()
            .find(|(_, candidate)| *candidate == action)
            .copied()
            .unwrap();
        app.mouse_col = button.x + 1;
        app.mouse_row = button.y;
        draw(&mut terminal, &mut app);
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains(label), "missing {label}");
        click_action(&mut app, action);
    }
}

fn mixed_review_changes(root: &Path) -> String {
    let repo = git2::Repository::init(root).unwrap();
    let alpha = root.join("alpha.txt");
    let beta = root.join("beta.txt");
    let original = (0..60)
        .map(|i| format!("original line {i}\n"))
        .collect::<String>();
    std::fs::write(&alpha, &original).unwrap();
    std::fs::write(&beta, "previous beta\n").unwrap();
    let mut index = repo.index().unwrap();
    for name in ["alpha.txt", "beta.txt"] {
        index.add_path(Path::new(name)).unwrap();
    }
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("Review Test", "review@example.com").unwrap();
    repo.commit(Some("HEAD"), &signature, &signature, "Baseline", &tree, &[])
        .unwrap();

    let staged = original.replace("original line 20\n", "staged edit\n");
    std::fs::write(&alpha, &staged).unwrap();
    index.add_path(Path::new("alpha.txt")).unwrap();
    index.write().unwrap();
    std::fs::write(&alpha, staged.replace("original line 40\n", "agent edit\n")).unwrap();
    std::fs::write(&beta, "updated beta\n").unwrap();
    staged
}

#[test]
fn review_mode_marks_and_unmarks_every_queued_comparison() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    mixed_review_changes(&root);
    let mut app = App::new_deferred(root);
    app.workspace_watcher_active = true;
    app.explorer_width = 30;
    let mut terminal = Terminal::new(TestBackend::new(136, 28)).unwrap();
    draw(&mut terminal, &mut app);
    click_mode(&mut app);
    app.wait_for_background(TIMEOUT, |app| {
        app.source_control_files.len() == 3 && !app.bg_git_status_running
    });
    draw(&mut terminal, &mut app);
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);

    let enabled = |app: &App, action| {
        app.review_mode
            .as_ref()
            .unwrap()
            .actions
            .iter()
            .any(|(_, candidate)| *candidate == action)
    };
    let list = app.review_mode.as_ref().unwrap().queue_area.unwrap();
    let buttons = line(terminal.backend().buffer(), list, list.y - 1);
    assert!(
        buttons.contains("Mark All") && buttons.contains("Unmark All"),
        "{buttons}"
    );
    assert!(enabled(&app, Action::MarkAll) && !enabled(&app, Action::UnmarkAll));
    click_action(&mut app, Action::Mark);
    draw(&mut terminal, &mut app);
    assert_eq!(app.review_mode.as_ref().unwrap().queue.reviewed, 0);
    assert!(enabled(&app, Action::MarkAll) && enabled(&app, Action::UnmarkAll));
    click_action(&mut app, Action::UnmarkAll);
    draw(&mut terminal, &mut app);
    assert_eq!(
        app.review_mode.as_ref().unwrap().queue.files[0].reviewed,
        [false, false]
    );

    click_action(&mut app, Action::MarkAll);
    app.invalidate_review_queue();
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!((queue.pending, queue.reviewed), (0, 2));
    assert_eq!(queue.files[0].reviewed, [true, true]);
    assert!(queue.files[1].done());
    assert_eq!(queue.selection, None);
    assert!(!enabled(&app, Action::MarkAll) && enabled(&app, Action::UnmarkAll));

    app.explorer_width = 18;
    draw(&mut terminal, &mut app);
    click_action(&mut app, Action::UnmarkAll);
    app.invalidate_review_queue();
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!((queue.pending, queue.reviewed), (2, 0));
    assert!(
        queue
            .files
            .iter()
            .all(|file| file.reviewed == [false, false])
    );
    assert_eq!(queue.selection, Some((0, false)));
    assert!(enabled(&app, Action::MarkAll) && !enabled(&app, Action::UnmarkAll));
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
}

#[test]
fn review_mode_queues_each_file_once_and_reopens_a_worktree_comparison_after_a_write() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let staged = mixed_review_changes(&root);
    let alpha = root.join("alpha.txt");
    let beta = root.join("beta.txt");
    let mut app = App::new_deferred(root.clone());
    app.workspace_watcher_active = true;
    app.open_file(&beta);
    app.wait_for_background(TIMEOUT, |app| app.editor().is_some_and(|ed| !ed.bg_loading));
    app.new_file();
    app.create_split_group_dir(app.active_tab, crate::app::SplitDirection::Horizontal);
    let editor_view = app.editor().unwrap().navigation_id;
    assert!(app.split_active());
    let mut terminal = Terminal::new(TestBackend::new(136, 28)).unwrap();
    draw(&mut terminal, &mut app);
    assert!(!app.split_dividers.is_empty());
    click_mode(&mut app);
    app.wait_for_background(TIMEOUT, |app| {
        app.source_control_files.len() == 3 && !app.bg_git_status_running
    });
    draw(&mut terminal, &mut app);
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.pending, 2);
    assert_eq!(queue.files.len(), 2);
    assert_eq!(queue.selection, Some((0, false)));
    assert!(queue.files[0].versions.iter().all(Option::is_some));
    assert!(app.tab_bar_area.is_none() && app.split_dividers.is_empty());
    assert_eq!(app.diff_render_cache.context_lines, Some(3));
    click_action(&mut app, Action::FullFile);
    assert_eq!(app.diff_render_cache.context_lines, None);
    draw(&mut terminal, &mut app);
    click_action(&mut app, Action::FullFile);
    assert_eq!(app.diff_render_cache.context_lines, Some(3));

    let review_shortcut = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
    crate::input_keyboard::handle_keyboard_event(&mut app, review_shortcut);
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.selection, Some((0, true)));
    assert_eq!(queue.pending, 2);
    assert_eq!(queue.files[0].reviewed, [true, false]);

    click_action(&mut app, Action::Version(false));
    let repeat = KeyEvent {
        kind: KeyEventKind::Repeat,
        ..review_shortcut
    };
    crate::input_keyboard::handle_keyboard_event(&mut app, repeat);
    assert!(app.selected_review_is_marked());
    crate::input_keyboard::handle_keyboard_event(&mut app, review_shortcut);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.selection, Some((0, false)));
    assert_eq!(queue.files[0].reviewed, [false, false]);
    assert_eq!((queue.pending, queue.reviewed), (2, 0));
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    crate::input_keyboard::handle_keyboard_event(&mut app, review_shortcut);
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);

    click_action(&mut app, Action::Mark);
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.selection, Some((1, false)));
    assert_eq!(queue.reviewed, 1);
    click_action(&mut app, Action::Mark);
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.selection, None);
    assert_eq!(queue.reviewed, 2);
    let screen = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("Review complete"));

    let list = app.review_mode.as_ref().unwrap().queue_area.unwrap();
    click(&mut app, list.x + 3, list.y);
    draw(&mut terminal, &mut app);
    click_action(&mut app, Action::Version(true));
    draw(&mut terminal, &mut app);
    click_action(&mut app, Action::Unmark);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.selection, Some((0, true)));
    assert_eq!(queue.files[0].reviewed, [true, false]);
    assert_eq!((queue.pending, queue.reviewed), (1, 1));

    app.invalidate_review_queue();
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.files[0].reviewed, [true, false]);
    assert!(queue.files[1].done());
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);
    click_action(&mut app, Action::Mark);

    click_mode(&mut app);
    draw(&mut terminal, &mut app);
    assert_eq!(app.editor().unwrap().navigation_id, editor_view);
    assert!(!app.split_dividers.is_empty());

    std::fs::write(
        &alpha,
        staged.replace("original line 40\n", "revised agent edit\n"),
    )
    .unwrap();
    workspace_changes(&mut app, &root, &[&alpha]);
    app.wait_for_background(TIMEOUT, |app| !app.bg_git_status_running);
    draw(&mut terminal, &mut app);
    click_mode(&mut app);
    draw(&mut terminal, &mut app);
    app.wait_for_background(TIMEOUT, App::can_mark_reviewed);
    draw(&mut terminal, &mut app);
    let queue = &app.review_mode.as_ref().unwrap().queue;
    assert_eq!(queue.selection, Some((0, false)));
    assert_eq!(queue.pending, 1);
    assert_eq!(queue.reviewed, 1);
    assert_eq!(queue.files[0].reviewed, [false, true]);
    assert!(queue.files[1].done());
    assert!(
        app.editor()
            .unwrap()
            .rope
            .to_string()
            .contains("revised agent edit")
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
