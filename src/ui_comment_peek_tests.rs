use super::*;
use crate::extension_comments::tests::repository;
use crate::extension_services::tests::record;
use crate::ui_service_prompt::tests::dump;
use ratatui::{Terminal, backend::TestBackend};

const ID: &str = "peek.example";

fn publish(app: &mut App, root: &std::path::Path, commit: &str, draft: bool) {
    let mut thread = serde_json::json!({"id": "t1", "path": "src/a.rs", "line": 2,
        "unresolved": true, "comments": [
            {"id": "c1", "author": "Ann", "time": "2026-11-29", "text": "Should this be checked?\nIt can fail."},
            {"id": "c2", "author": "Bo", "time": "2026-11-29", "text": "Good point"}]});
    if draft {
        thread["comments"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id": "d1", "author": "You", "text": "Fixed", "draft": true}));
    }
    let set = serde_json::json!({"label": "Change 12, patch set 3", "revision": commit,
        "canComment": true, "threads": [thread,
            {"id": "t2", "path": "src/a.rs", "line": 4, "comments": [
                {"id": "c3", "author": "Cy", "text": "Nice"}]}]});
    let set = CommentSet::parse(&set.to_string(), Some(root)).unwrap();
    app.extension_manager.records = vec![record(None, Some(set), ID)];
    app.extension_manager.rebuild_index();
}

fn app() -> (tempfile::TempDir, String, App) {
    let (root, commit) = repository("fn a() {\n    open();\n    read();\n    close();\n}\n");
    let mut app = App::new(root.path().to_path_buf());
    app.open_file(&root.path().join("src/a.rs"));
    app.wait_for_background(std::time::Duration::from_secs(10), |app| {
        app.editor()
            .is_some_and(|editor| !editor.bg_loading && editor.line_count() > 3)
    });
    publish(&mut app, root.path(), &commit, false);
    map(&mut app);
    (root, commit, app)
}

fn map(app: &mut App) {
    comments::poll(app);
    app.wait_for_background(std::time::Duration::from_secs(10), |app| {
        !app.background.has_active_jobs() && !app.background.has_pending_results()
    });
    comments::poll(app);
}

fn screen(app: &mut App) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
    dump(&terminal, "peek");
    let buffer = terminal.backend().buffer();
    (0..34)
        .map(|y| (0..120).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    crate::input_keyboard::handle_keyboard_event(app, KeyEvent::new(code, modifiers));
}

fn event(app: &mut App) -> serde_json::Value {
    let (id, payload, user_action, _) = app
        .extension_manager
        .pending_comment_events
        .pop_front()
        .unwrap();
    assert!(id == ID && user_action);
    serde_json::from_slice(&payload).unwrap()
}

#[test]
fn comments_show_beside_code_and_open_below_it() {
    let (_root, _commit, mut app) = app();
    let rows = screen(&mut app);
    let line = rows.iter().position(|row| row.contains("open();")).unwrap();
    assert!(
        rows[line].contains("◆ (+1) Bo: Good point"),
        "{}",
        rows[line]
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("close();") && row.contains("resolved) Cy"))
    );

    let (area, _) = app.comment_maps.hits[0];
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 2,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    };
    crate::mouse::handle_mouse(&mut app, click);
    assert!(app.comment_peek.is_some());
    let rows = screen(&mut app);
    let find = |text: &str| {
        rows.iter()
            .position(|row| row.contains(text))
            .unwrap_or(999)
    };
    assert!(find("open();") < find("Unresolved"));
    assert!(find("Unresolved") < find("It can fail."));
    assert!(find("It can fail.") < find("Reply"));
    assert!(find("Reply") < find("read();"), "{rows:#?}");

    // Keys belong to the thread, so they never edit the code underneath.
    key(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
    let rows = screen(&mut app);
    assert!(rows.iter().any(|row| row.contains("Nice")), "{rows:#?}");
    key(&mut app, KeyCode::Char('z'), KeyModifiers::NONE);
    assert!(!app.editor().unwrap().modified);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.comment_peek.is_none());
}

#[test]
fn replies_drafts_and_new_comments_reach_the_extension() {
    let (root, commit, mut app) = app();
    app.editor_mut().unwrap().set_cursor(1, 0);
    open_at_cursor(&mut app);
    screen(&mut app);
    key(&mut app, KeyCode::Char('d'), KeyModifiers::NONE);
    assert_eq!(
        event(&mut app),
        serde_json::json!({"kind": "reply", "thread": "t1", "text": "Done", "unresolved": false})
    );

    key(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);
    for ch in "Not yet".chars() {
        key(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    paste(&mut app, "\nsecond\u{1b} line");
    assert!(
        screen(&mut app)
            .iter()
            .any(|row| row.contains("Save draft"))
    );
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let writing = |app: &App| {
        app.comment_peek
            .as_ref()
            .is_some_and(|peek| peek.compose.is_some())
    };
    assert!(writing(&app), "one Escape keeps unsaved text");
    key(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    key(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(!writing(&app));
    let reply = event(&mut app);
    assert_eq!(reply["text"], "Not yet\nsecond\u{fffd} line!");
    assert_eq!(reply["unresolved"], true);

    publish(&mut app, root.path(), &commit, true);
    key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert!(app.extension_manager.pending_comment_events.is_empty());
    key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(
        event(&mut app),
        serde_json::json!({"kind": "delete", "thread": "t1", "comment": "d1"})
    );
    key(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
    key(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    key(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(event(&mut app)["text"], "Fixed!");
    app.comment_peek = None;

    // A locally added line moves the threads but cannot be commented on.
    let editor = app.editor_mut().unwrap();
    editor.set_cursor(0, 0);
    for ch in "// new\n".chars() {
        editor.insert_char(ch);
    }
    map(&mut app);
    let rows = screen(&mut app);
    assert!(
        rows.iter()
            .any(|row| row.contains("open();") && row.contains('◆'))
    );
    app.editor_mut().unwrap().set_cursor(0, 0);
    add_at_cursor(&mut app);
    assert!(app.comment_peek.is_none());
    app.editor_mut().unwrap().set_cursor(3, 0);
    add_at_cursor(&mut app);
    assert!(writing(&app));
    paste(&mut app, "New one");
    key(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(
        event(&mut app),
        serde_json::json!({"kind": "create", "revision": commit, "path": "src/a.rs",
            "line": 3, "text": "New one"})
    );
    assert!(app.comment_peek.is_none());
}

#[test]
fn narrow_and_short_windows_never_panic() {
    let (_root, _commit, mut app) = app();
    app.editor_mut().unwrap().set_cursor(1, 0);
    open_at_cursor(&mut app);
    activate(&mut app, Action::Reply);
    paste(&mut app, "世界 wide text ".repeat(40).as_str());
    for (width, height) in [(1, 1), (10, 4), (40, 10), (60, 14), (200, 60)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    }
    assert!(app.comment_peek.is_some());
}

#[test]
fn composing_wraps_and_tracks_the_caret() {
    let event = Event::Edit {
        thread: String::new(),
        comment: String::new(),
        text: String::new(),
    };
    for (text, width, rows, caret) in [
        ("", 5, 1, 0),
        ("abc", 5, 1, 0),
        ("abcde", 5, 2, 1),
        ("abcdefg", 5, 2, 1),
        ("a\n\nb", 5, 3, 2),
        ("a\n", 5, 2, 1),
        ("世界世", 5, 2, 1),
    ] {
        let (lines, row) = compose_rows(&compose("x", event.clone(), text.into()), width);
        assert_eq!((lines.len(), row), (rows, caret), "{text:?}");
        for line in lines {
            assert!(line.iter().map(|(text, _)| text.width()).sum::<usize>() <= width);
        }
    }
}

/// The ruler at column 80 is on by default and shows in any wide window.
#[test]
fn rulers_never_hide_comments_but_real_code_is_kept() {
    let (_root, _commit, mut app) = app();
    for rulers in [vec![], vec![80], vec![12, 20, 80, 100]] {
        app.rulers = rulers;
        let mut terminal = Terminal::new(TestBackend::new(220, 34)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let shown = (0..34).any(|y| {
            let row: String = (0..220).map(|x| buffer[(x, y)].symbol()).collect();
            row.contains("open(); ◆ (+1) Bo: Good point")
        });
        assert!(shown, "{:?}", app.rulers);
    }
    // The same character written in code, exactly where the ruler goes.
    app.rulers = vec![80];
    let editor = app.editor_mut().unwrap();
    let end = editor.line_len(1);
    editor.set_cursor(1, end);
    for ch in (end..80).map(|_| ' ').chain(['│']) {
        editor.insert_char(ch);
    }
    map(&mut app);
    let mut terminal = Terminal::new(TestBackend::new(220, 34)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let code = app.code_area.unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(code.x + 80, code.y + 1)].symbol(), "│");
}
