use super::*;
use crate::{
    app::Tab, editor::Editor, highlight::HighlightSpans, textmate_backend::HighlightLines,
};
use ratatui::{Terminal, backend::TestBackend};

/// An unsaved change, with its preview loaded for `line`.
fn preview(name: &str, old: &str, new: &str, line: usize, setup: impl FnOnce(&mut App)) -> App {
    let mut app = App::test_new();
    app.syntax_theme = "dark-plus".into();
    let mut editor = Editor::test_with_text(new);
    editor.file_path = Some(name.into());
    editor.saved_rope = Some(ropey::Rope::from_str(old));
    editor.modified = true;
    app.tabs = vec![Tab::new_file(editor)];
    app.active_tab = 0;
    app.editor_area = Some(Rect::new(0, 0, 100, 30));
    app.gutter_area = Some(Rect::new(0, 0, 6, 30));
    app.code_area = Some(Rect::new(6, 0, 94, 30));
    setup(&mut app);
    app.open_hunk_popup(0, 2, std::path::PathBuf::from(name), line, 'N');
    app.wait_for_hunk_preview();
    assert!(app.hunk_peek.is_some());
    app
}

fn associate(app: &mut App, pattern: &str, language: &str) {
    let mut settings = app.current_settings();
    settings.language_associations = Some([(pattern.into(), language.into())].into());
    app.apply_settings(&settings);
}

fn show(app: &mut App) {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
}

fn settle(app: &mut App) {
    show(app);
    app.wait_for_background(Duration::from_secs(20), |app| {
        !app.hunk_peek.as_ref().unwrap().syntax.busy()
    });
}

fn visible(app: &App) -> std::ops::Range<usize> {
    let peek = app.hunk_peek.as_ref().unwrap();
    let height = usize::from(peek.layout.unwrap().body.height);
    peek.scroll..(peek.scroll + height).min(peek.rows.len())
}

/// Every visible row must match a parse of its whole version of the file.
#[track_caller]
fn assert_colors(app: &App, language: &str, old: &str, new: &str) {
    let (syntaxes, themes) = app.highlighter.shared_sets();
    let syntax = syntaxes.find_syntax_by_token(language).unwrap();
    let parse = |text: &str| -> Vec<HighlightSpans> {
        let mut parser = HighlightLines::new(syntax, &themes.themes[&app.syntax_theme]);
        text.lines()
            .map(|line| {
                let spans = parser.highlight_line(line).into_iter();
                spans.map(|(style, text)| (style, text.into())).collect()
            })
            .collect()
    };
    let (old, new) = (parse(old), parse(new));
    let peek = app.hunk_peek.as_ref().unwrap();
    for row in &peek.rows[visible(app)] {
        assert!(row.parsed, "{}{}", row.kind, row.text);
        let expected = if row.kind == '-' {
            &old[row.old_line.unwrap() - 1]
        } else {
            &new[row.new_line.unwrap() - 1]
        };
        assert_eq!(&row.highlighted, expected, "{}{}", row.kind, row.text);
    }
}

#[test]
fn preview_uses_the_language_of_its_editor() {
    let (old, new) = ("let value = 1;\n", "let value = \"two\";\n");
    // An association wins over a known extension, also for an exact name.
    for (name, pattern) in [
        ("code.unknown", "*.unknown"),
        ("code.py", "*.py"),
        ("Makefile", "Makefile"),
        ("a.b.unknown", "*.b.unknown"),
    ] {
        let mut app = preview(name, old, new, 0, |app| associate(app, pattern, "Rust"));
        show(&mut app);
        let first = &app.hunk_peek.as_ref().unwrap().rows[0];
        assert!(first.highlighted.len() > 1, "the first frame has colors");
        settle(&mut app);
        assert_colors(&app, "Rust", old, new);
    }
    // A language chosen for the file wins over its association.
    let mut app = preview("code.unknown", old, new, 0, |app| {
        associate(app, "*.unknown", "Python");
        app.set_editor_language(Some("Rust"));
    });
    settle(&mut app);
    assert_colors(&app, "Rust", old, new);
    // A language detected from the content.
    let mut app = preview("code.unknown", old, new, 0, |app| {
        let registry = app.highlighter.registry_generation();
        app.editor_mut().unwrap().inferred_language = Some(crate::language_detection::Binding {
            syntax: "Rust".into(),
            path: Some("code.unknown".into()),
            registry,
        });
    });
    settle(&mut app);
    assert_colors(&app, "Rust", old, new);
}

#[test]
fn preview_detects_the_language_from_the_first_line_of_the_file() {
    let old = "#!/usr/bin/env python3\n\n\n\n\n\n\n\ndef old(): pass\n";
    let new = "#!/usr/bin/env python3\n\n\n\n\n\n\n\ndef new(): pass\n";
    let mut app = preview("script", old, new, 8, |_| {});
    app.hunk_peek.as_mut().unwrap().scroll = 8;
    show(&mut app);
    let rows = &app.hunk_peek.as_ref().unwrap().rows;
    assert!(rows[8].highlighted.len() > 1, "also in the first frame");
    settle(&mut app);
    assert_colors(&app, "Python", old, new);
}

#[test]
fn files_without_an_open_editor_still_use_their_association() {
    let mut app = App::test_new();
    associate(&mut app, "*.unknown", "Rust");
    app.hunk_popup_file = Some("closed.unknown".into());
    app.hunk_popup_status = 'M';
    let language = app.hunk_preview_language().1;
    assert_eq!(language.as_deref(), Some("Rust"));
}

#[test]
fn preview_follows_language_theme_and_grammar_changes_while_open() {
    let (old, new) = ("let value = 1;\n", "let value = \"two\";\n");
    let mut app = preview("code.unknown", old, new, 0, |app| {
        associate(app, "*.unknown", "Rust");
    });
    settle(&mut app);
    assert_colors(&app, "Rust", old, new);

    associate(&mut app, "*.unknown", "Python");
    // A worker that still uses the previous language must be ignored.
    show(&mut app);
    associate(&mut app, "*.unknown", "JavaScript");
    settle(&mut app);
    assert_colors(&app, "JavaScript", old, new);

    let before = app.hunk_peek.as_ref().unwrap().rows[0].highlighted.clone();
    let theme = |color| crate::textmate::Theme::new("test", color, "#ffffff", &[]).unwrap();
    assert!(
        app.highlighter
            .register_theme("dark-plus", theme("#010203"))
    );
    settle(&mut app);
    assert_colors(&app, "JavaScript", old, new);
    assert_ne!(
        app.hunk_peek.as_ref().unwrap().rows[0].highlighted,
        before,
        "a reloaded theme"
    );

    // The selected theme can finish loading after the preview opens.
    app.syntax_theme = "late-theme".into();
    settle(&mut app);
    assert!(
        app.highlighter
            .register_theme("late-theme", theme("#630203"))
    );
    settle(&mut app);
    assert_colors(&app, "JavaScript", old, new);
}

#[test]
fn multiline_syntax_follows_each_version_of_the_file() {
    let body: String = (0..60)
        .map(|i| format!("let value{i} = \"{i}\";\n"))
        .collect();
    for (old, new, change, line) in [
        // Inside a comment that starts above the visible rows.
        (
            format!("/*\n{body}old\n*/\n{body}"),
            format!("/*\n{body}new \"text\"\n*/\n{body}"),
            61,
            61,
        ),
        // Opening a comment changes the lines below it only in one version.
        (
            format!("let a = 1;\n{body}*/ let b = 2;\nlet c = 3;\n{body}"),
            format!("/* a\n{body}*/ let b = 2;\nlet d = 4;\n{body}"),
            0,
            62,
        ),
        (
            format!("/* a\n{body}*/ let b = 2;\nlet c = 3;\n{body}"),
            format!("let a = 1;\n{body}*/ let b = 2;\nlet d = 4;\n{body}"),
            0,
            62,
        ),
        // The removed line closes the comment, and only the old version.
        (
            format!("/*\nx */ let a = 1;\n{body}"),
            format!("/*\n{body}"),
            1,
            1,
        ),
    ] {
        let mut app = preview("code.rs", &old, &new, change, |_| {});
        let peek = app.hunk_peek.as_mut().unwrap();
        peek.scroll = usize::saturating_sub(line, 3);
        settle(&mut app);
        assert_colors(&app, "Rust", &old, &new);
        for scroll in [0, 40, peek_end(&app)] {
            app.hunk_peek.as_mut().unwrap().scroll = scroll;
            settle(&mut app);
            assert_colors(&app, "Rust", &old, &new);
        }
    }
}

fn peek_end(app: &App) -> usize {
    app.hunk_peek.as_ref().unwrap().rows.len()
}

#[test]
fn distant_changes_are_parsed_in_slices_and_scrolling_reuses_them() {
    let body = "let value = \"text\";\n".repeat(syntax::SLICE_ROWS * 2 + 300);
    let last = syntax::SLICE_ROWS * 2 + 301;
    let old = format!("/*\n{body}old\n*/\nlet end = 1;\n");
    let new = format!("/*\n{body}new\n*/\nlet end = 1;\n");
    let mut app = preview("code.rs", &old, &new, last, |_| {});
    settle(&mut app);
    assert!(visible(&app).contains(&last));
    assert_colors(&app, "Rust", &old, &new);
    let rows = &app.hunk_peek.as_ref().unwrap().rows;
    assert!(
        rows[0].highlighted.is_empty(),
        "only nearby rows are colored"
    );
    // Scrolling again while a worker runs must not lose the final position.
    for scroll in [0, 1000, syntax::SLICE_ROWS - 4, last] {
        app.hunk_peek.as_mut().unwrap().scroll = scroll;
        show(&mut app);
    }
    for scroll in [last, 1000, 0, syntax::SLICE_ROWS - 4] {
        app.hunk_peek.as_mut().unwrap().scroll = scroll;
        settle(&mut app);
        assert_colors(&app, "Rust", &old, &new);
    }
}

#[test]
fn very_long_lines_stay_plain_and_do_not_affect_the_lines_below() {
    let long = format!("/* {}", "界".repeat(20_000));
    let old = format!("{long}\nlet value = 1;\n");
    let new = format!("{long}\nlet value = \"two\";\n");
    let mut app = preview("code.rs", &old, &new, 1, |_| {});
    settle(&mut app);
    let rows = &app.hunk_peek.as_ref().unwrap().rows;
    assert!(rows[0].parsed && rows[0].highlighted.is_empty());
    assert!(rows[1].highlighted.len() > 1 && rows[2].highlighted.len() > 1);
}

#[test]
fn closing_the_preview_ignores_its_worker() {
    let mut app = preview("code.rs", "let a = 1;\n", "let a = 2;\n", 0, |_| {});
    show(&mut app);
    app.close_hunk_popup();
    app.wait_for_background(Duration::from_secs(5), |app| {
        !app.background.has_active_jobs() && !app.background.has_pending_results()
    });
    assert!(app.hunk_peek.is_none());
}
