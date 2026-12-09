use super::*;
use crate::{app::Tab, editor::Editor};
use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

const FILES: [&str; 5] = [
    "foo_bar_baz_file1.txt",
    "foo_bar_baz_random.rs",
    "foo_bar_baz_very_long_file_name.py",
    "foo_bar_baz_file2.txt",
    "foo_bar_baz",
];
const DEFAULT_WIDTH: usize = crate::settings::DEFAULT_COMPACT_TAB_NAME_WIDTH as usize;

fn titles(names: &[&str], width: usize) -> Vec<String> {
    let titles: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, name)| compact_tab_names::Title {
            id: index as u64,
            text: (*name).into(),
            filename: true,
        })
        .collect();
    compact_tab_names::shorten(&titles, width)
}

#[test]
fn compact_tab_names_keep_useful_filename_beginnings() {
    assert_eq!(
        titles(
            &[
                "authentication_module.rs",
                "documentation_for_cli.md",
                "main.rs"
            ],
            DEFAULT_WIDTH
        ),
        ["authenticat…", "documentati…", "main.rs"]
    );
}

#[test]
fn compact_tab_names_resolve_shared_prefixes_and_identical_titles() {
    let original = [
        "pipeline_alpha_exact_same_end_test.rs",
        "pipeline_alpine_exact_same_end_test.rs",
        "pipeline_東京_exact_same_end_test.rs",
        "pipeline_東海_exact_same_end_test.rs",
        "Cafe\u{301}_very_long_filename_from_another_directory.rs",
        "Terminal",
        "Terminal",
    ];
    let labels = titles(&original, DEFAULT_WIDTH);
    assert_eq!(labels.iter().collect::<HashSet<_>>().len(), original.len());
    assert!(labels.iter().all(|label| label.width() <= DEFAULT_WIDTH));
    assert!(labels[0].contains("pha"), "{labels:?}");
    assert!(labels[1].contains("ine"), "{labels:?}");
    assert!(
        labels[2].contains("東京") && labels[3].contains("東海"),
        "{labels:?}"
    );

    let mut reordered: Vec<_> = original
        .iter()
        .enumerate()
        .rev()
        .map(|(index, name)| compact_tab_names::Title {
            id: index as u64,
            text: (*name).into(),
            filename: true,
        })
        .collect();
    assert_eq!(
        compact_tab_names::shorten(&reordered, DEFAULT_WIDTH),
        labels.into_iter().rev().collect::<Vec<_>>()
    );
    reordered[0].text = "Other".into();
    assert_eq!(
        compact_tab_names::shorten(&reordered, DEFAULT_WIDTH)[0],
        "Other"
    );
}

#[test]
fn compact_tab_names_respect_small_widths_and_unicode_graphemes() {
    assert_eq!(titles(&["e\u{301}👩‍💻東京-working.txt"], 5), ["e\u{301}👩‍💻…"]);
    assert_eq!(titles(&["東京-working.txt"], 2), ["東"]);
    assert_eq!(
        titles(&["common_prefix_one.rs", "common_prefix_two.rs"], 2),
        ["…o", "…t"]
    );
    for width in 1..=4 {
        let labels = titles(&["Repeated title"; 16], width);
        assert!(labels.iter().all(|label| label.width() <= width));
        assert!(labels.iter().collect::<HashSet<_>>().len() >= 10);
    }
}

fn tab_app(names: &[&str]) -> App {
    let mut app = App::test_new();
    app.show_explorer = false;
    app.tabs = names
        .iter()
        .map(|name| {
            let mut editor = Editor::test_with_text("example");
            editor.file_path = Some(app.explorer.root.join(name));
            Tab::new_file(editor)
        })
        .collect();
    app
}

fn draw(app: &mut App, width: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn text_at(buffer: &Buffer, area: Rect) -> String {
    (area.y..area.bottom())
        .map(|y| {
            (area.x..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn mouse(app: &mut App, x: u16, y: u16, kind: MouseEventKind) {
    crate::mouse::handle_mouse(
        app,
        MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        },
    );
}

#[test]
fn compact_tab_names_fit_more_tabs_and_hover_reveals_the_full_name() {
    let mut app = tab_app(&FILES);
    let before = draw(&mut app, 90);
    let area = app.tab_bar_area.unwrap();
    let normal = TabBarHits::new(&app, area);
    assert!(text_at(&before, normal.tabs[0].1).contains(FILES[0]));
    assert!(normal.tabs.len() < FILES.len());

    app.set_compact_tab_names(true);
    let after = draw(&mut app, 90);
    let hits = TabBarHits::new(&app, area);
    assert_eq!(hits.tabs.len(), FILES.len());
    let labels = titles(&FILES, DEFAULT_WIDTH);
    for &(index, rect, close) in &hits.tabs {
        assert!(text_at(&after, rect).contains(&labels[index]));
        assert!(close.is_empty() || rect.intersection(close) == close);
    }
    let third = hits.tabs[2].1;
    mouse(&mut app, third.x + 1, third.y, MouseEventKind::Moved);
    assert_eq!(app.tab_tooltip_tab, Some(2));
    assert!(!app.tab_tooltip_shown);
    app.tab_tooltip_hover_start = Some(Instant::now() - Duration::from_secs(1));
    let popup = draw(&mut app, 90);
    assert!(app.tab_tooltip_shown);
    assert!(text_at(&popup, popup.area).contains(FILES[2]));
    assert_eq!(TabBarHits::new(&app, area).tabs, hits.tabs);
    assert!(text_at(&popup, third).contains(&labels[2]));

    use crossterm::event::MouseButton;
    mouse(
        &mut app,
        third.x + 1,
        third.y,
        MouseEventKind::Down(MouseButton::Left),
    );
    mouse(
        &mut app,
        third.x + 1,
        third.y,
        MouseEventKind::Up(MouseButton::Left),
    );
    assert_eq!(app.active_tab, 2);
    let code = app.code_area.unwrap();
    mouse(&mut app, code.x, code.y, MouseEventKind::Moved);
    assert!(app.tab_tooltip_tab.is_none());

    draw(&mut app, 40);
    let narrow = app.tab_bar_area.unwrap();
    assert!(!TabBarHits::new(&app, narrow).right.is_empty());
    app.active_tab = FILES.len() - 1;
    draw(&mut app, 40);
    let hits = TabBarHits::new(&app, narrow);
    assert!(
        hits.tabs
            .iter()
            .any(|(index, _, _)| *index == app.active_tab)
    );
}

#[test]
fn compact_tab_name_width_changes_the_painted_label_and_tab_geometry() {
    let mut app = tab_app(&["integration_runner.rs", "main.rs"]);
    app.set_compact_tab_names(true);
    let before = draw(&mut app, 90);
    let bar = app.tab_bar_area.unwrap();
    let first = TabBarHits::new(&app, bar).tabs[0].1;
    assert!(text_at(&before, first).contains("integration…"));

    app.set_compact_tab_labels(true, 6);
    let after = draw(&mut app, 90);
    let first_narrow = TabBarHits::new(&app, bar).tabs[0].1;
    assert!(text_at(&after, first_narrow).contains("integ…"));
    assert_eq!(first.width - first_narrow.width, 6);
}

#[test]
fn compact_tab_names_wrap_long_hover_titles_in_an_unfocused_split() {
    let long = format!("first_{}last.rs", "x".repeat(130));
    let mut app = tab_app(&["other.rs"]);
    app.new_terminal_in_editor_tab();
    app.terminals[0].name = long.clone();
    app.terminals[0].terminal_pty = Some(crate::terminal::TerminalEmulator::test_with_output(
        24, 10, "",
    ));
    let left = app.active_group;
    app.create_split_group_dir(0, crate::app::SplitDirection::Horizontal);
    let focused = app.active_group;
    assert_ne!(focused, left);
    app.set_compact_tab_names(true);
    draw(&mut app, 70);
    let bar = app.groups[left].tab_bar_area.unwrap();
    let rect = TabBarHits::for_group(&app, bar, left).tabs[0].1;
    mouse(&mut app, rect.x + 1, rect.y, MouseEventKind::Moved);
    assert_eq!(app.tab_tooltip_group, Some(left));
    app.tab_tooltip_hover_start = Some(Instant::now() - Duration::from_secs(1));
    let popup = draw(&mut app, 70);
    let title_rows = Rect::new(0, bar.bottom() + 1, popup.area.width, 3);
    let reassembled = text_at(&popup, title_rows).replace(|ch: char| !ch.is_ascii_graphic(), "");
    assert!(reassembled.contains(&long), "{reassembled:?}");
    assert_eq!(app.active_group, focused);
}
