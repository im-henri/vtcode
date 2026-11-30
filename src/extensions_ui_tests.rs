use crate::{
    app::{ActivePane, App, TabKind},
    app_extension_catalog::InstallState,
    extensions::ExtensionState,
    ui_extensions::{self, Action},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};

fn fixture(count: usize) -> (tempfile::TempDir, App) {
    let root = tempfile::tempdir().unwrap();
    for index in 0..count {
        let directory = root.path().join(format!("ext{index:02}"));
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(
            directory.join("extension.json"),
            serde_json::json!({
                "id":format!("test.ext{index:02}"), "name":format!("Test Extension {index:02}"),
                "version":"1.0.0", "description":"Useful tools for your workspace",
                "main":"extension.wasm", "enabled":false,
                "repository":"https://github.com/vtcode/example"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(directory.join("README.md"), format!("# Test Extension {index:02}\n\nDocumentation for this extension.\n\n## Getting started\n\n{}", (0..60).map(|line| format!("- Documentation line {line:02}: Unicode 世界 👩‍💻 e\u{301}\n")).collect::<String>())).unwrap();
    }
    let mut app = App::test_new();
    app.extension_manager.search_roots = vec![root.path().to_path_buf()];
    app.extension_manager.scan_and_sync();
    assert_eq!(app.extension_manager.len(), count);
    for (index, record) in app.extension_manager.records.iter_mut().enumerate() {
        record.state = match index % 3 {
            0 => ExtensionState::Loaded,
            1 => ExtensionState::Error,
            _ => ExtensionState::Unloaded,
        };
        record.manifest.enabled = record.state != ExtensionState::Unloaded;
        record.last_error =
            (record.state == ExtensionState::Error).then(|| "An example activation failure".into());
        record.status_text = "Ready".into();
        record.logs = (0..40)
            .map(|line| format!("log {line:02}: {}", "世界 👩‍💻 e\u{301} ".repeat(10)))
            .collect();
    }
    app.open_extensions_sidebar();
    app.mouse_col = u16::MAX;
    app.mouse_row = u16::MAX;
    (root, app)
}
fn sidebar(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    app.explorer_area = Some(terminal.backend().buffer().area);
    terminal
        .draw(|f| ui_extensions::draw(f, app, f.area()))
        .unwrap();
}
fn info(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    terminal
        .draw(|f| crate::ui_extension_info::draw_extension_info(f, app, f.area()))
        .unwrap();
}
fn key(app: &mut App, code: KeyCode) {
    crate::input_keyboard::handle_keyboard_event(app, KeyEvent::new(code, KeyModifiers::empty()));
}
fn event(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::empty(),
    }
}
fn text(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}
fn find(terminal: &Terminal<TestBackend>, value: &str) -> (u16, u16) {
    let buffer = terminal.backend().buffer();
    for y in buffer.area.y..buffer.area.bottom() {
        let row: String = (buffer.area.x..buffer.area.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        if let Some(index) = row.find(value) {
            return (row[..index].chars().count() as u16, y);
        }
    }
    panic!("Missing {value}: {}", text(terminal));
}

#[test]
fn extensions_ui_navigation_respects_queries_and_status_filters() {
    let (_root, mut app) = fixture(9);
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();
    app.extensions_filter = "@error extension".into();
    sidebar(&mut app, &mut terminal);
    assert_eq!(app.extensions_selected, 1);
    key(&mut app, KeyCode::Down);
    assert_eq!(app.extensions_selected, 4);
    key(&mut app, KeyCode::End);
    assert_eq!(app.extensions_selected, 7);
    assert_eq!(
        crate::ui_extension_info::tab_extension_id(&app.tabs[app.active_tab]).as_deref(),
        Some("test.ext07")
    );
    key(&mut app, KeyCode::Home);
    assert_eq!(app.extensions_selected, 1);
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.tabs[app.active_tab].kind, TabKind::ExtensionInfo);
    assert_eq!(
        crate::ui_extension_info::tab_extension_id(&app.tabs[app.active_tab]).as_deref(),
        Some("test.ext01")
    );
    app.active_pane = ActivePane::Explorer;
    app.extensions_filter = "no matches".into();
    sidebar(&mut app, &mut terminal);
    let count = app.tabs.len();
    key(&mut app, KeyCode::Enter);
    app.extensions_unload_selected();
    assert_eq!(app.tabs.len(), count);
    assert_eq!(
        app.extension_manager.records[0].state,
        ExtensionState::Loaded
    );
    assert!(app.ext_sidebar.rows.is_empty());
    key(&mut app, KeyCode::Esc);
    assert!(app.extensions_filter.is_empty());
}

#[test]
fn extensions_ui_browsing_reuses_previews_and_explicit_open_keeps_pages() {
    let (_root, mut app) = fixture(3);
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();
    sidebar(&mut app, &mut terminal);
    let first = app.ext_sidebar.rows[0].1;
    crate::mouse::handle_mouse(
        &mut app,
        event(
            MouseEventKind::Down(MouseButton::Left),
            first.x + 7,
            first.y,
        ),
    );
    assert!(app.tabs[app.active_tab].preview);
    assert_eq!(app.active_pane, ActivePane::Explorer);
    sidebar(&mut app, &mut terminal);
    let second = app.ext_sidebar.rows[1].1;
    crate::mouse::handle_mouse(
        &mut app,
        event(
            MouseEventKind::Down(MouseButton::Left),
            second.x + 7,
            second.y,
        ),
    );
    assert_eq!(
        app.tabs
            .iter()
            .filter(|tab| tab.kind == TabKind::ExtensionInfo)
            .count(),
        1
    );
    key(&mut app, KeyCode::Enter);
    assert!(!app.tabs[app.active_tab].preview);
    ui_extensions::handle_click(&mut app, 1, 2);
    assert!(app.ext_sidebar.search_focused);
    app.preview_extension_info_tab("test.ext00");
    assert_eq!(
        app.tabs
            .iter()
            .filter(|tab| tab.kind == TabKind::ExtensionInfo)
            .count(),
        2
    );
    assert!(
        !crate::ui_chrome_tabs::tab_display_name(&app, app.active_tab, &app.tabs[app.active_tab])
            .contains("ext-info:")
    );
}

#[test]
fn extensions_ui_scroll_does_not_change_selection_and_filter_clicks_preserve_search() {
    let (_root, mut app) = fixture(12);
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();
    sidebar(&mut app, &mut terminal);
    let selected = app.extensions_selected;
    let area = app.ext_sidebar.list_area;
    crate::mouse_scroll::handle_scroll_down(
        &mut app,
        area.x + 7,
        area.y + 1,
        KeyModifiers::empty(),
    );
    sidebar(&mut app, &mut terminal);
    assert!(app.extensions_scroll > 0);
    assert_eq!(app.extensions_selected, selected);
    app.extensions_filter = "Extension @ENABLED".into();
    sidebar(&mut app, &mut terminal);
    let (_, filter) = app
        .ext_sidebar
        .actions
        .iter()
        .find(|(action, _)| *action == Action::Filter("@disabled"))
        .copied()
        .unwrap();
    ui_extensions::handle_click(&mut app, filter.x, filter.y);
    assert_eq!(app.extensions_filter, "Extension @disabled");
    assert_eq!(app.extensions_selected, 2);
    sidebar(&mut app, &mut terminal);
    assert!(app.ext_sidebar.rows.iter().all(|(index, _)| index % 3 == 2));
    let (_, collapse) = app
        .ext_sidebar
        .actions
        .iter()
        .find(|(action, _)| *action == Action::Collapse(1))
        .copied()
        .unwrap();
    ui_extensions::handle_click(&mut app, collapse.x, collapse.y);
    sidebar(&mut app, &mut terminal);
    assert!(app.ext_sidebar.rows.is_empty());
    key(&mut app, KeyCode::Down);
    assert_eq!(
        app.ext_sidebar.collapsed,
        [false; crate::ui_extensions::SECTIONS]
    );
}

#[test]
fn extensions_ui_info_actions_target_the_open_page_and_protect_it_from_edits() {
    let (_root, mut app) = fixture(3);
    app.open_extension_info_tab("test.ext00");
    app.extensions_selected = 1;
    let mut terminal = Terminal::new(TestBackend::new(110, 35)).unwrap();
    info(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Getting started"));
    let (x, y) = find(&terminal, "Disable");
    crate::mouse::handle_mouse(
        &mut app,
        event(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    assert_eq!(
        app.extension_manager.records[0].state,
        ExtensionState::Unloaded
    );
    assert_eq!(
        app.extension_manager.records[1].state,
        ExtensionState::Error
    );
    let before = app.tabs[app.active_tab].editor.rope.to_string();
    key(&mut app, KeyCode::Char('x'));
    assert_eq!(app.tabs[app.active_tab].editor.rope.to_string(), before);
    assert!(!app.tabs[app.active_tab].editor.modified);
    info(&mut app, &mut terminal);
    key(&mut app, KeyCode::End);
    info(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Documentation line 59"));
    key(&mut app, KeyCode::Right);
    info(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Commands"));
    key(&mut app, KeyCode::Right);
    info(&mut app, &mut terminal);
    key(&mut app, KeyCode::End);
    info(&mut app, &mut terminal);
    assert!(text(&terminal).contains("log 39"));
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.active_pane, ActivePane::Explorer);
}

#[test]
fn extensions_ui_manifest_buttons_show_registered_commands_and_run_them() {
    let (_root, mut app) = fixture(3);
    let record = &mut app.extension_manager.records[0];
    record.manifest.buttons = vec![
        crate::extension_manifest::ManifestButton {
            command: "calc.open".into(),
            title: None,
        },
        crate::extension_manifest::ManifestButton {
            command: "calc.missing".into(),
            title: Some("Never Shown".into()),
        },
    ];
    app.open_extension_info_tab("test.ext00");
    let mut terminal = Terminal::new(TestBackend::new(110, 35)).unwrap();
    info(&mut app, &mut terminal);
    assert!(!text(&terminal).contains("Open Calculator"));

    // A button appears once the running extension registers its command.
    app.extension_manager.records[0].commands = vec![crate::extension_manifest::ExtensionCommand {
        id: "calc.open".into(),
        title: "Open Calculator".into(),
        runtime_index: 0,
    }];
    info(&mut app, &mut terminal);
    assert!(!text(&terminal).contains("Never Shown"));
    let (x, y) = find(&terminal, "Open Calculator");
    let (_, management_y) = find(&terminal, "Disable");
    assert!(y > management_y, "extension buttons sit on their own row");
    crate::mouse::handle_mouse(
        &mut app,
        event(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    // The fixture has no runtime, so the invocation reports it for this extension.
    let last = &app.notification_history.last().unwrap().0;
    assert_eq!(last, "Extension is not loaded: Test Extension 00");

    // The button is part of the Tab cycle: 6 management actions (Uninstall
    // included), 1 extension button and 3 sections bring focus back to it.
    app.notification_history.clear();
    for _ in 0..10 {
        key(&mut app, KeyCode::Tab);
    }
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        app.notification_history.last().unwrap().0,
        "Extension is not loaded: Test Extension 00"
    );
}

#[test]
fn extensions_ui_remove_needs_a_second_press_and_deletes_installed_files() {
    let (root, mut app) = fixture(3);
    app.open_extension_info_tab("test.ext00");
    let mut terminal = Terminal::new(TestBackend::new(110, 35)).unwrap();
    info(&mut app, &mut terminal);
    assert!(
        text(&terminal).contains("Uninstall"),
        "local copies in an extensions folder can be uninstalled too"
    );

    app.extension_manager.managed_roots = vec![root.path().to_path_buf()];
    info(&mut app, &mut terminal);
    let click = |app: &mut App, (x, y): (u16, u16)| {
        crate::mouse::handle_mouse(app, event(MouseEventKind::Down(MouseButton::Left), x, y));
        crate::mouse::handle_mouse(app, event(MouseEventKind::Up(MouseButton::Left), x, y));
    };
    click(&mut app, find(&terminal, "Uninstall"));
    info(&mut app, &mut terminal);
    assert!(
        root.path().join("ext00").exists(),
        "the first press only arms"
    );

    // Any other action disarms it.
    click(&mut app, find(&terminal, "Copy ID"));
    info(&mut app, &mut terminal);
    assert!(!text(&terminal).contains("Confirm Uninstall"));

    click(&mut app, find(&terminal, "Uninstall"));
    info(&mut app, &mut terminal);
    click(&mut app, find(&terminal, "Confirm Uninstall"));
    assert!(!root.path().join("ext00").exists());
    assert_eq!(app.extension_manager.len(), 2);
    assert!(
        app.extension_manager
            .views()
            .iter()
            .all(|view| view.id != "test.ext00")
    );
}

#[test]
fn extensions_ui_tiny_and_offset_layouts_keep_hit_regions_inside_their_surface() {
    let (_root, mut app) = fixture(3);
    for width in [1, 5, 16, 24, 38, 60] {
        for height in [1, 2, 5, 12, 24] {
            let mut terminal = Terminal::new(TestBackend::new(80, 35)).unwrap();
            let bounds = Rect::new(3, 2, width, height);
            terminal
                .draw(|f| ui_extensions::draw(f, &mut app, bounds))
                .unwrap();
            assert!(
                app.ext_sidebar
                    .actions
                    .iter()
                    .all(|(_, area)| area.intersection(bounds) == *area)
            );
            assert!(
                app.ext_sidebar
                    .rows
                    .iter()
                    .all(|(_, area)| area.intersection(bounds) == *area)
            );
            app.open_extension_info_tab("test.ext00");
            terminal
                .draw(|f| crate::ui_extension_info::draw_extension_info(f, &mut app, bounds))
                .unwrap();
            app.active_pane = ActivePane::Explorer;
        }
    }
    assert_eq!(ui_extensions::clip("👩‍💻e\u{301}世界", 4), "👩‍💻e\u{301}…");
}

#[test]
fn extensions_ui_split_pages_keep_independent_sections_and_active_actions() {
    let (_root, mut app) = fixture(3);
    app.open_extension_info_tab("test.ext00");
    app.open_extension_info_tab("test.ext01");
    app.create_split_group(app.active_tab);
    let active_group = app.active_group;
    let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
    terminal
        .draw(|f| crate::ui_chrome::draw_editor_section(f, &mut app, f.area()))
        .unwrap();
    let (x, y) = find(&terminal, "Retry");
    crate::mouse::handle_mouse(
        &mut app,
        event(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    assert_eq!(
        app.extension_manager.records[0].state,
        ExtensionState::Loaded
    );
    app.switch_group(1 - active_group);
    // Keys arriving between a tab switch and repaint must belong to the new page.
    key(&mut app, KeyCode::Right);
    terminal
        .draw(|f| crate::ui_chrome::draw_editor_section(f, &mut app, f.area()))
        .unwrap();
    assert!(text(&terminal).contains("Commands"));
    let (x, y) = find(&terminal, "Disable");
    crate::mouse::handle_mouse(
        &mut app,
        event(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    assert_eq!(
        app.extension_manager.records[0].state,
        ExtensionState::Unloaded
    );
}

#[test]
fn ui_combinations_inactive_extension_page_scrolls_without_moving_the_active_file() {
    let (_root, mut app) = fixture(1);
    app.open_extension_info_tab("test.ext00");
    app.tabs.push(crate::app::Tab::new_file(
        crate::editor::Editor::test_with_text(&"file line\n".repeat(200)),
    ));
    app.create_split_group(app.tabs.len() - 1);
    let group = app.active_group;
    let mut terminal = Terminal::new(TestBackend::new(180, 42)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let (x, y) = find(&terminal, "Documentation line 00");
    let before = app.editor().unwrap().scroll_offset;
    for _ in 0..10 {
        crate::mouse::handle_mouse(&mut app, event(MouseEventKind::ScrollDown, x, y));
    }
    assert_eq!(app.active_group, group);
    assert_eq!(app.editor().unwrap().scroll_offset, before);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(!text(&terminal).contains("Documentation line 00"));
}

#[test]
fn ui_combinations_inactive_extension_sections_activate_on_the_first_click() {
    let (_root, mut app) = fixture(1);
    app.open_extension_info_tab("test.ext00");
    app.tabs.push(crate::app::Tab::new_file(
        crate::editor::Editor::test_with_text("file line\n"),
    ));
    app.create_split_group(app.tabs.len() - 1);
    let group = app.active_group;
    let mut terminal = Terminal::new(TestBackend::new(180, 42)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let (x, y) = find(&terminal, "FEATURES");
    crate::mouse::handle_mouse(
        &mut app,
        event(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_ne!(app.active_group, group);
    assert!(text(&terminal).contains("Commands"));
}

#[test]
fn ui_combinations_replaced_extension_identity_rejects_previous_page_hit_areas() {
    let (_root, mut app) = fixture(2);
    app.open_extension_info_tab("test.ext00");
    let mut terminal = Terminal::new(TestBackend::new(180, 42)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let (x, y) = find(&terminal, "FEATURES");
    // A preview can be replaced between an input event and the next frame.
    // Keep the view identity to verify the represented extension as well.
    let index = app.active_tab;
    app.tabs[index].editor.file_path = Some("Test Extension 01 [ext-info:test.ext01]".into());
    crate::mouse::handle_mouse(
        &mut app,
        event(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(text(&terminal).contains("Documentation line 00"));
    assert!(!text(&terminal).contains("Commands"));
}

#[test]
fn extensions_ui_presentation() {
    let (_root, mut app) = fixture(6);
    let names = [
        "Hex Editor",
        "Rust Tools",
        "JSON Toolkit",
        "Markdown Preview",
        "Git Utilities",
        "Color Themes",
    ];
    for (record, name) in app.extension_manager.records.iter_mut().zip(names) {
        record.manifest.name = name.into();
        record.manifest.description = match name {
            "Hex Editor" => "Inspect and edit binary files with a hex / ASCII view.",
            "Rust Tools" => "Language tools and diagnostics for Rust.",
            "JSON Toolkit" => "Format, validate, and explore JSON documents.",
            _ => "Useful tools for your everyday editing.",
        }
        .into();
    }
    app.open_extension_info_tab("test.ext00");
    app.active_pane = ActivePane::Explorer;
    let readme = app.extension_manager.records[0]
        .manifest_path
        .parent()
        .unwrap()
        .join("README.md");
    std::fs::write(readme, "# Hex Editor\n\nInspect and edit binary files directly in VTCode, with synchronized hexadecimal and ASCII views.\n\n## Getting started\n\nOpen a binary file and choose **Hex Editor** from the editor picker. Select a byte to inspect its value, then type to edit.\n\n## Built for binary editing\n\n- Browse bytes in hexadecimal and ASCII.\n- Find and replace byte sequences.\n- Undo and redo changes before saving.\n- Keep large files responsive while you work.\n\n## Keyboard shortcuts\n\n| Action | Shortcut |\n| --- | --- |\n| Find bytes | Ctrl+F |\n| Save changes | Ctrl+S |\n| Undo | Ctrl+Z |\n\n## Extension commands\n\nUse the **Features** tab to see registered commands. Open **Runtime** to inspect activation status and console output.\n").unwrap();
    for (width, height, sidebar_width, name) in [
        (168, 46, 44, "extensions-wide"),
        (100, 30, 36, "extensions-compact"),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                ui_extensions::draw(f, &mut app, Rect::new(0, 0, sidebar_width, height));
                crate::ui_chrome::draw_editor_section(
                    f,
                    &mut app,
                    Rect::new(sidebar_width + 1, 0, width - sidebar_width - 1, height),
                );
            })
            .unwrap();
        assert!(text(&terminal).contains("Getting started"));
        crate::ui_control_visibility_tests::snapshot(terminal.backend().buffer(), name);
    }
}

#[test]
fn extensions_ui_groups_installed_disabled_and_failed_extensions() {
    let (_root, mut app) = fixture(6);
    let mut terminal = Terminal::new(TestBackend::new(44, 40)).unwrap();
    sidebar(&mut app, &mut terminal);
    let headers: Vec<u16> = ["INSTALLED", "DISABLED", "ERRORS"]
        .iter()
        .map(|label| find(&terminal, label).1)
        .collect();
    assert!(
        headers.windows(2).all(|pair| pair[0] < pair[1]),
        "{headers:?}"
    );
    let order: Vec<usize> = app
        .ext_sidebar
        .rows
        .iter()
        .map(|(index, _)| *index)
        .collect();
    assert_eq!(order, [0, 3, 2, 5, 1, 4]);
    // Each card sits below its own header and above the next one.
    for (index, area) in &app.ext_sidebar.rows {
        let group = ui_extensions::group_of(app.extension_manager.records[*index].state);
        assert!(area.y > headers[group]);
        assert!(headers.get(group + 1).is_none_or(|next| area.y < *next));
    }
    // Keyboard browsing follows the drawn order and skips folded sections.
    app.ext_sidebar.search_focused = false;
    key(&mut app, KeyCode::Home);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    assert_eq!(app.extensions_selected, 2);
    let (_, fold) = app
        .ext_sidebar
        .actions
        .iter()
        .find(|(action, _)| *action == Action::Collapse(1))
        .copied()
        .unwrap();
    ui_extensions::handle_click(&mut app, fold.x, fold.y);
    sidebar(&mut app, &mut terminal);
    assert!(text(&terminal).contains("DISABLED"));
    assert!(app.ext_sidebar.rows.iter().all(|(index, _)| index % 3 != 2));
    key(&mut app, KeyCode::Home);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    assert_eq!(app.extensions_selected, 1);
    // Sections with no matches are hidden.
    app.extensions_filter = "@error".into();
    sidebar(&mut app, &mut terminal);
    assert!(!text(&terminal).contains("INSTALLED"));
    assert!(text(&terminal).contains("ERRORS"));
}

fn marketplace_fixture() -> (tempfile::TempDir, App) {
    let (root, mut app) = fixture(2);
    // Installed by the editor, so update checks apply.
    app.extension_manager.managed_roots = vec![root.path().to_path_buf()];
    let listing = |id: &str, name: &str, repository: &str| crate::extension_catalog::Listing {
        id: id.into(),
        name: name.into(),
        description: format!("{name} description"),
        repository: repository.into(),
        marketplace: "VTCode Official".into(),
        official: true,
    };
    app.ext_catalog.catalog = crate::extension_catalog::Catalog {
        listings: vec![
            listing(
                "vtcode.hex-editor",
                "Hex Editor",
                "https://github.com/im-henri/vtcode-ext-hex-editor",
            ),
            // Already installed: listed only under its installed section.
            listing(
                "test.ext00",
                "Installed One",
                "https://github.com/vtcode/example",
            ),
        ],
        latest: [(
            "vtcode/example".to_string(),
            crate::extension_versions::ReleaseVersion {
                name: "v2.0.0".into(),
                release_id: 1,
                asset_id: 2,
                size: 3,
                sha256: "a".repeat(64),
                prerelease: false,
            },
        )]
        .into(),
        errors: vec![],
        ..Default::default()
    };
    app.clamp_extensions_selection();
    (root, app)
}

#[test]
fn marketplace_listings_offer_install_with_a_version_menu_and_updates() {
    let (_root, mut app) = marketplace_fixture();
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();
    sidebar(&mut app, &mut terminal);
    let screen = text(&terminal);
    assert!(screen.contains("MARKETPLACE"), "{screen}");
    assert!(screen.contains("Hex Editor"));
    assert!(!screen.contains("Installed One"));
    assert!(screen.contains("vtcode ✓"));
    assert!(screen.contains(" Install "));
    assert!(screen.contains("↑ v2.0.0"), "{screen}");
    assert!(screen.contains(" ↑2 "), "{screen}");
    for action in [
        Action::InstallListing(0),
        Action::ChooseVersion(0),
        Action::Update(0),
        Action::UpdateAll,
    ] {
        assert!(
            app.ext_sidebar.actions.iter().any(|(a, _)| *a == action),
            "{action:?}"
        );
    }

    // The listing is browsed like any card; Enter installs it.
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::End);
    assert_eq!(app.extensions_selected, ui_extensions::LISTING);
    sidebar(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Enter Install"));

    // An install in progress replaces the buttons.
    app.ext_catalog.installs.insert(
        "im-henri/vtcode-ext-hex-editor".into(),
        InstallState::Installing,
    );
    sidebar(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Installing…"));
    assert!(
        !app.ext_sidebar
            .actions
            .iter()
            .any(|(a, _)| *a == Action::InstallListing(0))
    );

    app.extensions_filter = "@marketplace".into();
    sidebar(&mut app, &mut terminal);
    assert_eq!(app.ext_sidebar.rows.len(), 1);
    assert_eq!(app.ext_sidebar.rows[0].0, ui_extensions::LISTING);

    app.extensions_filter = "@updates".into();
    app.clamp_extensions_selection();
    sidebar(&mut app, &mut terminal);
    assert_eq!(app.ext_sidebar.rows.len(), 2);
    assert!(app.ext_sidebar.rows.iter().all(|(key, _)| *key < 2));

    // Once installed at the newest version, neither listing nor update remains.
    app.extensions_filter.clear();
    app.ext_catalog.catalog.latest.clear();
    app.ext_catalog.catalog.listings.truncate(0);
    sidebar(&mut app, &mut terminal);
    let screen = text(&terminal);
    assert!(
        screen.contains("The marketplace lists no extensions."),
        "{screen}"
    );
    assert!(!screen.contains("↑ v") && !screen.contains(" ↑2 "));
}

#[test]
fn marketplace_keeps_install_feedback_visible_through_failure_retry_and_discovery() {
    let (root, mut app) = marketplace_fixture();
    let listing = app.marketplace_listings().remove(0);
    let key = listing.key();
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();
    app.begin_extension_package_install(&key).unwrap();
    app.finish_extension_package_install(key.clone(), Err("GitHub returned HTTP 403".into()));
    sidebar(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Install failed"));
    assert!(text(&terminal).contains("Retry"));
    let (_, details) = app
        .ext_sidebar
        .actions
        .iter()
        .find(|(action, _)| *action == Action::InstallDetails(ui_extensions::LISTING))
        .copied()
        .unwrap();
    ui_extensions::handle_click(&mut app, details.x, details.y);
    assert!(app.side_notice.visible());

    app.begin_extension_package_install(&key).unwrap();
    assert!(!app.side_notice.visible());
    app.bg_extension_scan_running = true;
    app.finish_extension_package_install(
        key.clone(),
        Ok(vec![crate::extension_install::InstalledExtension {
            id: listing.id.clone(),
            name: listing.name.clone(),
            version: "1.2.0".into(),
            repository: listing.repository.clone(),
            tag: "v1.2.0".into(),
            asset_id: 123,
            sha256: "a".repeat(64),
        }]),
    );
    let generation = app.extension_scan_generation;
    assert!(!app.finish_extension_install_scan(generation - 1));
    assert!(app.begin_extension_package_install(&key).is_err());
    sidebar(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Loading…"));
    assert!(
        !app.ext_sidebar
            .actions
            .iter()
            .any(|(action, _)| *action == Action::InstallListing(0))
    );

    let installed = root.path().join(&listing.id);
    std::fs::create_dir(&installed).unwrap();
    std::fs::write(
        installed.join("extension.json"),
        serde_json::json!({
            "id": listing.id, "name": listing.name, "version": "1.2.0",
            "repository": listing.repository, "main": "extension.wasm", "enabled": false,
        })
        .to_string(),
    )
    .unwrap();
    let (discovered, notices) =
        crate::extension_manifest::discover_extensions(&[root.path().to_owned()]);
    app.apply_discovered_extensions(discovered, notices);
    assert!(app.ext_catalog.installs.is_empty());
    assert!(app.marketplace_listings().is_empty());
    assert!(
        app.notification_history
            .iter()
            .any(|(text, _, _)| text == "Installed Hex Editor 1.2.0.")
    );
}

#[test]
fn extension_page_offers_an_update_to_the_newest_release() {
    let (_root, mut app) = marketplace_fixture();
    app.open_extension_info_tab("test.ext00");
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    info(&mut app, &mut terminal);
    assert!(text(&terminal).contains("Update to v2.0.0"));
}

#[test]
fn marketplace_section_shows_loading_failure_and_offline_instead_of_vanishing() {
    let (_root, mut app) = fixture(1);
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();

    app.ext_catalog.refreshing = true;
    sidebar(&mut app, &mut terminal);
    let screen = text(&terminal);
    assert!(screen.contains("MARKETPLACE"), "{screen}");
    assert!(screen.contains(" Checking… "), "{screen}");
    assert!(screen.contains("Loading marketplace…"));
    assert!(
        !app.ext_sidebar
            .actions
            .iter()
            .any(|(action, _)| *action == Action::Refresh),
        "a running check cannot be started again"
    );

    // Nothing installed at all: the marketplace still shows it is loading.
    let mut empty = App::test_new();
    empty.open_extensions_sidebar();
    empty.ext_catalog.refreshing = true;
    sidebar(&mut empty, &mut terminal);
    assert!(text(&terminal).contains("Loading marketplace…"));

    // The first open lists the marketplace without calling it an update check.
    empty.ext_catalog.refreshing = false;
    empty.ext_catalog.listing = true;
    sidebar(&mut empty, &mut terminal);
    let screen = text(&terminal);
    assert!(screen.contains("Loading marketplace…"), "{screen}");
    assert!(screen.contains(" Loading… "), "{screen}");
    assert!(!screen.contains("lists no extensions"), "{screen}");

    app.ext_catalog.refreshing = false;
    app.ext_catalog.catalog.errors = vec!["x/y: timed out".into()];
    sidebar(&mut app, &mut terminal);
    let screen = text(&terminal);
    assert!(screen.contains("Couldn't load the marketplace"), "{screen}");
    assert!(screen.contains(" Offline · Retry "), "{screen}");
    assert!(screen.contains("timed out"));

    let error = crate::extension_release_source::request_error(ureq::Error::Rustls(
        rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
    ));
    app.ext_catalog.catalog.errors = vec![format!("{error} (im-henri/vtcode-extensions)")];
    let mut narrow = Terminal::new(TestBackend::new(30, 29)).unwrap();
    sidebar(&mut app, &mut narrow);
    let screen = text(&narrow);
    let words = screen.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("Untrusted TLS certificate issuer."),
        "{screen}"
    );
    assert!(words.contains("VPN or proxy CA."), "{screen}");

    // Cached listings stay usable offline, marked as such.
    let (_root, mut cached) = marketplace_fixture();
    cached.ext_catalog.catalog.errors = vec!["offline".into()];
    sidebar(&mut cached, &mut terminal);
    let screen = text(&terminal);
    assert!(
        screen.contains("Hex Editor") && screen.contains("Offline"),
        "{screen}"
    );

    // A search that excludes the marketplace hides the section entirely.
    app.extensions_filter = "@enabled".into();
    sidebar(&mut app, &mut terminal);
    assert!(!text(&terminal).contains("MARKETPLACE"));
}

#[test]
fn installed_cards_uninstall_after_a_confirming_second_press() {
    let (root, mut app) = marketplace_fixture();
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();
    sidebar(&mut app, &mut terminal);
    assert_eq!(app.extensions_selected, 0);
    let uninstall = |app: &App| {
        app.ext_sidebar
            .actions
            .iter()
            .find(|(action, _)| *action == Action::Uninstall(0))
            .map(|(_, rect)| *rect)
    };
    // Every card offers it all the time, in place of a redundant "Enabled".
    let button = uninstall(&app).expect("card offers Uninstall");
    assert!(
        app.ext_sidebar
            .actions
            .iter()
            .any(|(action, _)| *action == Action::Uninstall(1))
    );
    assert!(text(&terminal).contains(" Uninstall "));
    assert!(!text(&terminal).contains("● Enabled"));
    // It looks like the Install button, not like a status label.
    let install = app
        .ext_sidebar
        .actions
        .iter()
        .find(|(action, _)| *action == Action::InstallListing(0))
        .map(|(_, rect)| *rect)
        .unwrap();
    let cell = |rect: Rect| terminal.backend().buffer()[(rect.x + 2, rect.y)].style();
    assert_eq!(cell(button).bg, cell(install).bg);
    assert_eq!(cell(button).fg, cell(install).fg);

    // First press asks to confirm; clicking anything else cancels.
    ui_extensions::handle_click(&mut app, button.x, button.y);
    sidebar(&mut app, &mut terminal);
    assert!(text(&terminal).contains(" Confirm? "));
    assert_eq!(app.extension_views().len(), 2);
    let (title_x, title_y) = find(&terminal, "EXTENSIONS");
    ui_extensions::handle_click(&mut app, title_x, title_y);
    sidebar(&mut app, &mut terminal);
    assert!(!text(&terminal).contains(" Confirm? "));

    // Two presses delete it; the marketplace offers it again.
    let directory = root.path().join("ext00");
    assert!(directory.exists());
    for _ in 0..2 {
        let button = uninstall(&app).unwrap();
        ui_extensions::handle_click(&mut app, button.x, button.y);
        sidebar(&mut app, &mut terminal);
    }
    assert!(!directory.exists());
    assert_eq!(app.extension_views().len(), 1);

    // The Delete key works the same way on the selected card.
    app.ext_sidebar.search_focused = false;
    app.extensions_selected = 0;
    key(&mut app, KeyCode::Delete);
    key(&mut app, KeyCode::Delete);
    assert!(app.extension_views().is_empty());
    // Nothing of that repository is installed now, so the marketplace offers it again.
    sidebar(&mut app, &mut terminal);
    let screen = text(&terminal);
    assert!(screen.contains("Installed One"), "{screen}");
}

#[test]
fn marketplace_header_has_a_filled_check_for_updates_button() {
    let (_root, mut app) = marketplace_fixture();
    let mut terminal = Terminal::new(TestBackend::new(44, 29)).unwrap();
    sidebar(&mut app, &mut terminal);
    let screen = text(&terminal);
    assert!(screen.contains(" Check for updates "), "{screen}");
    assert!(!screen.contains(" ↻ "), "the bare glyph button is gone");
    let (x, y) = find(&terminal, "Check for updates");
    let buffer = terminal.backend().buffer();
    let sidebar_bg = app.colors.bg_sidebar;
    assert_ne!(buffer[(x, y)].bg, sidebar_bg, "the button has its own fill");
    assert_ne!(
        buffer[(x - 1, y)].bg,
        sidebar_bg,
        "padding is part of the button"
    );
    ui_extensions::handle_click(&mut app, x + 3, y);
    assert!(
        app.notification_history
            .iter()
            .any(|(message, _, _)| message.contains("Checking extension marketplaces")),
        "clicking the button starts a check"
    );
    // A narrow sidebar keeps a shorter button rather than dropping it.
    let mut narrow = Terminal::new(TestBackend::new(26, 29)).unwrap();
    sidebar(&mut app, &mut narrow);
    assert!(text(&narrow).contains(" Check "), "{}", text(&narrow));
}
