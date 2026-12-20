use super::*;
use crate::app::{SidebarView, Tab};
use crate::editor::Editor;
use crate::explorer::FileEntry;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

fn fixture(count: usize) -> App {
    let mut app = App::test_new();
    app.sidebar_view = SidebarView::Explorer;
    app.show_open_editors = true;
    app.tabs = (0..count)
        .map(|index| {
            let mut editor = Editor::new();
            editor.file_path = Some(format!("open-{index:02}.rs").into());
            Tab::new_file(editor)
        })
        .collect();
    app.explorer.entries = (0..20)
        .map(|index| {
            let name = format!("tree-{index:02}.rs");
            FileEntry {
                path: app.explorer.root.join(&name),
                name,
                is_dir: false,
                depth: 0,
                expanded: false,
                git_status: GitStatus::Unmodified,
                git_status_summary: GitStatusSummary::default(),
            }
        })
        .collect();
    app
}

fn draw(app: &mut App, area: Rect) -> Buffer {
    app.explorer_area = Some(area);
    let mut terminal = Terminal::new(TestBackend::new(60, 45)).unwrap();
    terminal
        .draw(|frame| draw_explorer(frame, app, area))
        .unwrap()
        .buffer
        .clone()
}

fn row_text(buffer: &Buffer, area: Rect, row: u16) -> String {
    (area.x..area.right())
        .map(|x| buffer.cell((x, row)).unwrap().symbol())
        .collect()
}

fn row_for(buffer: &Buffer, area: Rect, label: &str) -> u16 {
    (area.y..area.bottom())
        .find(|&row| row_text(buffer, area, row).contains(label))
        .unwrap_or_else(|| panic!("{label} should be visible"))
}

fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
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

#[test]
fn open_editors_badge_counts_unsaved_documents_and_uses_theme_colors() {
    use crate::theme_workbench::ColorLayer;

    let area = Rect::new(5, 2, 40, 12);
    let header_row = area.y + 1;
    let mut app = fixture(18);
    assert!(!row_text(&draw(&mut app, area), area, header_row).contains("unsaved"));

    let badge_bg = Color::Rgb(117, 113, 94);
    let badge_fg = Color::Rgb(248, 248, 242);
    app.colors.ui.badge_background = ColorLayer::opaque(badge_bg);
    app.colors.ui.badge_foreground = ColorLayer::opaque(badge_fg);
    app.tabs[17].editor.insert_char('x');

    let mut duplicate = Editor::new();
    duplicate.copy_document_from(&app.tabs[17].editor);
    let mut untitled = Editor::new();
    untitled.insert_char('y');
    app.groups = vec![
        Default::default(),
        crate::app::EditorGroup {
            tabs: vec![Tab::new_file(duplicate), Tab::new_file(untitled)],
            ..Default::default()
        },
    ];

    let buffer = draw(&mut app, area);
    let header = row_text(&buffer, area, header_row);
    let (before_badge, _) = header
        .split_once(" 2 unsaved ")
        .expect("two unsaved documents");
    let start = area.x + before_badge.width() as u16;
    for x in start..start + " 2 unsaved ".len() as u16 {
        assert_eq!(buffer[(x, header_row)].bg, badge_bg);
        assert_eq!(buffer[(x, header_row)].fg, badge_fg);
    }
    assert!(
        header.contains("/18"),
        "keep the visible range when it fits"
    );
    assert!(
        (area.y..area.bottom()).all(|row| !row_text(&buffer, area, row).contains("open-17.rs"))
    );

    app.show_open_editors = false;
    assert!(row_text(&draw(&mut app, area), area, header_row).contains("2 unsaved"));
    let narrow = Rect { width: 22, ..area };
    let header = row_text(&draw(&mut app, narrow), narrow, header_row);
    assert!(header.contains("Open Editors  2 "));

    app.groups[1].tabs[1].editor.undo();
    assert!(row_text(&draw(&mut app, area), area, header_row).contains("1 unsaved"));
    app.tabs[17].editor.undo();
    app.groups[1].tabs[0].editor.refresh_document();
    assert!(!row_text(&draw(&mut app, area), area, header_row).contains("unsaved"));
}

#[test]
fn open_editors_badge_ignores_terminals_and_other_desks() {
    use crate::app::TabKind;

    let area = Rect::new(5, 2, 40, 12);
    let header_row = area.y + 1;
    let badge = |app: &mut App| row_text(&draw(app, area), area, header_row).contains("unsaved");
    let mut app = fixture(1);
    app.tabs[0].editor.insert_char('x');
    assert!(badge(&mut app));

    // A desk with only a terminal: the edited file lives on in the first desk.
    let main = app.desks.active;
    app.new_desk("Terminals", false);
    app.new_terminal_in_editor_tab();
    let terminal = app
        .tabs
        .iter()
        .position(|tab| tab.kind == TabKind::Terminal);
    app.tabs.retain(|tab| tab.kind == TabKind::Terminal);
    app.active_tab = 0;
    assert!(terminal.is_some() && app.tabs.len() == 1);
    assert!(!badge(&mut app), "only a terminal is open here");

    // Closing the desk that holds the file keeps its views for reopening.
    app.switch_desk(main);
    assert!(badge(&mut app));
    app.close_desk();
    assert!(app.tabs.iter().all(|tab| tab.kind == TabKind::Terminal));
    assert!(!badge(&mut app), "a closed desk's file is not open here");
}

#[test]
fn tab_reveal_is_centered_in_the_tree_below_open_editors_and_find_controls() {
    for open_editors in [false, true] {
        for find in [false, true] {
            let area = Rect::new(5, 2, 40, 20);
            let mut app = fixture(6);
            app.show_open_editors = open_editors;
            app.explorer.find.open = find;
            app.explorer.visible_height = 0;
            let target = app.explorer.entries[10].path.clone();
            assert!(!app.explorer.reveal_file_centered_deferred(&target));
            let buffer = draw(&mut app, area);
            let content = explorer_tree_content_area(&app, area);
            assert_eq!(
                row_for(&buffer, area, "tree-10.rs"),
                content.y + content.height / 2,
                "open editors={open_editors}, find={find}"
            );
            app.explorer.scroll_down(2);
            let manual = app.explorer.scroll_offset;
            draw(&mut app, area);
            assert_eq!(app.explorer.scroll_offset, manual);
        }
    }
}

#[test]
fn explorer_tree_selection_takes_precedence_over_the_active_file_and_cursor() {
    use crate::{app::ActivePane, theme_workbench::ColorLayer};

    let area = Rect::new(0, 0, 40, 14);
    let mut app = fixture(1);
    let root = app.explorer.root.clone();
    app.tabs[0].editor.file_path = Some(root.join("open.rs"));
    app.explorer.set_test_entries(
        [("docs", true), ("src", true), ("open.rs", false)]
            .into_iter()
            .map(|(name, is_dir)| FileEntry {
                path: root.join(name),
                name: name.into(),
                is_dir,
                depth: 0,
                expanded: false,
                git_status: GitStatus::Unmodified,
                git_status_summary: Default::default(),
            })
            .collect(),
    );
    let selected = Color::Rgb(45, 80, 120);
    let inactive = Color::Rgb(50, 60, 70);
    let normal = app.colors.bg_sidebar;
    app.colors.ui.list_active_background = ColorLayer::opaque(selected);
    app.colors.ui.list_inactive_background = ColorLayer::opaque(inactive);
    let backgrounds = |app: &mut App| {
        let buffer = draw(app, area);
        let tree = explorer_tree_content_area(app, area);
        ["docs", "src", "open.rs"].map(|name| buffer[(tree.x, row_for(&buffer, tree, name))].bg)
    };

    for show_open_editors in [false, true] {
        app.show_open_editors = show_open_editors;
        app.active_pane = ActivePane::Explorer;
        app.clear_explorer_selection();
        assert_eq!(backgrounds(&mut app), [normal, normal, inactive]);
        app.set_explorer_single_selection(0);
        assert_eq!(backgrounds(&mut app), [selected, normal, normal]);
        app.toggle_explorer_selection(1);
        assert_eq!(backgrounds(&mut app), [selected, selected, normal]);
        app.toggle_explorer_selection(2);
        assert_eq!(backgrounds(&mut app), [selected, selected, selected]);
        app.toggle_explorer_selection(2);
        assert_eq!(app.explorer.selected, 2);
        assert_eq!(backgrounds(&mut app), [selected, selected, normal]);
        app.active_pane = ActivePane::Editor;
        assert_eq!(backgrounds(&mut app), [inactive, inactive, normal]);
    }
}

#[test]
fn switching_editors_moves_the_explorer_highlight_from_an_older_click_to_the_active_file() {
    use crate::{app::ActivePane, theme_workbench::ColorLayer};

    let area = Rect::new(0, 0, 40, 14);
    let mut app = fixture(2);
    app.show_open_editors = false;
    let root = app.explorer.root.clone();
    app.tabs[0].editor.file_path = Some(root.join("a.rs"));
    app.tabs[1].editor.file_path = Some(root.join("b.rs"));
    app.explorer.set_test_entries(
        ["a.rs", "b.rs", "c.rs"]
            .into_iter()
            .map(|name| FileEntry {
                path: root.join(name),
                name: name.into(),
                is_dir: false,
                depth: 0,
                expanded: false,
                git_status: GitStatus::Unmodified,
                git_status_summary: Default::default(),
            })
            .collect(),
    );
    let inactive = Color::Rgb(50, 60, 70);
    let normal = app.colors.bg_sidebar;
    app.colors.ui.list_inactive_background = ColorLayer::opaque(inactive);
    let backgrounds = |app: &mut App| {
        let buffer = draw(app, area);
        let tree = explorer_tree_content_area(app, area);
        ["a.rs", "b.rs", "c.rs"].map(|name| buffer[(tree.x, row_for(&buffer, tree, name))].bg)
    };

    // a.rs was opened by an Explorer click, then focus went to the editor.
    app.active_tab = 0;
    app.set_explorer_single_selection(0);
    app.active_pane = ActivePane::Editor;
    assert_eq!(backgrounds(&mut app), [inactive, normal, normal]);

    // Switching tabs from outside the Explorer moves the highlight with it.
    app.active_tab = 1;
    app.reveal_active_file_in_explorer();
    assert_eq!(backgrounds(&mut app), [normal, inactive, normal]);

    // A selection that already holds the active file is kept as it is.
    app.set_explorer_single_selection(2);
    app.toggle_explorer_selection(1);
    app.reveal_active_file_in_explorer();
    assert_eq!(app.explorer_multi_selected.len(), 2);
    assert_eq!(backgrounds(&mut app), [normal, inactive, inactive]);
}

#[test]
fn plain_clicks_anywhere_in_explorer_end_a_multi_selection() {
    let workspace = tempfile::tempdir().unwrap();
    for index in 0..4 {
        std::fs::write(workspace.path().join(format!("tree-{index}.rs")), "source").unwrap();
    }
    std::fs::create_dir(workspace.path().join("folder")).unwrap();
    let area = Rect::new(5, 2, 40, 20);
    let down = MouseEventKind::Down(MouseButton::Left);
    let drag = MouseEventKind::Drag(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    let x = area.x + 8;
    let setup = || {
        let mut app = fixture(2);
        app.show_explorer = true;
        app.explorer = crate::explorer::FileExplorer::new(workspace.path().to_path_buf());
        let root = workspace.path();
        let selected = ["folder", "tree-0.rs", "tree-1.rs"].map(|name| root.join(name));
        for path in &selected {
            let index = app.explorer.find_path(path).unwrap();
            app.toggle_explorer_selection(index);
        }
        assert_eq!(app.explorer_multi_selected.as_slice(), selected);
        let buffer = draw(&mut app, area);
        (app, buffer, selected)
    };

    // Selected files, a selected folder and an unselected file: only the
    // clicked row stays, even when the pointer jitters along it.
    for name in ["tree-0.rs", "tree-1.rs", "folder", "tree-3.rs"] {
        for jitter in [false, true] {
            let (mut app, buffer, _) = setup();
            let row = row_for(&buffer, area, name);
            mouse(&mut app, down, x, row);
            if jitter {
                mouse(&mut app, drag, x + 1, row);
            }
            mouse(&mut app, up, x + u16::from(jitter), row);
            assert_eq!(
                app.explorer_multi_selected.as_slice(),
                [workspace.path().join(name)],
                "{name}"
            );
        }
    }

    // Headers, open editors and unused space below the tree.
    for label in ["Explorer", "Open Editors", "open-01.rs", ""] {
        let (mut app, buffer, _) = setup();
        let row = if label.is_empty() {
            area.bottom() - 2
        } else {
            row_for(&buffer, area, label)
        };
        mouse(&mut app, down, x, row);
        mouse(&mut app, up, x, row);
        assert!(app.explorer_multi_selected.is_empty(), "{label}");
    }

    // Dragging the set elsewhere keeps it, and a later click is unaffected.
    let (mut app, buffer, selected) = setup();
    let row = row_for(&buffer, area, "tree-1.rs");
    mouse(&mut app, down, x, row);
    mouse(&mut app, drag, x, row + 1);
    mouse(&mut app, up, x, row + 1);
    assert_eq!(app.explorer_multi_selected.as_slice(), selected);
    assert!(app.explorer_click_collapse.is_none());
}

#[test]
fn explorer_preview_keeps_the_clicked_file_in_place_for_the_second_click() {
    let workspace = tempfile::tempdir().unwrap();
    for index in 0..40 {
        std::fs::write(
            workspace.path().join(format!("tree-{index:02}.rs")),
            "source",
        )
        .unwrap();
    }
    let area = Rect::new(5, 2, 40, 20);
    let mut app = fixture(0);
    app.show_explorer = true;
    app.show_open_editors = false;
    app.explorer = crate::explorer::FileExplorer::new(workspace.path().to_path_buf());
    app.explorer.scroll_offset = 5;
    let buffer = draw(&mut app, area);
    let row = row_for(&buffer, area, "tree-05.rs");
    let target = app.explorer.entries[5].path.clone();

    for preview in [true, false] {
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            area.x + 8,
            row,
        );
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            area.x + 8,
            row,
        );
        // Match the event loop's active-file reveal before the next paint.
        assert!(!app.explorer.reveal_file_centered_deferred(&target));
        let buffer = draw(&mut app, area);
        assert_eq!(app.editor().unwrap().file_path.as_ref(), Some(&target));
        assert_eq!(app.tabs[app.active_tab].preview, preview);
        assert_eq!(app.explorer.scroll_offset, 5);
        assert_eq!(row_for(&buffer, area, "tree-05.rs"), row);
    }
}

#[test]
fn explorer_open_editors_grows_past_five_and_keeps_tree_pointer_actions_aligned() {
    for sidebar_right in [false, true] {
        let area = Rect::new(5, 2, 40, 30);
        let mut app = fixture(0);
        app.sidebar_right = sidebar_right;
        for count in 1..=12 {
            let mut editor = Editor::new();
            editor.file_path = Some(format!("open-{:02}.rs", count - 1).into());
            app.tabs.push(Tab::new_file(editor));
            let buffer = draw(&mut app, area);
            for index in 0..count {
                assert_eq!(
                    row_for(&buffer, area, &format!("open-{index:02}.rs")),
                    area.y + 2 + index as u16
                );
            }
            let last_row = row_for(&buffer, area, &format!("open-{:02}.rs", count - 1));
            mouse(
                &mut app,
                MouseEventKind::Down(MouseButton::Left),
                area.x + 8,
                last_row,
            );
            assert_eq!(app.active_tab, count - 1);
            assert_eq!(
                row_for(&buffer, area, "tree-00.rs"),
                area.y + 3 + count as u16
            );
        }

        let buffer = draw(&mut app, area);
        let tree_row = row_for(&buffer, area, "tree-01.rs");
        mouse(&mut app, MouseEventKind::Moved, area.x + 8, tree_row);
        assert_eq!(app.hovered_explorer, Some(1));
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Right),
            area.x + 8,
            tree_row,
        );
        assert_eq!(
            app.explorer_context_target,
            Some(app.explorer.entries[1].path.clone())
        );
        app.explorer_context_active = false;
        app.dragging_explorer_path = Some(app.explorer.entries[0].path.clone());
        crate::mouse_drag::handle_left_drag(
            &mut app,
            area.x + 8,
            tree_row,
            area.x + 8,
            tree_row - 1,
            KeyModifiers::NONE,
        );
        assert_eq!(app.explorer_drop_target_idx, Some(1));
        app.dragging_explorer_path = None;
        crate::mouse::handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: area.x + 8,
                row: tree_row,
                modifiers: KeyModifiers::CONTROL,
            },
        );
        assert_eq!(app.explorer.selected, 1);

        let close_row = row_for(&buffer, area, "open-10.rs");
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            area.right() - 2,
            close_row,
        );
        assert_eq!(app.tabs.len(), 11);
        assert!(
            app.tabs
                .iter()
                .all(|tab| tab.editor.file_name() != "open-10.rs")
        );
        let buffer = draw(&mut app, area);
        assert_eq!(row_for(&buffer, area, "tree-00.rs"), area.y + 14);
    }
}

#[test]
fn explorer_open_editors_overflow_scrolls_independently_and_targets_visible_tabs() {
    let area = Rect::new(5, 2, 40, 12);
    let mut app = fixture(18);
    app.active_tab = 17;
    let buffer = draw(&mut app, area);
    let last_row = row_for(&buffer, area, "open-17.rs");
    let tree_row = row_for(&buffer, area, "tree-00.rs");
    assert!(last_row < tree_row);
    assert!(row_text(&buffer, area, area.y + 1).contains("/18"));

    // Manual scrolling must survive redraws even while the active tab is offscreen.
    for _ in 0..20 {
        mouse(&mut app, MouseEventKind::ScrollUp, area.x + 8, area.y + 2);
        draw(&mut app, area);
    }
    let buffer = draw(&mut app, area);
    assert_eq!(app.open_editors_scroll_offset, 0);
    row_for(&buffer, area, "open-00.rs");
    assert_eq!(app.active_tab, 17);
    assert_eq!(app.explorer.scroll_offset, 0);

    for _ in 0..20 {
        mouse(&mut app, MouseEventKind::ScrollDown, area.x + 8, area.y + 2);
        draw(&mut app, area);
    }
    let buffer = draw(&mut app, area);
    row_for(&buffer, area, "open-17.rs");
    let offset = app.open_editors_scroll_offset;
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.x + 8,
        area.y + 2,
    );
    assert_eq!(app.active_tab, offset);
    mouse(
        &mut app,
        MouseEventKind::Moved,
        area.right() - 4,
        area.y + 3,
    );
    let buffer = draw(&mut app, area);
    let close_col = (area.x..area.right())
        .find(|&x| buffer[(x, area.y + 3)].symbol() == "×")
        .expect("visible close control beside the scrollbar");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        close_col,
        area.y + 3,
    );
    assert_eq!(app.tabs.len(), 17);
    assert!(
        app.tabs
            .iter()
            .all(|tab| tab.editor.file_name() != format!("open-{:02}.rs", offset + 1))
    );
    draw(&mut app, area);
    let offset = app.open_editors_scroll_offset;
    mouse(&mut app, MouseEventKind::ScrollDown, area.x + 8, tree_row);
    assert!(app.explorer.scroll_offset > 0);
    assert_eq!(app.open_editors_scroll_offset, offset);

    // A newly selected tab is revealed after manually scrolling away from it.
    mouse(&mut app, MouseEventKind::ScrollUp, area.x + 8, area.y + 2);
    app.active_tab = 0;
    let buffer = draw(&mut app, area);
    row_for(&buffer, area, "open-00.rs");
    assert_eq!(app.open_editors_scroll_offset, 0);

    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.x + 8,
        area.y + 1,
    );
    let buffer = draw(&mut app, area);
    assert!(!app.show_open_editors);
    assert!((area.y..area.bottom()).all(|row| !row_text(&buffer, area, row).contains("open-")));
    app.explorer.scroll_offset = 0;
    let buffer = draw(&mut app, area);
    assert_eq!(row_for(&buffer, area, "tree-00.rs"), area.y + 3);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.x + 8,
        area.y + 1,
    );
    let buffer = draw(&mut app, area);
    row_for(&buffer, area, "open-00.rs");

    app.tabs.truncate(2);
    let buffer = draw(&mut app, area);
    row_for(&buffer, area, "open-01.rs");
    assert!(!row_text(&buffer, area, area.y + 1).contains('/'));
    assert_eq!(row_for(&buffer, area, "tree-00.rs"), area.y + 5);
}

#[test]
fn explorer_open_editors_resize_keeps_active_tab_visible_and_small_surfaces_contained() {
    let mut app = fixture(18);
    app.active_tab = 17;
    for height in [30, 12, 6, 40, 4, 3, 2, 1, 0] {
        for width in [40, 1, 0] {
            let area = Rect::new(5, 2, width, height);
            let buffer = draw(&mut app, area);
            if height >= 4 && width == 40 {
                row_for(&buffer, area, "open-17.rs");
            }
            for y in 0..45 {
                for x in 0..60 {
                    if !area.contains((x, y).into()) {
                        assert_eq!(buffer.cell((x, y)).unwrap().symbol(), " ");
                    }
                }
            }
        }
    }
}

fn workbench(app: &mut App) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, app))
        .unwrap()
        .buffer
        .clone()
}

#[test]
fn explorer_open_editors_scrollbar_is_visible_and_draggable_without_closing_tabs() {
    for sidebar_right in [false, true] {
        let mut app = fixture(40);
        app.sidebar_right = sidebar_right;
        app.explorer_width = 32;
        app.show_panel = false;
        app.active_tab = 39;
        let buffer = workbench(&mut app);
        let area = app.explorer_area.unwrap();
        let rows: Vec<_> = (area.y..area.bottom())
            .filter(|&row| row_text(&buffer, area, row).contains("open-"))
            .collect();
        let bar_x = area.right() - if sidebar_right { 1 } else { 2 };
        let bar = Rect::new(bar_x, rows[0], 1, rows.len() as u16);
        let seam = if sidebar_right {
            area.x
        } else {
            area.right() - 1
        };
        assert!(
            rows.iter().all(|&row| buffer[(bar.x, row)].symbol() == "▐"),
            "every visible Open Editors row must have a scrollbar track"
        );
        assert_ne!(bar.x, seam);

        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            bar.x,
            bar.y,
        );
        assert_eq!(app.open_editors_scroll_offset, 0);
        assert_eq!(app.active_tab, 39);
        assert_eq!(app.tabs.len(), 40);
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            bar.x,
            bar.y,
        );
        let buffer = workbench(&mut app);
        row_for(&buffer, area, "open-00.rs");
        assert_ne!(buffer[(bar.x, bar.y)].fg, buffer[(bar.x, bar.y)].bg);
        for _ in 0..3 {
            mouse(&mut app, MouseEventKind::ScrollDown, bar.x, bar.y);
        }
        let buffer = workbench(&mut app);
        assert!(app.open_editors_scroll_offset > 0);
        assert_eq!(
            buffer[(bar.x, bar.y)].fg,
            buffer[(bar.x, bar.y)].bg,
            "the thumb must move with wheel scrolling"
        );
        let grab = (bar.y..bar.bottom())
            .rfind(|&row| buffer[(bar.x, row)].fg != buffer[(bar.x, row)].bg)
            .expect("visible Open Editors thumb");
        let offset = app.open_editors_scroll_offset;
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            bar.x,
            grab,
        );
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            seam,
            grab,
        );
        assert_eq!(app.open_editors_scroll_offset, offset);
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            seam,
            1000,
        );
        let buffer = workbench(&mut app);
        assert_eq!(app.open_editors_scroll_offset, 40 - bar.height as usize);
        row_for(&buffer, area, "open-39.rs");
        assert_eq!(app.explorer.scroll_offset, 0);
        assert_eq!(app.explorer_width, 32);
        assert_eq!(app.active_tab, 39);
        assert_eq!(app.tabs.len(), 40);
        assert!(!app.resizing_explorer);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 50, 0);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), bar.x, 0);
        assert_eq!(app.open_editors_scroll_offset, 40 - bar.height as usize);

        // A long filename must still leave a visible, separate close control.
        let first = app.open_editors_scroll_offset;
        let name = "a-very-long-open-editor-filename-that-needs-truncation.rs";
        app.tabs[first].editor.file_path = Some(name.into());
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            area.x + 8,
            bar.y,
        );
        assert_eq!(app.active_tab, first);
        let buffer = workbench(&mut app);
        let close = (area.x..bar.x)
            .find(|&x| buffer[(x, bar.y)].symbol() == "×")
            .expect("close button beside the scrollbar");
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            close,
            bar.y,
        );
        assert_eq!(app.tabs.len(), 39);
        assert!(app.tabs.iter().all(|tab| tab.editor.file_name() != name));
    }
}

#[test]
fn explorer_open_editors_scrollbar_disappears_when_collapsed_or_all_tabs_fit() {
    for sidebar_right in [false, true] {
        let mut app = fixture(18);
        app.sidebar_right = sidebar_right;
        app.explorer.entries.clear();
        let area = Rect::new(5, 2, 40, 12);
        let x = area.right() - if sidebar_right { 1 } else { 2 };
        let buffer = draw(&mut app, area);
        assert_eq!(buffer[(x, area.y + 2)].symbol(), "▐");
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            area.x + 8,
            area.y + 1,
        );
        let buffer = draw(&mut app, area);
        assert!(!app.show_open_editors);
        assert!((area.y..area.bottom()).all(|y| buffer[(x, y)].symbol() != "▐"));
        app.show_open_editors = true;
        let buffer = draw(&mut app, Rect::new(area.x, area.y, area.width, 40));
        assert!((area.y..area.y + 40).all(|y| buffer[(x, y)].symbol() != "▐"));
        app.tabs.truncate(2);
        let buffer = draw(&mut app, area);
        assert!((area.y..area.bottom()).all(|y| buffer[(x, y)].symbol() != "▐"));
    }
}

#[test]
fn open_editors_right_click_opens_the_tab_menu_for_that_row() {
    let area = Rect::new(5, 2, 40, 12);
    let mut app = fixture(18);
    app.active_tab = 17;
    let buffer = draw(&mut app, area);
    // The list is scrolled to the active tab: hit testing must follow it.
    let row = row_for(&buffer, area, "open-16.rs");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Right),
        area.x + 8,
        row,
    );
    assert!(app.tab_context_active);
    assert!(!app.explorer_context_active);
    assert_eq!(app.tab_context_tab, 16);
    assert_eq!(app.tab_context_pos, (area.x + 8, row + 1));
    assert!(!app.tab_context_command_disabled("tab_select_compare"));

    app.close_tab_context_menu();
    let tree_row = row_for(&buffer, area, "tree-00.rs");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Right),
        area.x + 8,
        tree_row,
    );
    assert!(!app.tab_context_active);
    assert!(app.explorer_context_active);
}
