use super::{commit_fixture_files, init_git_fixture, make_clean_file_tab};
use crate::app::{App, DiffMode, Tab, TabKind};
use crate::editor::Editor;
use ratatui::{Terminal, backend::TestBackend};
use std::{path::PathBuf, time::Duration};

const BASE: &str = "fn demo() {\n    let message = \"before\";\n    // comment\n}\n";
const INDEX: &str = "fn demo() {\n    let message = \"staged\";\n    // comment\n}\n";
const WORKING: &str = "fn demo() {\n    let message = \"working\";\n    // comment\n}\n";

fn fixture() -> (tempfile::TempDir, PathBuf, App) {
    let (dir, path, mut app) = fixture_with_source(BASE, INDEX, WORKING);
    app.execute_editor_command(&crate::app_menu::language_command_id("Rust"));
    (dir, path, app)
}

fn fixture_with_source(
    base: &str,
    index_text: &str,
    working: &str,
) -> (tempfile::TempDir, PathBuf, App) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script");
    std::fs::write(&path, base).unwrap();
    init_git_fixture(dir.path());
    commit_fixture_files(dir.path(), &["script"], "initial");
    std::fs::write(&path, index_text).unwrap();
    let repo = git2::Repository::open(dir.path()).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("script")).unwrap();
    index.write().unwrap();
    std::fs::write(&path, working).unwrap();
    let mut app = App::new(dir.path().to_owned());
    app.tabs = vec![make_clean_file_tab(&path, working)];
    app.active_tab = 0;
    (dir, path, app)
}

fn settle_diff(app: &mut App) {
    app.wait_for_background(Duration::from_secs(5), |app| {
        !app.editor().unwrap().bg_loading
            && !app.diff_tabs.refresh_running
            && app.should_render_diff_for_active_editor()
    });
}

#[test]
fn distant_review_hunks_get_local_colors_until_the_exact_parse_catches_up() {
    // Force the parser past its hidden-line batch limit. The block comment
    // starts outside the three lines of context shown by Review mode.
    let prefix = format!("{}/*\na\nb\nc\nd\n", "\n".repeat(8300));
    let old = format!("{prefix}let old = 1;\n*/\nfn after() {{}}\n");
    let new = format!("{prefix}let new = 2;\n*/\nfn after() {{}}\n");
    let (_dir, _, mut app) = fixture_with_source(&old, &old, &new);
    app.execute_editor_command(&crate::app_menu::language_command_id("Rust"));
    app.syntax_theme = "dark-plus".into();
    app.toggle_review_mode();
    app.wait_for_background(Duration::from_secs(10), |app| {
        app.source_control_files.len() == 1 && !app.bg_git_status_running
    });
    app.sync_review_queue();
    settle_diff(&mut app);
    app.prepare_review_patch();
    let line = prefix.lines().count();
    let row = app
        .diff_render_cache
        .rows
        .iter()
        .find(|r| r.right_line == Some(line))
        .unwrap();
    let hash = row.right_highlight_hash();
    let path = app.editor().unwrap().highlight_path().to_owned();
    let language = app
        .editor()
        .unwrap()
        .syntax_language_token()
        .unwrap()
        .to_owned();
    let exact = |app: &App| {
        app.highlighter.highlighted_fragment_by_hash_if_cached(
            hash,
            line,
            Some(&path),
            Some(&language),
            &app.syntax_theme,
        )
    };
    assert!(exact(&app).is_none());
    let first = app
        .highlighter
        .diff_fragment_for_display(hash, line, Some(&path), Some(&language), &app.syntax_theme)
        .expect("the distant change must have colors before the viewport job");
    app.refresh_visible_highlights_async();
    app.wait_for_background(Duration::from_secs(15), |app| exact(app).is_some());
    assert_eq!(first, exact(&app).unwrap());
}

#[test]
fn review_and_commit_diffs_have_syntax_on_the_first_frame() {
    // The working tree starts with a deletion, then the staged diff changes a string.
    let working = INDEX.split_once('\n').unwrap().1;
    let (dir, _, mut app) = fixture_with_source(BASE, INDEX, working);
    app.execute_editor_command(&crate::app_menu::language_command_id("Rust"));
    app.syntax_theme = "dark-plus".into();
    let mut terminal = Terminal::new(TestBackend::new(150, 40)).unwrap();
    let check = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        // Check before drawing or scheduling the normal viewport job.
        let editor = app.editor().unwrap();
        let mut colored = false;
        for row in app.diff_render_cache.rows.iter() {
            for (line, _, hash) in row.highlight_candidates() {
                let Some(line) = line else { continue };
                let spans = app
                    .highlighter
                    .diff_fragment_for_display(
                        hash,
                        line,
                        Some(editor.highlight_path()),
                        editor.syntax_language_token(),
                        &app.syntax_theme,
                    )
                    .expect("the diff must arrive with both revisions highlighted");
                colored |= spans
                    .windows(2)
                    .any(|pair| pair[0].0.foreground != pair[1].0.foreground);
            }
        }
        assert!(colored);
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let code = app.code_area.unwrap();
        let colors = |buffer: &ratatui::buffer::Buffer| {
            (code.y..code.bottom())
                .flat_map(|y| (code.x..code.right()).map(move |x| (x, y)))
                .filter_map(|pos| {
                    let cell = &buffer[pos];
                    (!cell.symbol().trim().is_empty()).then_some(cell.fg)
                })
                .collect::<Vec<_>>()
        };
        let first = colors(terminal.backend().buffer());
        assert!(first.windows(2).any(|pair| pair[0] != pair[1]));
        app.refresh_visible_highlights_async();
        app.wait_for_background(Duration::from_secs(5), |app| {
            !app.background.has_active_jobs() && !app.background.has_pending_results()
        });
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        assert_eq!(first, colors(terminal.backend().buffer()));
    };

    app.toggle_review_mode();
    app.wait_for_background(Duration::from_secs(5), |app| {
        app.source_control_files.len() == 2 && !app.bg_git_status_running
    });
    app.sync_review_queue();
    settle_diff(&mut app);
    check(&mut app, &mut terminal);
    app.inspect_review_version(0, true);
    settle_diff(&mut app);
    check(&mut app, &mut terminal);
    app.exit_review_mode();

    let hash = git2::Repository::open(dir.path())
        .unwrap()
        .head()
        .unwrap()
        .target()
        .unwrap()
        .to_string();
    app.open_commit_details(
        dir.path().to_owned(),
        crate::commit_details::CommitData {
            hash,
            ..Default::default()
        },
    );
    app.wait_for_background(Duration::from_secs(5), |app| !app.commit_details.loading);
    app.commit_details.review.collapsed.clear();
    app.request_commit_diff();
    app.wait_for_background(Duration::from_secs(5), |app| {
        app.commit_details.diff_full_cache.is_some()
    });
    check(&mut app, &mut terminal);
}

#[test]
fn stash_pop_keeps_unchanged_visible_lines_highlighted_during_reload() {
    for open_diff in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("main.rs");
        let base: String = (0..160)
            .map(|line| format!("fn item_{line}() {{ let value = {line}; }}\n"))
            .collect();
        std::fs::write(&path, &base).unwrap();
        let mut repo = init_git_fixture(dir.path());
        commit_fixture_files(dir.path(), &["main.rs"], "initial");
        let insert_at = base.match_indices('\n').nth(99).unwrap().0 + 1;
        let mut restored = base.clone();
        restored.insert_str(insert_at, &"const RESTORED: usize = 7;\n".repeat(32));
        std::fs::write(&path, &restored).unwrap();
        let signature = repo.signature().unwrap();
        repo.stash_save(&signature, "restore lines below the viewport", None)
            .unwrap();

        let mut app = App::new(dir.path().to_owned());
        app.source_control_enabled = true;
        app.enable_preview_tabs = false;
        app.syntax_theme = "dark-plus".into();
        app.colors.ui.preserve_theme_colors = true;
        app.cursor_visible = false;
        app.sticky_scroll = false;
        app.show_minimap = false;
        app.open_file(&path);
        let timeout = Duration::from_secs(10);
        app.wait_for_background(timeout, |app| app.editor().unwrap().rope == base);
        app.refresh_visible_highlights_async();
        app.wait_for_background(timeout, |app| !app.background.has_active_jobs());

        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        let colors = |terminal: &mut Terminal<TestBackend>, app: &mut App| {
            terminal
                .draw(|frame| crate::ui_editor::draw_editor(frame, app, frame.area()))
                .unwrap();
            let area = app.code_area.unwrap();
            let buffer = terminal.backend().buffer();
            (area.y..area.bottom())
                .map(|row| {
                    let keyword = &buffer[(area.x, row)];
                    let name = &buffer[(area.x + 3, row)];
                    assert_eq!(keyword.symbol(), "f");
                    assert_eq!(name.symbol(), "i");
                    (keyword.fg, name.fg)
                })
                .collect::<Vec<_>>()
        };
        let before = colors(&mut terminal, &mut app);
        assert!(before.iter().all(|(keyword, name)| keyword != name));

        if open_diff {
            app.open_source_control_diff_tab(&path, false, false);
            settle_diff(&mut app);
        }
        app.execute_palette_command("git_stash_pop");
        app.wait_for_background(timeout, |app| {
            !app.bg_git_action_running && app.tabs[0].editor.rope == restored
        });
        if open_diff {
            app.close_tab(app.active_tab);
        }
        app.refresh_visible_highlights_async();
        // Paint before accepting new syntax batches. These rows were visible
        // before the reload and are unchanged in the new source.
        assert_eq!(
            colors(&mut terminal, &mut app),
            before,
            "open_diff={open_diff}"
        );

        app.editor_mut().unwrap().scroll_offset = 100;
        app.refresh_visible_highlights_async();
        app.wait_for_background(timeout, |app| !app.background.has_active_jobs());
        terminal
            .draw(|frame| crate::ui_editor::draw_editor(frame, &mut app, frame.area()))
            .unwrap();
        let area = app.code_area.unwrap();
        let buffer = terminal.backend().buffer();
        let keyword = &buffer[(area.x, area.y)];
        let number = &buffer[(area.x + 24, area.y)];
        assert_eq!(keyword.symbol(), "c");
        assert_eq!(number.symbol(), "7");
        assert_ne!(keyword.fg, number.fg);
    }
}

fn assert_syntax_in_both_layouts(app: &mut App) {
    app.show_minimap = false;
    app.sticky_scroll = false;
    app.cursor_visible = false;
    app.syntax_theme = "dark-plus".into();
    app.editor_mut().unwrap().scroll_offset = 0;
    app.diff_mode = DiffMode::Inline;
    let mut terminal = Terminal::new(TestBackend::new(140, 12)).unwrap();
    terminal
        .draw(|frame| crate::ui_diff_display::draw_inline_diff(frame, app, frame.area()))
        .unwrap();
    app.refresh_visible_highlights_async();
    app.wait_for_background(Duration::from_secs(5), |app| {
        let editor = app.editor().unwrap();
        app.diff_render_cache.rows.iter().all(|row| {
            [
                (row.left_line, row.left_highlight_hash()),
                (row.right_line, row.right_highlight_hash()),
            ]
            .into_iter()
            .all(|(line, hash)| {
                line.is_none_or(|line| {
                    app.highlighter
                        .highlighted_fragment_by_hash_if_cached(
                            hash,
                            line,
                            editor.syntax_file_path(),
                            editor.syntax_language_token(),
                            &app.syntax_theme,
                        )
                        .is_some()
                })
            })
        })
    });
    for mode in [DiffMode::Inline, DiffMode::SideBySide] {
        app.diff_mode = mode;
        terminal
            .draw(|frame| match mode {
                DiffMode::Inline => {
                    crate::ui_diff_display::draw_inline_diff(frame, app, frame.area())
                }
                _ => crate::ui_diff_display::draw_side_by_side_diff(frame, app, frame.area()),
            })
            .unwrap();
        let mut areas = vec![(
            app.code_area.unwrap(),
            if mode == DiffMode::SideBySide { 2 } else { 0 },
        )];
        if mode == DiffMode::SideBySide {
            areas.push((app.diff_left_code_area.unwrap(), 0));
        }
        for (area, prefix) in areas {
            let buffer = terminal.backend().buffer();
            let keyword = &buffer[(area.x + prefix, area.y)];
            let name = &buffer[(area.x + prefix + 3, area.y)];
            assert_eq!(keyword.symbol(), "f");
            assert_eq!(name.symbol(), "d");
            assert_ne!(
                keyword.fg, name.fg,
                "the selected language must color each diff pane"
            );
        }
    }
}

#[test]
fn extensionless_source_control_diff_inherits_language_in_both_layouts_and_panes() {
    for staged in [false, true] {
        for split in [false, true] {
            let (_dir, path, mut app) = fixture();
            if split {
                app.tabs.push(Tab::new_file(Editor::new()));
                app.create_split_group(1);
            }
            app.open_source_control_diff_tab(&path, false, staged);
            settle_diff(&mut app);
            assert_eq!(app.editor().unwrap().syntax_language_token(), Some("Rust"));
            assert_syntax_in_both_layouts(&mut app);
        }
    }
}

#[test]
fn scrolling_a_diff_only_highlights_rows_missing_from_the_cache() {
    use std::rc::Rc;

    let suffix = (0..180)
        .map(|line| format!("fn line_{line}() {{}}\n"))
        .collect::<String>();
    let (_dir, path, mut app) = fixture_with_source(
        &(BASE.to_owned() + &suffix),
        &(INDEX.to_owned() + &suffix),
        &(WORKING.to_owned() + &suffix),
    );
    app.execute_editor_command(&crate::app_menu::language_command_id("Rust"));
    app.open_source_control_diff_tab(&path, false, false);
    settle_diff(&mut app);
    app.diff_mode = DiffMode::SideBySide;
    let cache = app.diff_render_cache.clone();
    let lookup = |app: &App, line| {
        let row = &cache.rows[cache.aligned_row_for_target_line(line)];
        app.highlighter.highlighted_fragment_by_hash_if_cached(
            row.right_highlight_hash(),
            line,
            Some(&path),
            Some("Rust"),
            &app.syntax_theme,
        )
    };
    let editor = app.editor_mut().unwrap();
    editor.scroll_offset = 0;
    editor.viewport_height = 24;
    app.refresh_visible_highlights_async();
    app.wait_for_background(Duration::from_secs(5), |app| lookup(app, 60).is_some());
    let before = lookup(&app, 60).unwrap();
    assert!(lookup(&app, 100).is_none());

    app.editor_mut().unwrap().scroll_offset = 45;
    app.refresh_visible_highlights_async();
    app.wait_for_background(Duration::from_secs(5), |app| lookup(app, 100).is_some());
    assert!(Rc::ptr_eq(&before, &lookup(&app, 60).unwrap()));
}

#[test]
fn loading_a_source_control_diff_keeps_the_visible_working_files_syntax_cache() {
    use crate::app::SplitDirection;
    use std::rc::Rc;

    for staged in [false, true] {
        let (_dir, path, mut app) = fixture();
        app.syntax_theme = "dark-plus".into();
        app.cursor_visible = false;
        app.show_minimap = false;
        app.sticky_scroll = false;
        app.show_breadcrumbs = false;
        app.colors.ui.preserve_theme_colors = true;
        // A saved working file can have a newer edit counter than the newly
        // opened diff snapshot, even when both currently contain the same text.
        app.editor_mut().unwrap().content_version = 7;
        let rope = app.editor().unwrap().rope.clone();
        let job = app
            .highlighter
            .prepare_job(
                &rope,
                &path,
                7,
                None,
                0..rope.len_lines(),
                Some("Rust"),
                &app.syntax_theme,
            )
            .unwrap();
        let (syntaxes, themes) = app.highlighter.shared_sets();
        assert!(
            app.highlighter
                .apply_batch(job.run(&rope, &syntaxes, &themes, || false))
        );
        app.editor_mut().unwrap().syntax_dirty_from = None;
        app.editor_mut().unwrap().syntax_dirty_through = None;
        let source_spans = app
            .highlighter
            .highlighted_line_by_index_if_cached(0, Some(&path), Some("Rust"), &app.syntax_theme, 7)
            .unwrap()
            .0;
        app.refresh_visible_highlights_async();
        app.tabs.push(Tab::new_file(Editor::new()));
        app.create_split_group_dir(1, SplitDirection::Horizontal);

        // Hold comparison dispatch to expose the interval between the disk
        // read and the diff being ready. An event-loop visit happens here too.
        app.workspace_visible = false;
        app.open_source_control_diff_tab(&path, false, staged);
        app.wait_for_background(Duration::from_secs(5), |app| {
            !app.editor().unwrap().bg_loading
        });
        assert!(app.pending_git_compare_path.is_some());
        assert!(!app.should_render_diff_for_active_editor());
        app.refresh_visible_highlights_async();
        let pending = app
            .highlighter
            .highlighted_line_by_index_if_cached(0, Some(&path), Some("Rust"), &app.syntax_theme, 7)
            .expect("a loading diff must not replace the regular editor's syntax cache")
            .0;
        assert!(Rc::ptr_eq(&source_spans, &pending));
        assert!(
            app.visible_highlight_key.is_none(),
            "pending diff snapshots need no document job"
        );

        app.workspace_visible = true;
        app.start_pending_git_compare_for_path(&path);
        settle_diff(&mut app);
        assert_syntax_in_both_layouts(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(180, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let area = app.groups[0].code_area.unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(area.x + 1, area.y)].symbol(), "n");
        assert_eq!(buffer[(area.x + 3, area.y)].symbol(), "d");
        assert_ne!(
            buffer[(area.x + 1, area.y)].fg,
            buffer[(area.x + 3, area.y)].fg,
            "the untouched regular file pane must retain syntax colors"
        );
        let completed = app
            .highlighter
            .highlighted_line_by_index_if_cached(0, Some(&path), Some("Rust"), &app.syntax_theme, 7)
            .unwrap()
            .0;
        assert!(Rc::ptr_eq(&source_spans, &completed));
        for group in [0, 1, 0, 1] {
            app.switch_group(group);
            app.refresh_visible_highlights_async();
            app.poll_background_results();
            let after = app
                .highlighter
                .highlighted_line_by_index_if_cached(
                    0,
                    Some(&path),
                    Some("Rust"),
                    &app.syntax_theme,
                    7,
                )
                .expect("focusing either pane must preserve the working file's cached colors")
                .0;
            assert!(Rc::ptr_eq(&source_spans, &after));
        }
    }
}

#[test]
fn scrolling_an_inactive_diff_highlights_fragments_without_replacing_working_file_colors() {
    use crate::app::SplitDirection;
    use std::{rc::Rc, sync::Arc};

    let suffix = "fn unchanged() {}\n".repeat(200);
    for mode in [DiffMode::Inline, DiffMode::SideBySide] {
        let (_dir, path, mut app) = fixture_with_source(
            &(BASE.to_owned() + &suffix),
            &(INDEX.to_owned() + &suffix),
            &(WORKING.to_owned() + &suffix),
        );
        app.execute_editor_command(&crate::app_menu::language_command_id("Rust"));
        app.editor_mut().unwrap().content_version = 7;
        app.preferred_diff_mode = mode;
        app.refresh_visible_highlights_async();
        app.wait_for_background(Duration::from_secs(5), |app| {
            app.highlighter.document_state_converged(&path, 7)
                && !app.background.has_active_jobs()
                && !app.background.has_pending_results()
        });
        let source_spans = app
            .highlighter
            .highlighted_line_by_index_if_cached(0, Some(&path), Some("Rust"), &app.syntax_theme, 7)
            .unwrap()
            .0;
        app.tabs.push(Tab::new_file(Editor::new()));
        app.create_split_group_dir(1, SplitDirection::Horizontal);
        app.open_source_control_diff_tab(&path, false, false);
        settle_diff(&mut app);
        let cache = Arc::clone(&app.diff_render_cache);
        let row = &cache.rows[0];
        let first_line = row.right_line.unwrap();
        let first_hash = row.right_highlight_hash();
        app.refresh_visible_highlights_async();
        app.wait_for_background(Duration::from_secs(5), |app| {
            app.highlighter
                .highlighted_fragment_by_hash_if_cached(
                    first_hash,
                    first_line,
                    Some(&path),
                    Some("Rust"),
                    &app.syntax_theme,
                )
                .is_some()
        });
        let row = &cache.rows[150];
        let cold_line = row.right_line.unwrap();
        let cold_hash = row.right_highlight_hash();
        assert!(
            app.highlighter
                .highlighted_fragment_by_hash_if_cached(
                    cold_hash,
                    cold_line,
                    Some(&path),
                    Some("Rust"),
                    &app.syntax_theme,
                )
                .is_none(),
            "the next viewport must need new highlight work"
        );
        app.switch_group(0);
        let diff_tab = app.groups[1].active_tab;
        app.groups[1].tabs[diff_tab].editor.scroll_offset = cold_line;
        app.refresh_visible_highlights_async();
        assert!(
            !app.rendering_inactive_editor,
            "projecting a pane must restore the active context"
        );
        app.wait_for_background(Duration::from_secs(5), |app| {
            app.highlighter
                .highlighted_fragment_by_hash_if_cached(
                    cold_hash,
                    cold_line,
                    Some(&path),
                    Some("Rust"),
                    &app.syntax_theme,
                )
                .is_some()
        });
        let colored = app
            .highlighter
            .highlighted_fragment_by_hash_if_cached(
                cold_hash,
                cold_line,
                Some(&path),
                Some("Rust"),
                &app.syntax_theme,
            )
            .unwrap();
        assert!(
            colored
                .iter()
                .any(|(style, _)| style.foreground != colored[0].0.foreground)
        );
        let after = app
            .highlighter
            .highlighted_line_by_index_if_cached(0, Some(&path), Some("Rust"), &app.syntax_theme, 7)
            .expect("inactive diff highlighting must preserve the working document's cache")
            .0;
        assert!(Rc::ptr_eq(&source_spans, &after));
        assert_ne!(
            app.groups[1].visible_highlight_key.as_ref().unwrap().6,
            0,
            "the inactive diff must use display-row fragment work, not a document job"
        );
    }
}

fn assert_python_diff_colors(app: &mut App, source_line: usize, colored: [bool; 2]) {
    app.show_minimap = false;
    app.sticky_scroll = false;
    app.cursor_visible = false;
    app.syntax_theme = "dark-plus".into();
    app.editor_mut().unwrap().set_cursor(source_line, 0);
    app.editor_mut().unwrap().scroll_offset = source_line;
    let mut terminal = Terminal::new(TestBackend::new(140, 12)).unwrap();
    for mode in [DiffMode::Inline, DiffMode::SideBySide] {
        app.diff_mode = mode;
        let draw = |frame: &mut ratatui::Frame, app: &mut App| match mode {
            DiffMode::Inline => crate::ui_diff_display::draw_inline_diff(frame, app, frame.area()),
            _ => crate::ui_diff_display::draw_side_by_side_diff(frame, app, frame.area()),
        };
        terminal.draw(|frame| draw(frame, app)).unwrap();
        app.refresh_visible_highlights_async();
        app.wait_for_background(Duration::from_secs(5), |app| {
            !app.background.has_active_jobs() && !app.background.has_pending_results()
        });
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let mut areas = vec![(
            app.code_area.unwrap(),
            if mode == DiffMode::SideBySide { 2 } else { 0 },
            colored[1],
        )];
        if mode == DiffMode::SideBySide {
            areas.push((app.diff_left_code_area.unwrap(), 0, colored[0]));
        }
        for (area, prefix, colored) in areas {
            let buffer = terminal.backend().buffer();
            let y = (area.y..area.bottom())
                .find(|&y| {
                    (0..9)
                        .map(|x| buffer[(area.x + prefix + x, y)].symbol())
                        .collect::<String>()
                        == "def demo("
                })
                .expect("the Python function is visible");
            let keyword = &buffer[(area.x + prefix, y)];
            let name = &buffer[(area.x + prefix + 4, y)];
            assert_eq!(keyword.symbol(), "d");
            assert_eq!(name.symbol(), "d");
            assert_eq!(
                keyword.fg != name.fg,
                colored,
                "def must use the document's Python grammar"
            );
        }
    }
}

#[test]
fn extensionless_diff_detects_python_from_shebang_before_distant_first_render() {
    let prefix = format!("#!/usr/bin/env python3\n{}", "# header\n".repeat(2879));
    for crlf in [false, true] {
        let source = |value| {
            let text = format!(
                "{prefix}def demo():\n    return {value}\n{}",
                "# footer\n".repeat(100)
            );
            if crlf {
                text.replace('\n', "\r\n")
            } else {
                text
            }
        };
        let (_dir, path, mut app) = fixture_with_source(&source(1), &source(2), &source(3));
        // Open directly from Source Control without a live file or a language override.
        app.tabs.clear();
        for staged in [false, true] {
            app.open_source_control_diff_tab(&path, false, staged);
            settle_diff(&mut app);
            assert_eq!(app.editor().unwrap().language_name(), "Python");
            assert_eq!(app.editor().unwrap().syntax_language_token(), None);
            assert_python_diff_colors(&mut app, 2880, [true, true]);
        }
    }
}

fn python_source(header: &str, value: u32) -> String {
    format!(
        "{header}\ndef demo():\n    return {value}\n{}",
        "# footer\n".repeat(30)
    )
}

#[test]
fn inferred_diff_language_respects_overrides_and_associations_and_recovers_on_auto_detect() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().into());
    let path = dir.path().join("script");
    let before = python_source("#!/usr/bin/env python3", 1);
    let after = python_source("#!/usr/bin/env python3", 2);
    app.language_associations
        .insert("script".into(), "Plain Text".into());
    app.open_acp_diff(&vtcode::acp::protocol::Diff::new(path, &after).old_text(&before));
    assert_python_diff_colors(&mut app, 1, [false, false]);
    app.execute_editor_command(&crate::app_menu::language_command_id("Python"));
    assert_python_diff_colors(&mut app, 1, [true, true]);
    app.execute_editor_command("lang_auto");
    assert_python_diff_colors(&mut app, 1, [false, false]);
    app.editor_mut().unwrap().language_associations.clear();
    app.execute_editor_command("lang_auto");
    assert_eq!(app.editor().unwrap().language_name(), "Python");
    assert_python_diff_colors(&mut app, 1, [true, true]);
    app.execute_editor_command(&crate::app_menu::language_command_id("Plain Text"));
    assert_python_diff_colors(&mut app, 1, [false, false]);
    app.execute_editor_command("lang_auto");
    assert_python_diff_colors(&mut app, 1, [true, true]);
}

#[test]
fn diff_revisions_detect_their_own_headers_and_ignore_late_colors_from_another_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().into());
    let path = dir.path().join("script");
    let python = "#!/usr/bin/env python3";
    let plain = "# no language selected";
    app.open_acp_diff(
        &vtcode::acp::protocol::Diff::new(&path, python_source(python, 2))
            .old_text(python_source(plain, 1)),
    );
    assert_python_diff_colors(&mut app, 1, [false, true]);
    let row = app
        .diff_render_cache
        .rows
        .iter()
        .find(|row| row.right_line == Some(1))
        .unwrap();
    let old_hash = row.right_highlight_hash();
    let old_spans = app
        .highlighter
        .highlighted_fragment_by_hash_if_cached(old_hash, 1, Some(&path), None, &app.syntax_theme)
        .unwrap()
        .as_ref()
        .clone();

    app.open_acp_diff(
        &vtcode::acp::protocol::Diff::new(&path, python_source(plain, 2))
            .old_text(python_source(python, 1)),
    );
    assert_python_diff_colors(&mut app, 1, [true, false]);
    // A delayed result for the same path, line number and row text must not
    // repaint the target using the other revision's language.
    app.background
        .sender
        .send(crate::background::BackgroundResult::HighlightFragments {
            registry_generation: app.highlighter.registry_generation(),
            file_path: path,
            theme_key: app.syntax_theme.clone(),
            language: None,
            entries: vec![(1, old_hash, old_spans)],
            provisional: Vec::new(),
            resume: None,
        })
        .unwrap();
    app.poll_background_results();
    assert_python_diff_colors(&mut app, 1, [true, false]);
}

#[test]
fn compact_commit_diff_detects_modeline_even_when_first_line_is_hidden() {
    let (_dir, path, mut app) = fixture_with_source("", "", "");
    let header = format!("# -*- mode: python -*-\n{}", "# header\n".repeat(80));
    let before = format!("{header}{}", python_source("# function", 1));
    let after = format!("{header}{}", python_source("# function", 2));
    let mut snapshot = commit_diff(path);
    let lines = crate::app::compute_file_diff(&before, &after);
    snapshot.target = ropey::Rope::from_str(&after);
    snapshot.prepared.base_content = before.into();
    snapshot.prepared.render_cache = crate::app::DiffRenderCache::new(&lines);
    snapshot.prepared.target_line_markers =
        crate::app_git_display::target_line_markers_from_compare_diff(
            &lines,
            snapshot.target.len_lines(),
        );
    snapshot.prepared.diff_lines = lines;
    let mut tab = Tab::new_file(app.new_editor());
    tab.kind = TabKind::CommitDetails;
    app.tabs.push(tab);
    app.active_tab = app.tabs.len() - 1;
    app.install_commit_diff(snapshot);
    app.set_commit_diff_context(true, 2);
    assert!(
        app.diff_render_cache
            .rows
            .iter()
            .all(|row| row.right_line != Some(0))
    );
    assert_python_diff_colors(&mut app, 82, [true, true]);
}

#[test]
fn diff_language_detection_headers_are_bounded_and_preserved_without_target_text() {
    let header = format!("#!/usr/bin/env python3 {}\r", "λ".repeat(10_000));
    let cache = crate::app::DiffRenderCache::new(&[
        ('-', header),
        ('-', "def demo():".into()),
        ('-', "    return 1".into()),
    ]);
    assert_eq!(
        cache.syntax_first_lines[0].chars().count(),
        crate::highlight::MAX_SYNTAX_DETECTION_CHARS + 1
    );
    assert_eq!(cache.syntax_first_lines[1], "\n");
    assert_eq!(
        cache.with_context(0).syntax_first_lines,
        cache.syntax_first_lines
    );

    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().into());
    let path = dir.path().join("script");
    app.open_acp_diff(
        &vtcode::acp::protocol::Diff::new(&path, "")
            .old_text(python_source("#!/usr/bin/env python3", 1)),
    );
    app.syntax_theme = "dark-plus".into();
    app.refresh_visible_highlights_async();
    app.wait_for_background(Duration::from_secs(5), |app| {
        !app.background.has_active_jobs() && !app.background.has_pending_results()
    });
    let row = &app.diff_render_cache.rows[1];
    let spans = app
        .highlighter
        .highlighted_fragment_by_hash_if_cached(
            row.left_highlight_hash(),
            1,
            Some(&path),
            None,
            &app.syntax_theme,
        )
        .unwrap();
    assert!(spans.iter().any(
        |(style, text)| text == "def" && style.foreground != spans.last().unwrap().0.foreground
    ));
}

#[test]
fn language_changes_and_auto_detection_update_existing_diffs_without_changing_text() {
    let (_dir, path, mut app) = fixture();
    app.open_source_control_diff_tab(&path, false, true);
    settle_diff(&mut app);
    app.create_split_group(app.active_tab);
    let diff_group = app.active_group;
    app.switch_group(0);
    app.duplicate_tab(0);
    let unrelated = path.with_file_name("other");
    app.tabs.push(make_clean_file_tab(&unrelated, WORKING));
    app.tabs.last_mut().unwrap().editor.language_override = Some("Python".into());
    app.active_tab = 0;
    for language in [Some("Python"), Some("Rust"), None] {
        app.execute_editor_command(
            &language.map_or_else(|| "lang_auto".into(), crate::app_menu::language_command_id),
        );
        app.sync_document_views(false);
        for tab in app
            .tabs
            .iter()
            .chain(app.groups.iter().flat_map(|group| &group.tabs))
        {
            if tab.editor.file_path.as_ref() == Some(&path) {
                assert_eq!(tab.editor.language_override.as_deref(), language);
                assert_eq!(
                    tab.editor.rope,
                    if matches!(tab.kind, TabKind::Diff(_)) {
                        INDEX
                    } else {
                        WORKING
                    }
                );
            } else if tab.editor.file_path.as_ref() == Some(&unrelated) {
                assert_eq!(tab.editor.language_override.as_deref(), Some("Python"));
            }
        }
    }
    app.switch_group(diff_group);
    app.execute_editor_command(&crate::app_menu::language_command_id("Rust"));
    assert_syntax_in_both_layouts(&mut app);
    app.switch_group(0);
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Rust")
    );
}

fn commit_diff(path: PathBuf) -> crate::commit_details::CommitDiff {
    let lines = crate::app::compute_file_diff(BASE, INDEX);
    let target = ropey::Rope::from_str(INDEX);
    crate::commit_details::CommitDiff {
        path,
        labels: crate::app::DiffLabels::new("Parent", "Commit"),
        prepared: crate::background::PreparedDiffRefresh {
            base_content: BASE.into(),
            render_cache: crate::app::DiffRenderCache::new(&lines),
            target_line_markers: crate::app_git_display::target_line_markers_from_compare_diff(
                &lines,
                target.len_lines(),
            ),
            diff_lines: lines,
        },
        target,
    }
}

#[test]
fn commit_details_keep_selected_language_on_refresh_but_not_on_other_files() {
    let (_dir, path, mut app) = fixture();
    let mut tab = Tab::new_file(app.new_editor());
    tab.kind = TabKind::CommitDetails;
    app.tabs.push(tab);
    app.active_tab = 1;
    app.install_commit_diff(commit_diff(path.clone()));
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Rust")
    );
    assert_syntax_in_both_layouts(&mut app);
    app.execute_editor_command(&crate::app_menu::language_command_id("Plain Text"));
    app.install_commit_diff(commit_diff(path.clone()));
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Plain Text")
    );
    app.install_commit_diff(commit_diff(path.with_file_name("other")));
    assert_eq!(app.editor().unwrap().language_override, None);
    app.install_commit_diff(commit_diff(path));
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Plain Text")
    );
}

#[test]
fn extensionless_diff_uses_file_associations_and_allows_an_explicit_override() {
    let (_dir, path, mut app) = fixture();
    app.execute_editor_command("lang_auto");
    app.language_associations
        .insert("script".into(), "Rust".into());
    app.open_source_control_diff_tab(&path, false, false);
    settle_diff(&mut app);
    assert_eq!(app.editor().unwrap().language_override, None);
    assert_syntax_in_both_layouts(&mut app);
    app.execute_editor_command(&crate::app_menu::language_command_id("Plain Text"));
    assert_eq!(
        app.editor().unwrap().syntax_language_token(),
        Some("Plain Text")
    );
    app.execute_editor_command("lang_auto");
    assert_eq!(app.editor().unwrap().syntax_language_token(), Some("Rust"));
    assert_syntax_in_both_layouts(&mut app);
}

#[test]
fn agent_and_commit_snapshot_diffs_inherit_extensionless_file_language() {
    let (_dir, path, mut app) = fixture();
    app.open_acp_diff(&vtcode::acp::protocol::Diff::new(path.clone(), INDEX).old_text(BASE));
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Rust")
    );
    assert_syntax_in_both_layouts(&mut app);
    let oid = commit_fixture_files(path.parent().unwrap(), &["script"], "update");
    app.commit_details.data.hash = oid.to_string();
    app.commit_details.data.files = vec![crate::commit_details::CommitFile::new('M', "script")];
    let previous = app.active_diff_tab_id();
    app.open_source_control_commit_details_file_diff(0);
    app.wait_for_background(Duration::from_secs(5), |app| {
        app.active_diff_tab_id() != previous
    });
    let diff_path = app.editor().unwrap().file_path.as_ref().unwrap();
    assert_eq!(diff_path, &path);
    assert!(App::same_open_path(diff_path, &path));
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Rust")
    );
    assert_syntax_in_both_layouts(&mut app);
}

#[test]
fn diff_rendering_uses_the_same_syntax_path_as_the_highlight_worker() {
    let (_dir, path, mut app) = fixture();
    app.open_source_control_diff_tab(&path, false, true);
    settle_diff(&mut app);
    // Historical editors give their syntax cache a separate identity so that
    // highlighting an old revision cannot evict the working file's colors.
    app.editor_mut().unwrap().blame.revision =
        Some(std::sync::Arc::new(crate::git_blame::Revision {
            workdir: path.parent().unwrap().to_owned(),
            path: "script".into(),
            working_file: path.clone(),
            hash: "revision".into(),
            date: String::new(),
            summary: String::new(),
            syntax_path: path.parent().unwrap().join("history/revision/script"),
        }));
    assert_syntax_in_both_layouts(&mut app);
}

#[test]
fn extensionless_blame_diff_and_historical_file_inherit_selected_language() {
    let (_dir, path, mut app) = fixture();
    let oid = commit_fixture_files(path.parent().unwrap(), &["script"], "update");
    let commit = crate::git_blame::Commit {
        hash: oid.to_string(),
        parent_hash: None,
        path: "script".into(),
        author: String::new(),
        email: String::new(),
        age: String::new(),
        date: String::new(),
        committed_at: String::new(),
        summary: "update".into(),
        message: "update".into(),
    };
    let history = crate::git_blame::prepare_history(path, &commit, 0, 1024 * 1024).unwrap();
    let revision = history.revision.clone();
    app.open_blame_history(history);
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Rust")
    );
    assert_syntax_in_both_layouts(&mut app);
    let snapshot = crate::git_blame::prepare_snapshot(revision, 0, 1024 * 1024).unwrap();
    app.open_blame_file(snapshot);
    assert_eq!(
        app.editor().unwrap().language_override.as_deref(),
        Some("Rust")
    );
}

#[cfg(windows)]
#[test]
fn windows_language_paths_match_git_slashes_and_keep_file_case_distinct() {
    use std::path::Path;
    for (left, right) in [
        (r"C:\project\script", "C:/project/script"),
        (r"C:\Project\SCRIPT", "c:/Project/SCRIPT"),
        (r"C:\project\.\script", "C:/project//script"),
        (r"\\server\share\script", "//SERVER/share/script"),
    ] {
        assert!(App::same_open_path(Path::new(left), Path::new(right)));
        assert!(App::same_open_path(Path::new(right), Path::new(left)));
    }
    for (left, right) in [
        (r"C:\project\script", r"C:\project\script2"),
        (r"C:\project\script", r"C:\project\SCRIPT"),
        (r"C:\project\script", r"D:\project\script"),
        (r"C:\project", r"C:\project\script"),
        (r"C:\project\script", r"C:\other\script"),
    ] {
        assert!(!App::same_open_path(Path::new(left), Path::new(right)));
        assert!(!App::same_open_path(Path::new(right), Path::new(left)));
    }
}

fn independent_rust_line_spans(
    source: &str,
    target_line: usize,
    theme_key: &str,
) -> Vec<(crate::textmate::Style, String)> {
    let highlighter = crate::highlight::Highlighter::new();
    let (syntaxes, themes) = highlighter.shared_sets();
    let syntax = crate::highlight::select_syntax(&syntaxes, None, Some("Rust"), "");
    let theme = crate::highlight::select_theme(&themes, theme_key).unwrap();
    let mut state = crate::highlight::TextMateState::new(syntax, theme);
    for (idx, raw) in source.lines().enumerate() {
        let mut line = raw.to_owned();
        crate::highlight::Highlighter::normalize_line_for_highlighting(&mut line);
        if idx == target_line {
            return state
                .line(&line, true, &mut Vec::new())
                .into_iter()
                .map(|(style, text)| (style, text.to_owned()))
                .collect();
        }
        state.line(&line, false, &mut Vec::new());
    }
    panic!("line {target_line} out of range");
}

#[test]
fn large_staged_diff_near_eof_highlights_immediately_and_converges_exactly() {
    let prefix: String = (0..19_900)
        .map(|i| format!("fn item_{i}() {{ let val = {i}; }}\n"))
        .collect();
    let base = format!("{prefix}fn target() {{\n    let msg = \"before\";\n}}\n");
    let staged = format!("{prefix}fn target() {{\n    let msg = \"staged\";\n}}\n");
    let target_line = 19_901usize;

    for preview in [true, false] {
        for mode in [DiffMode::SideBySide, DiffMode::Inline] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("big.rs");
            std::fs::write(&path, &base).unwrap();
            init_git_fixture(dir.path());
            commit_fixture_files(dir.path(), &["big.rs"], "initial");
            std::fs::write(&path, &staged).unwrap();
            let repo = git2::Repository::open(dir.path()).unwrap();
            let mut index = repo.index().unwrap();
            index.add_path(std::path::Path::new("big.rs")).unwrap();
            index.write().unwrap();

            let mut app = App::new(dir.path().to_owned());
            app.enable_preview_tabs = preview;
            app.preferred_diff_mode = mode;
            app.syntax_theme = "dark-plus".into();
            app.open_source_control_diff_tab(&path, false, true);
            settle_diff(&mut app);

            let row_idx = app
                .diff_render_cache
                .aligned_row_for_target_line(target_line);
            let row = &app.diff_render_cache.rows[row_idx];
            let left_line = row.left_line.unwrap();
            let right_line = row.right_line.unwrap();
            let left_hash = row.left_highlight_hash();
            let right_hash = row.right_highlight_hash();
            let highlight_path = app.editor().unwrap().highlight_path().to_owned();
            let language = app
                .editor()
                .unwrap()
                .syntax_language_token()
                .map(str::to_owned);

            // Must have real syntax colors immediately after opening (via DiffPreview / provisional).
            let immediate = app
                .highlighter
                .diff_fragment_for_display(
                    right_hash,
                    right_line,
                    Some(&highlight_path),
                    language.as_deref(),
                    &app.syntax_theme,
                )
                .expect("staged diff near EOF must have colors immediately");
            assert!(
                immediate
                    .windows(2)
                    .any(|pair| pair[0].0.foreground != pair[1].0.foreground),
                "immediate colors must be real syntax highlighting (preview={preview}, inline={})",
                mode == DiffMode::Inline
            );

            // Trigger viewport refresh and wait for exact catch-up on both sides.
            app.refresh_visible_highlights_async();
            app.wait_for_background(Duration::from_secs(30), |app| {
                app.highlighter
                    .highlighted_fragment_by_hash_if_cached(
                        left_hash,
                        left_line,
                        Some(&highlight_path),
                        language.as_deref(),
                        &app.syntax_theme,
                    )
                    .is_some()
                    && app
                        .highlighter
                        .highlighted_fragment_by_hash_if_cached(
                            right_hash,
                            right_line,
                            Some(&highlight_path),
                            language.as_deref(),
                            &app.syntax_theme,
                        )
                        .is_some()
            });

            let exact_left = app
                .highlighter
                .highlighted_fragment_by_hash_if_cached(
                    left_hash,
                    left_line,
                    Some(&highlight_path),
                    language.as_deref(),
                    &app.syntax_theme,
                )
                .unwrap();
            let exact_right = app
                .highlighter
                .highlighted_fragment_by_hash_if_cached(
                    right_hash,
                    right_line,
                    Some(&highlight_path),
                    language.as_deref(),
                    &app.syntax_theme,
                )
                .unwrap();
            assert_eq!(
                exact_left.as_ref(),
                &independent_rust_line_spans(&base, left_line, &app.syntax_theme)
            );
            assert_eq!(
                exact_right.as_ref(),
                &independent_rust_line_spans(&staged, right_line, &app.syntax_theme)
            );
        }
    }
}

#[test]
fn diff_unchanged_run_convergence_matches_independent_parse_and_respects_divergent_state() {
    let head_prefix: String = (0..50).map(|i| format!("let a_{i} = {i};\n")).collect();
    let middle: String = (51..5_000).map(|i| format!("let m_{i} = {i};\n")).collect();
    let tail_old = "let result = \"old\";\n";
    let tail_new = "let result = \"new\";\n";
    let target_line = 5_000usize;

    // Case A: convergent — single-line change at line 50 leaves parser state identical.
    // Case B: divergent — line 50 opens an unclosed block comment on the right side only.
    for (name, right_hunk1) in [
        ("convergent", "let changed = 123;\n"),
        ("divergent", "/* unclosed comment opened on right\n"),
    ] {
        let base = format!("{head_prefix}let original = 0;\n{middle}{tail_old}");
        let staged = format!("{head_prefix}{right_hunk1}{middle}{tail_new}");
        let (_dir, path, mut app) = fixture_with_source(&base, &staged, &staged);
        app.execute_editor_command(&crate::app_menu::language_command_id("Rust"));
        app.syntax_theme = "dark-plus".into();
        app.open_source_control_diff_tab(&path, false, true);
        settle_diff(&mut app);

        let highlight_path = app.editor().unwrap().highlight_path().to_owned();
        let language = app
            .editor()
            .unwrap()
            .syntax_language_token()
            .map(str::to_owned);
        let row_idx = app
            .diff_render_cache
            .aligned_row_for_target_line(target_line);
        let row = &app.diff_render_cache.rows[row_idx];
        let left_line = row.left_line.unwrap();
        let right_line = row.right_line.unwrap();
        let left_hash = row.left_highlight_hash();
        let right_hash = row.right_highlight_hash();

        // First highlight hunk 1 so side 0 builds checkpoints across `middle`.
        let h1_row = &app.diff_render_cache.rows[50];
        let pending_h1 = [
            vec![(h1_row.left_line.unwrap(), h1_row.left_highlight_hash())],
            vec![(h1_row.right_line.unwrap(), h1_row.right_highlight_hash())],
        ];
        let (syntaxes, themes) = app.highlighter.shared_sets();
        let context = crate::highlight::DiffHighlightContext {
            file_path: highlight_path.clone(),
            theme_key: app.syntax_theme.clone(),
            language: language.clone(),
            registry_generation: app.highlighter.registry_generation(),
        };
        let cancel = crate::background::CancellationToken::new();
        let (_, _) = app.diff_render_cache.syntax_sources.highlight(
            &context,
            &app.diff_render_cache.syntax_first_lines,
            &pending_h1,
            (&syntaxes, &themes),
            &cancel,
            None,
        );

        // Now highlight hunk 2 at line 5,000; side 0 populates checkpoints in `middle`.
        app.editor_mut().unwrap().scroll_offset = target_line;
        app.refresh_visible_highlights_async();
        app.wait_for_background(Duration::from_secs(30), |app| {
            app.highlighter
                .highlighted_fragment_by_hash_if_cached(
                    left_hash,
                    left_line,
                    Some(&highlight_path),
                    language.as_deref(),
                    &app.syntax_theme,
                )
                .is_some()
                && app
                    .highlighter
                    .highlighted_fragment_by_hash_if_cached(
                        right_hash,
                        right_line,
                        Some(&highlight_path),
                        language.as_deref(),
                        &app.syntax_theme,
                    )
                    .is_some()
        });

        let exact_left = app
            .highlighter
            .highlighted_fragment_by_hash_if_cached(
                left_hash,
                left_line,
                Some(&highlight_path),
                language.as_deref(),
                &app.syntax_theme,
            )
            .unwrap();
        let exact_right = app
            .highlighter
            .highlighted_fragment_by_hash_if_cached(
                right_hash,
                right_line,
                Some(&highlight_path),
                language.as_deref(),
                &app.syntax_theme,
            )
            .unwrap();
        assert_eq!(
            exact_left.as_ref(),
            &independent_rust_line_spans(&base, left_line, &app.syntax_theme),
            "{name}: left side mismatch at line {left_line}"
        );
        assert_eq!(
            exact_right.as_ref(),
            &independent_rust_line_spans(&staged, right_line, &app.syntax_theme),
            "{name}: right side mismatch at line {right_line}"
        );
        if name == "divergent" {
            // In divergent case, right side is inside the block comment (uniform color),
            // whereas left side is normal code (multiple colors).
            assert!(
                exact_left
                    .windows(2)
                    .any(|p| p[0].0.foreground != p[1].0.foreground)
            );
            assert!(
                exact_right
                    .windows(2)
                    .all(|p| p[0].0.foreground == p[1].0.foreground),
                "right side must remain highlighted as block comment"
            );
        }
    }
}
