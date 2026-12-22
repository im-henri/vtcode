use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    crate::input_keyboard::handle_keyboard_event(app, KeyEvent::new(code, modifiers));
    // The event loop syncs document views before every redraw.
    app.sync_duplicate_file_tabs();
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        key(app, KeyCode::Char(c), KeyModifiers::NONE);
    }
}

fn file_tabs(app: &App, path: &Path) -> Vec<usize> {
    (0..app.tabs.len())
        .filter(|&i| {
            app.tabs[i].kind == TabKind::File
                && app.tabs[i]
                    .editor
                    .file_path
                    .as_deref()
                    .is_some_and(|other| App::same_open_path(other, path))
        })
        .collect()
}

fn shows(app: &App, kind: char, line: &str) -> bool {
    app.compare_diff_lines
        .iter()
        .any(|(k, text)| *k == kind && text == line)
}

impl Fixture {
    fn read(&self, file: usize) -> String {
        std::fs::read_to_string(self.root.join(if file == 0 { "a.txt" } else { "b.txt" })).unwrap()
    }

    /// Wait until the shown comparison describes the focused buffer.
    fn compared(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            // Redraws sync views and schedule comparisons of changed buffers.
            self.app.sync_duplicate_file_tabs();
            self.app
                .wait_for_background(Duration::from_secs(15), |app| {
                    !app.diff_tabs.refresh_running && !app.bg_git_compare_running
                });
            let editor = self.app.editor().unwrap();
            if self.app.compare_diff_target_version == Some(editor.content_version)
                && !self
                    .app
                    .diff_tabs
                    .dirty
                    .contains(&self.app.active_diff_tab_id().unwrap())
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "comparison never followed the buffer"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn unstaged_diff_edits_open_the_file_in_the_background_and_save_to_disk() {
    for remote in [false, true] {
        let mut f = Fixture::new(remote);
        let (diff_tab, id) = f.open(0, false);
        f.app.sync_duplicate_file_tabs();
        assert!(!f.app.editor().unwrap().read_only, "remote: {remote}");
        assert!(file_tabs(&f.app, &f.paths[0]).is_empty());

        key(&mut f.app, KeyCode::End, KeyModifiers::NONE);
        type_text(&mut f.app, " edited");

        // The diff stays focused; a file tab now holds the unsaved text.
        assert_eq!(f.app.active_tab, diff_tab);
        assert_eq!(f.app.active_diff_tab_id(), Some(id));
        let files = file_tabs(&f.app, &f.paths[0]);
        assert_eq!(files, vec![diff_tab + 1], "remote: {remote}");
        let file = &f.app.tabs[files[0]];
        assert!(file.has_unsaved_changes());
        assert!(file.editor.same_document(&f.app.tabs[diff_tab].editor));
        f.app.tabs[files[0]].editor.refresh_document();
        assert_eq!(
            f.app.tabs[files[0]].editor.rope.to_string(),
            "worktree edited\n"
        );
        assert_eq!(f.read(0), "worktree\n");

        // The comparison follows the buffer against the unchanged index.
        f.compared();
        assert!(shows(&f.app, '-', "original"));
        assert!(shows(&f.app, '+', "worktree edited"));

        // Ctrl+S from the diff writes the working tree through the file tab.
        key(&mut f.app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        f.app.wait_for_background(Duration::from_secs(15), |app| {
            app.pending_file_saves.is_empty() && !app.editor().unwrap().modified
        });
        assert_eq!(f.read(0), "worktree edited\n", "remote: {remote}");
        f.app.sync_duplicate_file_tabs();
        assert!(!f.app.tabs[files[0]].has_unsaved_changes());
        assert_eq!(f.app.active_tab, diff_tab);
    }
}

#[test]
fn unstaged_diff_shares_an_open_file_tab_and_its_undo_history() {
    let mut f = Fixture::new(false);
    f.app.open_file(&f.paths[0]);
    f.app.wait_for_background(Duration::from_secs(5), |app| {
        !app.editor().unwrap().bg_loading
    });
    f.app.editor_mut().unwrap().insert_char('!');
    let (diff_tab, _) = f.open(0, false);
    f.compared();
    let file = file_tabs(&f.app, &f.paths[0])[0];
    assert!(
        f.app.tabs[diff_tab]
            .editor
            .same_document(&f.app.tabs[file].editor)
    );
    // The unsaved buffer, not the disk, is the working-tree side.
    assert_eq!(f.app.editor().unwrap().rope.to_string(), "!worktree\n");
    assert!(shows(&f.app, '+', "!worktree"));

    // The diff keeps its own caret, here at the start of the file.
    type_text(&mut f.app, "?");
    assert_eq!(file_tabs(&f.app, &f.paths[0]), vec![file]);
    f.app.tabs[file].editor.refresh_document();
    assert_eq!(f.app.tabs[file].editor.rope.to_string(), "?!worktree\n");
    f.compared();
    assert!(shows(&f.app, '+', "?!worktree"));

    // Undo is the document's: it reaches the file tab too.
    key(&mut f.app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    f.app.tabs[file].editor.refresh_document();
    assert_eq!(f.app.tabs[file].editor.rope.to_string(), "!worktree\n");
    f.compared();
    assert!(shows(&f.app, '+', "!worktree"));
}

#[test]
fn discarding_the_file_tab_returns_the_diff_to_the_working_tree() {
    let mut f = Fixture::new(false);
    let (diff_tab, id) = f.open(0, false);
    f.app.sync_duplicate_file_tabs();
    type_text(&mut f.app, "draft ");
    let file = file_tabs(&f.app, &f.paths[0])[0];
    f.app.force_close_tab(file);
    f.app.sync_duplicate_file_tabs();
    assert!(!f.app.diff_tabs.linked.contains(&id));
    let editor = &f.app.tabs[diff_tab].editor;
    assert!(!editor.modified);
    assert_eq!(editor.rope.to_string(), "worktree\n");
    f.compared();
    assert!(shows(&f.app, '+', "worktree"));
    assert!(!shows(&f.app, '+', "draft worktree"));
    assert_eq!(f.read(0), "worktree\n");

    // Editing again opens a fresh file tab rather than reviving the draft.
    key(&mut f.app, KeyCode::Home, KeyModifiers::NONE);
    type_text(&mut f.app, "x");
    let file = file_tabs(&f.app, &f.paths[0])[0];
    f.app.tabs[file].editor.refresh_document();
    assert_eq!(f.app.tabs[file].editor.rope.to_string(), "xworktree\n");
}

#[test]
fn deleted_files_have_no_editable_side() {
    let mut f = Fixture::new(false);
    // A staged deletion has no staged text to edit.
    let repo = git2::Repository::open(&f.root).unwrap();
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new("a.txt")).unwrap();
    index.write().unwrap();
    std::fs::remove_file(f.root.join("a.txt")).unwrap();
    f.app.open_source_control_diff_in_repository(
        &f.paths[0],
        true,
        true,
        Some(f.app.explorer.root.clone()),
    );
    f.settle();
    f.app.sync_duplicate_file_tabs();
    assert!(f.app.editor().unwrap().read_only);
    type_text(&mut f.app, "x");
    assert!(!f.app.tabs[f.app.active_tab].has_unsaved_changes());

    std::fs::remove_file(f.root.join("b.txt")).unwrap();
    f.app.open_source_control_diff_in_repository(
        &f.paths[1],
        true,
        false,
        Some(f.app.explorer.root.clone()),
    );
    f.settle();
    f.app.sync_duplicate_file_tabs();
    assert!(f.app.editor().unwrap().read_only);
}

#[test]
fn edits_made_while_a_comparison_is_prepared_supersede_it() {
    let mut f = Fixture::new(false);
    let (_, id) = f.open(0, false);
    f.app.sync_duplicate_file_tabs();
    type_text(&mut f.app, "a");
    // A refresh for "a" is in flight; the next edit arrives before it lands.
    assert!(f.app.diff_tabs.refresh_running);
    f.app.editor_mut().unwrap().insert_char('b');
    f.compared();
    assert!(shows(&f.app, '+', "abworktree"));
    assert!(f.app.diff_tabs.linked.contains(&id));
}

#[test]
fn edited_diff_renders_as_unsaved_working_tree_beside_its_file_tab() {
    let mut f = Fixture::new(false);
    f.open(0, false);
    f.app.sync_duplicate_file_tabs();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 24)).unwrap();
    let mut screen = |app: &mut App| {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let before = screen(&mut f.app);
    assert!(!before.contains("Read-only"), "{before}");
    type_text(&mut f.app, "new ");
    f.compared();
    let after = screen(&mut f.app);
    if std::env::var_os("VT_PRINT_DIFF_EDIT").is_some() {
        println!("{after}");
    }
    assert!(after.contains("Working Tree (unsaved)"), "{after}");
    assert!(after.contains("new worktree"), "{after}");
}

impl Fixture {
    fn staged_text(&self, file: usize) -> String {
        let repo = git2::Repository::open(&self.root).unwrap();
        let index = repo.index().unwrap();
        let name = if file == 0 { "a.txt" } else { "b.txt" };
        let entry = index.get_path(Path::new(name), 0).unwrap();
        String::from_utf8(repo.find_blob(entry.id).unwrap().content().to_vec()).unwrap()
    }

    /// `git add`, recording the working file's stat data in the index.
    fn add(&self, file: usize) {
        let repo = git2::Repository::open(&self.root).unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_path(Path::new(if file == 0 { "a.txt" } else { "b.txt" }))
            .unwrap();
        index.write().unwrap();
    }

    fn saved_index(&mut self) {
        self.app
            .wait_for_background(Duration::from_secs(15), |app| {
                app.diff_tabs.index_writes.is_empty()
            });
        self.settle();
    }
}

#[test]
fn staged_diff_edits_save_into_the_index_and_leave_the_working_tree() {
    for remote in [false, true] {
        let mut f = Fixture::new(remote);
        f.stage(0, "staged\n");
        let (tab, _) = f.open(0, true);
        f.app.sync_duplicate_file_tabs();
        assert!(!f.app.editor().unwrap().read_only, "remote: {remote}");

        type_text(&mut f.app, "x");
        // The edit belongs to the index: no file tab, but the tab is unsaved.
        assert!(file_tabs(&f.app, &f.paths[0]).is_empty());
        assert!(f.app.tabs[tab].has_unsaved_changes());
        assert_eq!(f.app.unsaved_file_count(), 1);
        f.compared();
        assert!(shows(&f.app, '-', "original"));
        assert!(shows(&f.app, '+', "xstaged"));

        key(&mut f.app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        f.saved_index();
        assert_eq!(f.staged_text(0), "xstaged\n", "remote: {remote}");
        assert_eq!(f.read(0), "worktree\n");
        assert!(!f.app.tabs[tab].has_unsaved_changes());
        assert_eq!(f.app.active_tab, tab);

        // The unstaged comparison now starts from the saved staged text.
        f.open(0, false);
        f.compared();
        assert_eq!(f.app.compare_base_content.as_deref(), Some("xstaged\n"));
    }
}

#[test]
fn saving_staged_text_of_equal_size_still_shows_the_working_tree_change() {
    let mut f = Fixture::new(false);
    f.add(0);
    let (_, _) = f.open(0, true);
    f.app.sync_duplicate_file_tabs();
    key(&mut f.app, KeyCode::Delete, KeyModifiers::NONE);
    type_text(&mut f.app, "W");
    key(&mut f.app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    f.saved_index();
    assert_eq!(f.staged_text(0), "Worktree\n");
    // The old entry's stat data matched the file; it must not hide the change.
    let repo = git2::Repository::open(&f.root).unwrap();
    let status = repo.status_file(Path::new("a.txt")).unwrap();
    assert!(status.contains(git2::Status::WT_MODIFIED), "{status:?}");
    assert!(status.contains(git2::Status::INDEX_MODIFIED), "{status:?}");
}

#[test]
fn staged_edits_survive_index_changes_and_close_asks_to_save() {
    let mut f = Fixture::new(false);
    f.stage(0, "staged\n");
    let (tab, id) = f.open(0, true);
    f.app.sync_duplicate_file_tabs();
    type_text(&mut f.app, "mine ");

    // Someone stages other text meanwhile: the buffer is kept, not replaced.
    f.stage(0, "theirs\n");
    f.app
        .refresh_source_control_diff_git_changed(&[f.paths[0].clone()].into_iter().collect());
    f.compared();
    assert_eq!(f.app.editor().unwrap().rope.to_string(), "mine staged\n");
    assert!(shows(&f.app, '+', "mine staged"));
    assert!(f.app.tabs[tab].has_unsaved_changes());

    // Closing asks first; Save writes the index (the last save wins).
    f.app.close_tab(tab);
    assert!(f.app.confirm_close_active);
    crate::input_pickers::handle_confirm_close_key(&mut f.app, KeyCode::Char('y'));
    assert!(!f.app.tabs.iter().any(|tab| tab.kind == TabKind::Diff(id)));
    assert_eq!(f.staged_text(0), "mine staged\n");
    assert_eq!(f.read(0), "worktree\n");

    // Discarding leaves the index alone.
    let (tab, _) = f.open(0, true);
    f.app.sync_duplicate_file_tabs();
    type_text(&mut f.app, "drop ");
    f.app.close_tab(tab);
    crate::input_pickers::handle_confirm_close_key(&mut f.app, KeyCode::Char('n'));
    assert_eq!(f.staged_text(0), "mine staged\n");
}

#[test]
fn quitting_saves_staged_edits_or_refuses_to_keep_them() {
    let mut f = Fixture::new(false);
    f.stage(0, "staged\n");
    f.open(0, true);
    f.app.sync_duplicate_file_tabs();
    type_text(&mut f.app, "q");

    f.app.exit_confirm_active = true;
    let keep = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE);
    assert_eq!(
        crate::input_dialogs::handle_exit_confirm_key(&mut f.app, keep),
        Some(false)
    );
    assert!(
        f.app
            .modal
            .error
            .as_deref()
            .is_some_and(|e| e.contains("staged"))
    );
    assert!(!f.app.exit_keep_unsaved_quit);

    crate::input_dialogs::save_text_documents_before_exit(&mut f.app).unwrap();
    assert_eq!(f.staged_text(0), "qstaged\n");
    assert_eq!(f.app.unsaved_file_count(), 0);
}

#[test]
fn vim_write_quit_in_a_staged_diff_writes_the_index_not_the_file() {
    let mut f = Fixture::new(false);
    f.stage(0, "staged\n");
    f.app.open_file(&f.paths[1]);
    f.app.wait_for_background(Duration::from_secs(5), |app| {
        !app.editor().unwrap().bg_loading
    });
    f.open(0, true);
    f.app.sync_duplicate_file_tabs();
    type_text(&mut f.app, "v");
    crate::vim::app_host::act_on(&mut f.app, crate::vim::Act::WriteQuit { force: false }).unwrap();
    assert_eq!(f.staged_text(0), "vstaged\n");
    assert_eq!(f.read(0), "worktree\n");
}

/// Draw the window and return where `text` first appears on screen.
fn draw_and_find(app: &mut App, text: &str) -> (u16, u16) {
    // A hover tooltip from an earlier step could cover the text.
    app.mouse_position_known = false;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 20)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let code = app.code_area.unwrap();
    for y in code.y..code.bottom() {
        let row: Vec<&str> = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        for x in code.x..buffer.area.width {
            let tail = row[x as usize..].concat();
            if tail.starts_with(text) {
                return (x, y);
            }
        }
    }
    let screen = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    panic!("{text} is not on screen (code area {code:?}):\n{screen}");
}

/// Move the mouse there, as the event loop does.
fn hover(app: &mut App, (column, row): (u16, u16)) {
    crate::mouse::handle_mouse(
        app,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    );
}

#[test]
fn inline_diff_edits_target_lines_and_keeps_deleted_lines_read_only() {
    let mut f = Fixture::new(false);
    let (diff_tab, _) = f.open(0, false);
    f.app.diff_mode = DiffMode::Inline;
    f.app.sync_duplicate_file_tabs();

    let at = draw_and_find(&mut f.app, "worktree");
    click(&mut f.app, at.0 + 4, at.1);
    assert!(!f.app.diff_selection_owns_cursor());
    type_text(&mut f.app, "_");
    assert_eq!(f.app.active_tab, diff_tab);
    let file = file_tabs(&f.app, &f.paths[0])[0];
    f.app.tabs[file].editor.refresh_document();
    assert_eq!(f.app.tabs[file].editor.rope.to_string(), "work_tree\n");
    f.compared();
    assert!(shows(&f.app, '+', "work_tree"));

    // Deleted text has no place in the buffer.
    let at = draw_and_find(&mut f.app, "original");
    click(&mut f.app, at.0 + 2, at.1);
    assert!(f.app.diff_selection_owns_cursor());
    type_text(&mut f.app, "x");
    f.app.tabs[file].editor.refresh_document();
    assert_eq!(f.app.tabs[file].editor.rope.to_string(), "work_tree\n");
}

#[test]
fn block_buttons_revert_and_stage_blocks_in_both_layouts() {
    for mode in [DiffMode::SideBySide, DiffMode::Inline] {
        let mut f = Fixture::new(false);
        f.stage(0, "one\ntwo\nthree\n");
        f.write(0, "one\nTWO\nthree\nfour\n");
        f.open(0, false);
        f.app.diff_mode = mode;
        f.app.sync_duplicate_file_tabs();

        // Buttons show only while a block is hovered.
        let at = draw_and_find(&mut f.app, "three");
        hover(&mut f.app, at);
        assert_eq!(f.app.diff_block_button(BlockAction::Revert), None);
        let at = draw_and_find(&mut f.app, "TWO");
        hover(&mut f.app, at);
        let revert = f.app.diff_block_button(BlockAction::Revert).unwrap();
        let stage = f.app.diff_block_button(BlockAction::Stage).unwrap();
        for button in [revert, stage] {
            assert_eq!((button.width, button.height), (3, 1));
            // They cover line numbers, never the editable text.
            assert!(button.right() <= f.app.code_area.unwrap().x);
        }
        assert_eq!(stage.x, revert.right() + 1, "one cell apart");
        // Every column from the code to the buttons keeps them in place.
        for x in (revert.x..=at.0).rev() {
            hover(&mut f.app, (x, revert.y));
            assert_eq!(f.app.diff_block_button(BlockAction::Revert), Some(revert));
        }
        // Every cell of both buttons is part of the button.
        for (action, button) in [(BlockAction::Revert, revert), (BlockAction::Stage, stage)] {
            for position in button.positions() {
                hover(&mut f.app, (position.x, position.y));
                let (_, hovered) = f.app.diff_block_buttons_at(position.x, position.y).unwrap();
                assert_eq!(hovered, Some(action));
                assert_eq!(f.app.diff_block_button(BlockAction::Revert), Some(revert));
            }
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 20)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut f.app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let painted: String = (revert.x..stage.right())
            .map(|x| buffer[(x, revert.y)].symbol())
            .collect();
        assert_eq!(painted, " ↶   + ");

        click(&mut f.app, revert.right() - 1, revert.bottom() - 1);
        f.app.sync_duplicate_file_tabs();
        let file = file_tabs(&f.app, &f.paths[0])[0];
        f.app.tabs[file].editor.refresh_document();
        assert_eq!(
            f.app.tabs[file].editor.rope.to_string(),
            "one\ntwo\nthree\nfour\n",
            "inline: {}",
            mode == DiffMode::Inline
        );
        // Undo is one step.
        key(&mut f.app, KeyCode::Char('z'), KeyModifiers::CONTROL);
        f.app.tabs[file].editor.refresh_document();
        assert_eq!(
            f.app.tabs[file].editor.rope.to_string(),
            "one\nTWO\nthree\nfour\n"
        );

        // Stage the appended line from the unsaved buffer.
        f.compared();
        let at = draw_and_find(&mut f.app, "four");
        hover(&mut f.app, at);
        let stage = f.app.diff_block_button(BlockAction::Stage).unwrap();
        click(&mut f.app, stage.x, stage.y);
        f.saved_index();
        assert_eq!(
            f.staged_text(0),
            "one\ntwo\nthree\nfour\n",
            "inline: {}",
            mode == DiffMode::Inline
        );
        assert_eq!(f.read(0), "one\nTWO\nthree\nfour\n");
    }
}

#[test]
fn unstage_block_writes_head_text_into_the_index() {
    let mut f = Fixture::new(false);
    f.stage(0, "staged\n");
    f.open(0, true);
    f.app.sync_duplicate_file_tabs();
    let at = draw_and_find(&mut f.app, "staged");
    hover(&mut f.app, at);
    let unstage = f.app.diff_block_button(BlockAction::Unstage).unwrap();
    click(&mut f.app, unstage.x, unstage.y);
    f.saved_index();
    assert_eq!(f.staged_text(0), "original\n");
    assert_eq!(f.read(0), "worktree\n");
}
