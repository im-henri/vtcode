use crate::app::{App, Tab, WhitespaceMode};
use crate::settings::{Settings, SettingsScope};
use crate::ui_search_controls::{SearchControl, SearchScope};

#[path = "app_diff_layout_persistence_tests.rs"]
mod diff_layout;

fn fixture() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().to_path_buf());
    app.settings_global_path = dir.path().join("user/settings.json");
    app.settings_workspace_path = dir.path().join("workspace/settings.json");
    app.apply_effective_settings();
    app.settings_persistence_enabled = true;
    (dir, app)
}

fn saved(app: &App, scope: SettingsScope) -> Settings {
    crate::settings::load_from_file(match scope {
        SettingsScope::Global => &app.settings_global_path,
        SettingsScope::Workspace => &app.settings_workspace_path,
    })
}

#[test]
fn clock_preferences_are_opt_in_and_inherit_independently() {
    use crate::settings::ClockPosition;

    let (_dir, mut app) = fixture();
    assert_eq!(app.clock.position, ClockPosition::Off);
    assert!(!app.clock.show_date);
    for (id, kind) in [
        ("clock_position", "dropdown"),
        ("clock_show_date", "checkbox"),
    ] {
        assert_eq!(App::setting_field_kind(id), kind);
        assert_eq!(App::settings_category_for_id(id), 2);
        assert_eq!(App::settings_section_for_id(id), Some("Layout"));
    }

    app.settings_scope = SettingsScope::Global;
    app.apply_settings_dropdown_value("clock_position", "Top right");
    app.toggle_setting("clock_show_date");
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.clock_position, Some(ClockPosition::TopRight));
    assert_eq!(global.clock_show_date, Some(true));

    app.settings_scope = SettingsScope::Workspace;
    app.apply_settings_dropdown_value("clock_position", "Bottom left");
    let folder = saved(&app, SettingsScope::Workspace);
    assert_eq!(folder.clock_position, Some(ClockPosition::BottomLeft));
    assert_eq!(folder.clock_show_date, None);
    assert!(app.clock.show_date);
    app.toggle_setting("clock_show_date");
    assert!(!app.clock.show_date);

    app.settings_scope = SettingsScope::Global;
    let items = app.settings_items();
    for (id, expected) in [("clock_position", "Top right"), ("clock_show_date", "On")] {
        assert!(
            items
                .iter()
                .any(|(_, value, key)| key == id && value == expected)
        );
    }
    app.settings_scope = SettingsScope::Workspace;
    assert!(app.reset_setting_in_selected_scope("clock_position"));
    assert_eq!(app.clock.position, ClockPosition::TopRight);
    assert!(!app.clock.show_date);
    assert!(app.reset_setting_in_selected_scope("clock_show_date"));
    assert!(app.clock.show_date);
    app.settings_scope = SettingsScope::Global;
    assert!(app.reset_setting_in_selected_scope("clock_position"));
    assert_eq!(app.clock.position, ClockPosition::Off);
}

#[test]
fn diff_algorithm_defaults_to_smart_and_rebuilds_an_open_diff_when_switched() {
    use crate::diff_algorithm::DiffAlgorithm::{Classic, Smart};

    let (directory, mut app) = fixture();
    let base = directory.path().join("before.txt");
    let target = directory.path().join("after.txt");
    std::fs::write(&base, "begin\nmove me\nkeep one\nkeep two\nend\n").unwrap();
    std::fs::write(&target, "begin\nkeep one\nkeep two\nmove me\nend\n").unwrap();
    app.begin_path_compare(base, target);
    app.wait_for_background(std::time::Duration::from_secs(5), |app| {
        app.diff_render_cache
            .rows
            .iter()
            .any(|row| row.right_move.is_some())
    });
    assert_eq!(app.diff_algorithm, Smart);
    assert!(
        app.diff_render_cache
            .rows
            .iter()
            .any(|row| row.left_move.is_some())
    );
    assert_eq!(
        app.setting_dropdown_options("diff_algorithm").unwrap(),
        ["Smart", "Classic"]
    );

    app.execute_palette_command("toggle_diff_algorithm");
    app.wait_for_background(std::time::Duration::from_secs(5), |app| {
        app.diff_render_cache.algorithm == Classic
    });
    assert!(
        app.diff_render_cache
            .rows
            .iter()
            .all(|row| row.left_move.is_none() && row.right_move.is_none())
    );
    assert_eq!(
        saved(&app, SettingsScope::Global).diff_algorithm,
        Some(Classic)
    );
    let mut restarted = App::test_new();
    restarted.settings_global = saved(&app, SettingsScope::Global);
    restarted.apply_effective_settings();
    assert_eq!(restarted.diff_algorithm, Classic);

    app.settings_scope = SettingsScope::Workspace;
    app.apply_settings_dropdown_value("diff_algorithm", "Smart");
    app.wait_for_background(std::time::Duration::from_secs(5), |app| {
        app.diff_render_cache.algorithm == Smart
    });
    assert_eq!(
        saved(&app, SettingsScope::Workspace).diff_algorithm,
        Some(Smart)
    );
    assert!(
        app.settings_items()
            .iter()
            .any(|(_, value, id)| id == "diff_algorithm" && value == "Smart")
    );
    assert!(app.reset_setting_in_selected_scope("diff_algorithm"));
    assert_eq!(app.diff_algorithm, Classic);
}

#[test]
fn highlighting_words_across_tabs_is_opt_in_scoped_and_persisted() {
    let (_dir, mut app) = fixture();
    let id = "highlight_words_across_tabs";
    assert!(!app.highlight_words_across_tabs);
    assert_eq!(App::setting_field_kind(id), "checkbox");
    assert_eq!(App::settings_category_for_id(id), 3);
    assert_eq!(App::settings_section_for_id(id), Some("Code Decorations"));
    assert_eq!(App::setting_json_key(id), Some("highlightWordsAcrossTabs"));
    assert!(
        app.settings_items()
            .iter()
            .any(|(label, value, key)| label == "Highlight Words Across Tabs"
                && value == "Off"
                && key == id)
    );
    app.settings_scope = SettingsScope::Global;
    app.toggle_setting(id);
    assert!(app.highlight_words_across_tabs);
    assert_eq!(
        saved(&app, SettingsScope::Global).highlight_words_across_tabs,
        Some(true)
    );
    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting(id);
    assert!(!app.highlight_words_across_tabs);
    assert_eq!(
        saved(&app, SettingsScope::Workspace).highlight_words_across_tabs,
        Some(false)
    );
    let mut restarted = App::test_new();
    restarted.settings_global = saved(&app, SettingsScope::Global);
    restarted.settings_workspace = saved(&app, SettingsScope::Workspace);
    restarted.apply_effective_settings();
    assert!(!restarted.highlight_words_across_tabs);
    assert!(app.reset_setting_in_selected_scope(id));
    assert!(app.highlight_words_across_tabs);
    app.settings_scope = SettingsScope::Global;
    assert!(app.reset_setting_in_selected_scope(id));
    assert!(!app.highlight_words_across_tabs);
}

#[test]
fn compact_tab_names_are_opt_in_and_respect_settings_scopes() {
    let (_dir, mut app) = fixture();
    let id = "compact_tab_names";
    assert!(!app.compact_tab_names);
    assert_eq!(App::settings_section_for_id(id), Some("Editor Management"));
    assert!(app.settings_items().iter().any(|(label, value, key)| {
        label == "Compact Tab Names" && value == "Off" && key == id
    }));
    app.settings_scope = SettingsScope::Global;
    app.toggle_setting(id);
    assert!(app.compact_tab_names);
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.compact_tab_names, Some(true));

    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting(id);
    assert!(!app.compact_tab_names);
    assert_eq!(
        saved(&app, SettingsScope::Workspace).compact_tab_names,
        Some(false)
    );
    assert!(app.reset_setting_in_selected_scope(id));
    assert!(app.compact_tab_names);

    let mut restarted = App::test_new();
    restarted.settings_global = global;
    restarted.apply_effective_settings();
    assert!(restarted.compact_tab_names);
    restarted.settings_global = Settings::default();
    restarted.apply_session_settings();
    assert!(!restarted.compact_tab_names);
}

#[test]
fn dock_style_tabs_default_off_and_follow_workspace_overrides() {
    let (_dir, mut app) = fixture();
    let id = "dock_style_tabs";
    assert!(!app.dock_style_tabs);
    assert_eq!(App::settings_section_for_id(id), Some("Editor Management"));
    assert!(
        app.settings_items().iter().any(|(label, value, key)| {
            label == "Dock-Style Tabs" && value == "Off" && key == id
        })
    );

    app.settings_scope = SettingsScope::Global;
    app.toggle_setting(id);
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.dock_style_tabs, Some(true));
    assert_eq!(
        serde_json::to_value(&global).unwrap()["dockStyleTabs"],
        true
    );

    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting(id);
    let workspace = saved(&app, SettingsScope::Workspace);
    assert_eq!(workspace.dock_style_tabs, Some(false));
    assert!(!app.dock_style_tabs);
    assert!(app.reset_setting_in_selected_scope(id));
    assert!(app.dock_style_tabs);

    let mut restarted = App::test_new();
    restarted.settings_global = global;
    restarted.apply_effective_settings();
    assert!(restarted.dock_style_tabs);
    restarted.settings_global = Settings::default();
    restarted.apply_session_settings();
    assert!(!restarted.dock_style_tabs);
}

#[test]
fn dock_tab_alignment_defaults_to_center_and_follows_workspace_overrides() {
    use crate::settings::DockTabAlignment::{Center, Left};

    let (_dir, mut app) = fixture();
    let id = "dock_tab_alignment";
    assert_eq!(app.dock_tab_alignment, Center);
    assert_eq!(App::setting_field_kind(id), "dropdown");
    assert_eq!(App::settings_section_for_id(id), Some("Editor Management"));
    assert_eq!(
        app.setting_dropdown_options(id).unwrap(),
        ["Center", "Left"]
    );

    app.settings_scope = SettingsScope::Global;
    app.apply_settings_dropdown_value(id, "Left");
    assert!(!app.dock_style_tabs);
    assert_eq!(app.dock_tab_alignment, Left);
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(
        serde_json::to_value(&global).unwrap()["dockTabAlignment"],
        "left"
    );

    app.settings_scope = SettingsScope::Workspace;
    app.apply_settings_dropdown_value(id, "Center");
    assert_eq!(app.dock_tab_alignment, Center);
    assert_eq!(
        saved(&app, SettingsScope::Workspace).dock_tab_alignment,
        Some(Center)
    );
    assert!(app.reset_setting_in_selected_scope(id));
    assert_eq!(app.dock_tab_alignment, Left);
    assert!(app.settings_items().iter().any(|(label, value, key)| {
        label == "Dock Tab Alignment" && value == "Left" && key == id
    }));

    let mut restarted = App::test_new();
    restarted.settings_global = global;
    restarted.apply_effective_settings();
    assert_eq!(restarted.dock_tab_alignment, Left);
    restarted.settings_global = Settings::default();
    restarted.apply_session_settings();
    assert_eq!(restarted.dock_tab_alignment, Center);
}

#[test]
fn compact_tab_name_width_persists_and_resets_to_the_inherited_value() {
    let (_dir, mut app) = fixture();
    let id = "compact_tab_name_width";
    let default = crate::settings::DEFAULT_COMPACT_TAB_NAME_WIDTH;
    assert_eq!(app.compact_tab_name_width, default);
    assert_eq!(App::setting_field_kind(id), "number");
    assert_eq!(App::settings_section_for_id(id), Some("Editor Management"));

    app.settings_scope = SettingsScope::Global;
    numeric(&mut app, id, "19");
    assert_eq!(
        saved(&app, SettingsScope::Global).compact_tab_name_width,
        Some(19)
    );
    app.settings_scope = SettingsScope::Workspace;
    numeric(&mut app, id, "6");
    assert_eq!(app.compact_tab_name_width, 6);
    assert!(app.settings_items().iter().any(|(label, value, key)| {
        label == "Compact Tab Name Width" && value == "6" && key == id
    }));

    let mut restarted = App::test_new();
    restarted.settings_global = saved(&app, SettingsScope::Global);
    restarted.settings_workspace = saved(&app, SettingsScope::Workspace);
    restarted.apply_effective_settings();
    assert_eq!(restarted.compact_tab_name_width, 6);
    assert!(app.reset_setting_in_selected_scope(id));
    assert_eq!(app.compact_tab_name_width, 19);

    app.settings_scope = SettingsScope::Global;
    numeric(&mut app, id, "0");
    assert_eq!(app.compact_tab_name_width, 1);
    assert!(app.reset_setting_in_selected_scope(id));
    assert_eq!(app.compact_tab_name_width, default);
    restarted.settings_global = Settings::default();
    restarted.settings_workspace = Settings::default();
    restarted.apply_session_settings();
    assert_eq!(restarted.compact_tab_name_width, default);
}

#[test]
fn minimap_width_updates_the_effective_settings_layer_and_survives_reload() {
    for workspace_override in [false, true] {
        let (_dir, mut app) = fixture();
        app.patch_settings_scope(SettingsScope::Global, "minimapWidth", |s| {
            s.minimap_width = Some(12)
        })
        .unwrap();
        if workspace_override {
            app.patch_settings_scope(SettingsScope::Workspace, "minimapWidth", |s| {
                s.minimap_width = Some(15)
            })
            .unwrap();
        }
        let (scope, path) = if workspace_override {
            (
                SettingsScope::Workspace,
                app.settings_workspace_path.clone(),
            )
        } else {
            (SettingsScope::Global, app.settings_global_path.clone())
        };
        app.settings_scope = if workspace_override {
            SettingsScope::Global
        } else {
            SettingsScope::Workspace
        };
        let existing = format!(
            r#"{{"minimapWidth":{},"external.setting":123}}"#,
            app.minimap_width
        );
        std::fs::write(&path, existing).unwrap();
        let mut editor = crate::editor::Editor::test_with_text("pane");
        editor.word_wrap = !app.default_word_wrap;
        app.tabs.push(Tab::new_file(editor));
        app.save_minimap_width(23);
        assert_eq!(app.minimap_width, 23);
        assert_ne!(app.editor().unwrap().word_wrap, app.default_word_wrap);
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(persisted["minimapWidth"], 23);
        assert_eq!(persisted["external.setting"], 123);
        assert_eq!(persisted.as_object().unwrap().len(), 2);
        assert_eq!(saved(&app, scope).minimap_width, Some(23));
        if workspace_override {
            assert_eq!(saved(&app, SettingsScope::Global).minimap_width, Some(12));
        } else {
            assert!(!app.settings_workspace_path.exists());
        }
        let mut restarted = App::test_new();
        restarted.settings_global = saved(&app, SettingsScope::Global);
        restarted.settings_workspace = saved(&app, SettingsScope::Workspace);
        restarted.apply_effective_settings();
        assert_eq!(restarted.minimap_width, 23);
    }
}

fn numeric(app: &mut App, id: &str, value: &str) {
    app.begin_numeric_setting_edit(id, "0");
    app.settings_value_buffer = value.into();
    assert!(app.commit_numeric_setting_edit());
}

fn toggle_untracked_menu(app: &mut App, actions: bool) {
    if actions {
        app.open_source_control_action_menu(0, 1);
    } else {
        app.open_source_control_filter_menu(0, 1);
    }
    app.context_menu_selected = app
        .context_menu_items
        .iter()
        .position(|item| item.id == "git_show_untracked")
        .unwrap();
    crate::input_pickers::handle_context_menu_key(app, crossterm::event::KeyCode::Enter);
    assert!(app.context_menu_active, "the checkbox menu stays open");
    let item = app
        .context_menu_items
        .iter()
        .find(|item| item.id == "git_show_untracked")
        .unwrap();
    assert_eq!(item.label.starts_with('✓'), app.sc_visibility.untracked);
}

fn assert_untracked_preference(app: &mut App, show: bool) {
    assert_eq!(app.sc_visibility.untracked, show);
    assert_eq!(
        app.current_settings().source_control_show_untracked,
        Some(show)
    );
    app.source_control_files = [
        ("staged.rs", true, 'M'),
        ("tracked.rs", false, 'M'),
        ("new.rs", false, '?'),
    ]
    .into_iter()
    .map(|(path, staged, status)| crate::app::GitFileChange {
        directory: false,
        path: path.into(),
        staged,
        status,
        original_path: None,
    })
    .collect();
    assert_eq!(app.source_control_change_count(), if show { 3 } else { 2 });
    let visibility = app.explorer_git_badge_visibility();
    assert_eq!(
        visibility.color_status(crate::explorer::GitStatus::Untracked),
        if show {
            crate::explorer::GitStatus::Untracked
        } else {
            crate::explorer::GitStatus::Unmodified
        }
    );
    assert_eq!(
        visibility.color_status(crate::explorer::GitStatus::Modified),
        crate::explorer::GitStatus::Modified
    );
}

#[test]
fn editing_scoped_preferences_merges_disk_keys_and_external_map_entries() {
    let (_directory, mut app) = fixture();
    std::fs::create_dir_all(app.settings_global_path.parent().unwrap()).unwrap();
    std::fs::write(
        &app.settings_global_path,
        r#"{
        "external.setting": 123,
        "tabSize": 6,
        "statusBarItems": { "external-item": false }
    }"#,
    )
    .unwrap();
    app.set_status_bar_item_pinned("language", true);
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&app.settings_global_path).unwrap()).unwrap();
    assert_eq!(document["external.setting"], 123);
    assert_eq!(document["tabSize"], 6);
    assert_eq!(document["statusBarItems"]["external-item"], false);
    assert_eq!(document["statusBarItems"]["language"], true);
    assert_eq!(app.settings_global.tab_size, Some(6));
}

#[test]
fn scoped_settings_controls_preserve_an_open_settings_draft() {
    let (_directory, mut app) = fixture();
    crate::settings::ensure_file(&app.settings_global_path).unwrap();
    let mut editor = crate::editor::Editor::test_with_text("{\"tabSize\": 7}\n");
    editor.file_path = Some(app.settings_global_path.clone());
    editor.modified = true;
    app.tabs.push(Tab::new_file(editor));

    app.set_status_bar_item_pinned("language", true);
    assert_eq!(
        std::fs::read_to_string(&app.settings_global_path).unwrap(),
        "{}\n"
    );
    assert_eq!(app.tabs.last().unwrap().editor.rope, "{\"tabSize\": 7}\n");
}

#[cfg(unix)]
#[test]
fn settings_patch_detects_unsaved_edits_opened_via_a_link_target() {
    let (directory, mut app) = fixture();
    let target = directory.path().join("actual-settings.json");
    crate::settings::ensure_file(&target).unwrap();
    std::fs::create_dir_all(app.settings_global_path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &app.settings_global_path).unwrap();
    let mut editor = crate::editor::Editor::test_with_text("{\"tabSize\": 7}\n");
    editor.file_path = Some(target.clone());
    editor.modified = true;
    app.tabs.push(Tab::new_file(editor));

    let result = app.patch_settings_scope(SettingsScope::Global, "tabSize", |settings| {
        settings.tab_size = Some(4);
    });
    assert!(result.unwrap_err().contains("unsaved edits"));
    assert_eq!(std::fs::read_to_string(target).unwrap(), "{}\n");
}

#[test]
fn untracked_menu_preference_is_saved_immediately_in_both_directions_and_menus() {
    for actions in [false, true] {
        let (_dir, mut app) = fixture();
        // A previously visited Settings scope must not turn a User menu
        // preference into a workspace override.
        app.settings_scope = SettingsScope::Workspace;
        std::fs::create_dir_all(app.settings_global_path.parent().unwrap()).unwrap();
        std::fs::write(
            &app.settings_global_path,
            r#"{"external.setting":123,"tabSize":6}"#,
        )
        .unwrap();
        for show in [false, true] {
            toggle_untracked_menu(&mut app, actions);
            assert_untracked_preference(&mut app, show);
            // No quit, session write, or other Settings interaction is needed.
            let persisted: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&app.settings_global_path).unwrap())
                    .unwrap();
            assert_eq!(persisted["sourceControlShowUntracked"], show);
            assert_eq!(persisted["external.setting"], 123);
            assert_eq!(persisted["tabSize"], 6);
            assert_eq!(persisted.as_object().unwrap().len(), 3);
            assert!(!app.settings_workspace_path.exists());
        }
    }
}

#[test]
fn untracked_preference_survives_file_folder_and_stale_session_startup() {
    let (directory, mut app) = fixture();
    let path = directory.path().join("test.txt");
    std::fs::write(&path, "text\n").unwrap();
    let other = directory.path().join("other");
    std::fs::create_dir(&other).unwrap();
    for show in [false, true] {
        toggle_untracked_menu(&mut app, false);
        for (root, file, restore) in [
            (directory.path(), None, false),
            (directory.path(), Some(path.clone()), false),
            (other.as_path(), None, false),
            (directory.path(), None, true),
        ] {
            let mut session = app.build_session();
            session.sc_visibility.untracked = !show;
            let mut restarted = crate::startup::Prepared {
                target: crate::startup::Target {
                    root: root.into(),
                    file,
                    line: None,
                    column: None,
                },
                global: saved(&app, SettingsScope::Global),
                workspace: saved(&app, SettingsScope::Workspace),
                session: restore.then_some(session),
                completion_preferences: Default::default(),
                incomplete_session_recovery: None,
            }
            .into_app(Default::default());
            assert_untracked_preference(&mut restarted, show);
            restarted.apply_effective_settings();
            assert_untracked_preference(&mut restarted, show);
        }
    }
}

#[test]
fn untracked_preference_respects_scope_overrides_and_reset() {
    let (_directory, mut app) = fixture();
    app.toggle_setting("source_control_show_untracked");
    assert_eq!(
        saved(&app, SettingsScope::Global).source_control_show_untracked,
        Some(false)
    );
    assert_untracked_preference(&mut app, false);
    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting("source_control_show_untracked");
    assert_eq!(
        saved(&app, SettingsScope::Workspace).source_control_show_untracked,
        Some(true)
    );
    assert_untracked_preference(&mut app, true);
    toggle_untracked_menu(&mut app, true);
    assert_eq!(
        saved(&app, SettingsScope::Workspace).source_control_show_untracked,
        Some(false)
    );
    assert_eq!(
        saved(&app, SettingsScope::Global).source_control_show_untracked,
        Some(false)
    );
    assert_untracked_preference(&mut app, false);
    // Editing User settings must show that scope's value while a Workspace
    // override continues to determine the live filter.
    app.settings_scope = SettingsScope::Global;
    app.toggle_setting("source_control_show_untracked");
    assert_untracked_preference(&mut app, false);
    let items = app.settings_items();
    assert_eq!(
        items
            .iter()
            .find(|item| item.2 == "source_control_show_untracked")
            .unwrap()
            .1,
        "On"
    );
    assert_eq!(
        App::settings_category_for_id("source_control_show_untracked"),
        9
    );
    assert_eq!(
        App::setting_field_kind("source_control_show_untracked"),
        "checkbox"
    );
    app.settings_scope = SettingsScope::Workspace;
    assert!(app.reset_setting_in_selected_scope("source_control_show_untracked"));
    assert_eq!(
        saved(&app, SettingsScope::Workspace).source_control_show_untracked,
        None
    );
    assert_untracked_preference(&mut app, true);
    app.settings_scope = SettingsScope::Global;
    assert!(app.reset_setting_in_selected_scope("source_control_show_untracked"));
    assert_eq!(
        saved(&app, SettingsScope::Global).source_control_show_untracked,
        None
    );
    assert_untracked_preference(&mut app, true);
}

#[test]
fn failed_untracked_preference_write_preserves_live_filter_and_settings() {
    let (directory, mut app) = fixture();
    app.settings_global_path = directory.path().join("blocker/settings.json");
    std::fs::write(directory.path().join("blocker"), "unchanged").unwrap();
    toggle_untracked_menu(&mut app, true);
    assert_untracked_preference(&mut app, true);
    assert_eq!(app.settings_global.source_control_show_untracked, None);
    assert_eq!(
        std::fs::read_to_string(directory.path().join("blocker")).unwrap(),
        "unchanged"
    );
    assert!(!app.settings_workspace_path.exists());
}

#[test]
fn untracked_preference_in_remote_mode_is_saved_on_client_without_network_requests() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let (directory, mut app) = fixture();
    let traffic = Arc::new(AtomicUsize::new(0));
    let client =
        crate::remote::tests::connection(directory.path(), Arc::default(), traffic.clone());
    // Client::connect starts its writer asynchronously. Finish a round trip
    // before measuring so its initial handshake newline is excluded.
    assert!(matches!(
        client.call(crate::remote::Command::Ping).unwrap(),
        crate::remote::Reply::Done
    ));
    let remote = crate::remote::workspace::Workspace::new(client);
    app.explorer.root = remote.view_root.clone();
    app.remote_workspace = Some(remote.clone());
    let before = traffic.load(Ordering::Relaxed);
    toggle_untracked_menu(&mut app, true);
    assert_untracked_preference(&mut app, false);
    assert_eq!(
        saved(&app, SettingsScope::Global).source_control_show_untracked,
        Some(false)
    );
    let mut restarted = crate::startup::Prepared {
        target: crate::startup::Target {
            root: remote.view_root.clone(),
            file: None,
            line: None,
            column: None,
        },
        global: saved(&app, SettingsScope::Global),
        workspace: Settings::default(),
        session: None,
        completion_preferences: Default::default(),
        incomplete_session_recovery: None,
    }
    .into_app_with_remote(Default::default(), Some(remote));
    assert_untracked_preference(&mut restarted, false);
    assert_eq!(
        traffic.load(Ordering::Relaxed),
        before,
        "the preference is entirely local"
    );
    assert!(!app.settings_workspace_path.exists());
}

#[test]
fn palette_theme_survives_every_settings_control_and_reload() {
    let (_dir, mut app) = fixture();
    app.execute_palette_command(&crate::app_theme::theme_command_id("light"));
    assert_eq!(
        saved(&app, SettingsScope::Global).theme.as_deref(),
        Some("light")
    );
    app.open_settings_tab();
    app.toggle_setting("minimap");
    assert_eq!(app.theme_key, "light");
    numeric(&mut app, "scroll_speed", "7");
    assert_eq!(app.theme_key, "light");
    app.apply_settings_dropdown_value("cursor_style", "Block");
    assert_eq!(app.theme_key, "light");
    assert!(app.reset_setting_in_selected_scope("minimap"));
    assert_eq!(app.theme_key, "light");

    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.theme.as_deref(), Some("light"));
    assert_eq!(global.scroll_speed, Some(7));
    assert_eq!(global.cursor_style.as_deref(), Some("block"));
    assert_eq!(global.show_minimap, None);
    assert_eq!(global.tab_size, None);
    assert_eq!(global.animation_scope_bubble_duration_ms, None);
    assert!(!app.settings_workspace_path.exists());

    let mut restarted = App::new(app.explorer.root.clone());
    restarted.settings_global = global;
    restarted.settings_workspace = saved(&app, SettingsScope::Workspace);
    restarted.apply_effective_settings();
    assert_eq!(restarted.theme_key, "light");
    assert_eq!(restarted.scroll_speed, 7);
    assert_eq!(restarted.cursor_style, crate::app::CursorStyle::Block);
}

#[test]
fn settings_already_open_reads_later_ui_changes() {
    let (_dir, mut app) = fixture();
    app.open_settings_tab();
    app.execute_palette_command("toggle_minimap");
    let minimap = app.show_minimap;
    app.execute_palette_command(&crate::app_theme::theme_command_id("light"));
    app.toggle_setting("line_numbers");
    assert_eq!(app.theme_key, "light");
    assert_eq!(app.show_minimap, minimap);
    assert_eq!(
        saved(&app, SettingsScope::Global).show_minimap,
        Some(minimap)
    );
}

#[test]
fn preference_commands_save_both_toggle_directions_without_unrelated_overrides() {
    for (command, setting) in [
        ("toggle_minimap", "minimap"),
        ("toggle_error_lens", "error_lens"),
        ("toggle_whitespace", "whitespace"),
        ("toggle_cursor_blinking", "cursor_blinking"),
        ("toggle_indent_rainbow", "indent_rainbow"),
        ("toggle_sidebar_position", "sidebar_pos"),
        ("toggle_activity_bar_position", "activity_bar_position"),
        ("toggle_sidebar_auto_hide", "sidebar_auto_hide"),
        ("toggle_inlay_hints", "inlay_hints"),
    ] {
        let (_dir, mut app) = fixture();
        app.tabs.push(Tab::new_file(app.new_editor()));
        let key = App::setting_json_key(setting).unwrap();
        for _ in 0..2 {
            let before = serde_json::to_value(app.current_settings()).unwrap();
            app.execute_palette_command(command);
            let after = serde_json::to_value(app.current_settings()).unwrap();
            assert_ne!(before[key], after[key], "{command}");
            let persisted = serde_json::to_value(saved(&app, SettingsScope::Global)).unwrap();
            assert_eq!(persisted[key], after[key], "{command}");
            app.toggle_setting("line_numbers");
            let reapplied = serde_json::to_value(app.current_settings()).unwrap();
            assert_eq!(reapplied[key], after[key], "{command}");
        }
        assert_eq!(saved(&app, SettingsScope::Global).tab_size, None);
        assert!(!app.settings_workspace_path.exists());
    }
}

#[test]
fn editor_word_wrap_follows_the_file_type_across_tabs_groups_and_restarts() {
    fn open(app: &mut App, path: &std::path::Path) {
        app.open_file(path);
        app.wait_for_background(std::time::Duration::from_secs(5), |app| {
            app.editor().is_some_and(|editor| !editor.bg_loading)
        });
        assert!(!app.editor().unwrap().load_failed);
    }

    let (dir, mut app) = fixture();
    let files = ["one.md", "two.MD", "three.md", "source.rs"].map(|name| dir.path().join(name));
    for path in &files {
        std::fs::write(path, "example").unwrap();
    }
    open(&mut app, &files[0]);
    app.execute_palette_command("split_editor");
    open(&mut app, &files[3]);
    open(&mut app, &files[1]);
    app.execute_palette_command("toggle_word_wrap");
    assert!(app.editor().unwrap().word_wrap);
    assert!(app.groups[0].tabs[0].editor.word_wrap);
    assert!(
        !app.tabs
            .iter()
            .find(|t| t.editor.file_path.as_ref() == Some(&files[3]))
            .unwrap()
            .editor
            .word_wrap
    );
    assert!(!app.default_word_wrap);
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.word_wrap, None);
    assert!(global.word_wrap_by_file_type.as_ref().unwrap()["*.md"]);

    // Check both the loading placeholder and the editor after the worker finishes.
    app.open_file(&files[2]);
    assert!(app.editor().unwrap().word_wrap);
    open(&mut app, &files[2]);
    assert!(app.editor().unwrap().word_wrap);
    let mut restarted = App::new(dir.path().to_owned());
    restarted.settings_global = global;
    restarted.apply_effective_settings();
    open(&mut restarted, &files[1]);
    assert!(restarted.editor().unwrap().word_wrap);
    open(&mut restarted, &files[3]);
    assert!(!restarted.editor().unwrap().word_wrap);

    app.toggle_setting("word_wrap");
    assert!(app.default_word_wrap);
    app.execute_palette_command("toggle_word_wrap");
    assert!(!app.editor().unwrap().word_wrap);
    assert!(!app.groups[0].tabs[0].editor.word_wrap);
    open(&mut app, &files[3]);
    assert!(app.editor().unwrap().word_wrap);
    assert!(
        !saved(&app, SettingsScope::Global)
            .word_wrap_by_file_type
            .unwrap()["*.md"]
    );
}

#[test]
fn untitled_word_wrap_stays_with_its_document_until_save_as() {
    let (dir, mut app) = fixture();
    app.new_file();
    app.editor_mut().unwrap().suggested_file_name = Some("draft.txt".into());
    app.execute_palette_command("split_editor");
    app.execute_palette_command("toggle_word_wrap");
    assert!(app.groups[0].tabs[0].editor.word_wrap);
    assert!(!app.settings_global_path.exists());
    app.new_file();
    assert!(!app.editor().unwrap().word_wrap);
    app.toggle_setting("line_numbers");
    assert!(app.tabs[0].editor.word_wrap);

    let session = app.build_session();
    let data = serde_json::to_string(&session).unwrap();
    let mut restarted = App::new(dir.path().to_owned());
    restarted.restore_session(&serde_json::from_str(&data).unwrap());
    restarted.wait_for_background(std::time::Duration::from_secs(5), |app| {
        app.tabs.iter().all(|t| !t.editor.bg_loading)
    });
    assert!(restarted.tabs[0].editor.word_wrap);
    assert!(!restarted.editor().unwrap().word_wrap);

    app.active_tab = 0;
    let path = dir.path().join("draft.txt");
    app.save_as_active = true;
    app.save_as_query = path.display().to_string();
    app.execute_save_as();
    app.wait_for_background(std::time::Duration::from_secs(5), |app| {
        app.pending_save_as.is_empty()
    });
    assert_eq!(
        app.tabs[0].editor.file_path.as_deref(),
        Some(path.as_path())
    );
    assert!(!app.tabs[0].editor.word_wrap);
    assert!(!app.groups[0].tabs[0].editor.word_wrap);
    assert!(app.word_wrap_by_file_type.is_empty());
    assert_eq!(app.tabs[0].editor.untitled_word_wrap, None);
}

#[test]
fn editor_word_wrap_uses_exact_extensionless_names_and_respects_workspace_overrides() {
    let (dir, mut app) = fixture();
    std::fs::create_dir_all(app.settings_workspace_path.parent().unwrap()).unwrap();
    std::fs::write(
        &app.settings_workspace_path,
        r#"{"wordWrapByFileType":{"Makefile":true},"custom":123}"#,
    )
    .unwrap();
    app.settings_workspace = saved(&app, SettingsScope::Workspace);
    app.apply_effective_settings();
    for name in ["Makefile", "Dockerfile"] {
        let path = dir.path().join(name);
        std::fs::write(&path, "text").unwrap();
        app.open_file(&path);
        app.wait_for_background(std::time::Duration::from_secs(5), |app| {
            !app.editor().unwrap().bg_loading
        });
        assert_eq!(app.editor().unwrap().word_wrap, name == "Makefile");
    }
    app.open_file(&dir.path().join("Makefile"));
    app.execute_palette_command("toggle_word_wrap");
    assert!(!app.editor().unwrap().word_wrap);
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&app.settings_workspace_path).unwrap()).unwrap();
    assert_eq!(stored["wordWrapByFileType"]["Makefile"], false);
    assert_eq!(stored["custom"], 123);
    assert!(!app.settings_global_path.exists());
}

#[test]
fn activity_bar_position_is_saved_reloaded_and_inherited_by_scope() {
    use crate::settings::ActivityBarPosition::{Left, Top};
    let (directory, mut app) = fixture();
    let id = "activity_bar_position";
    assert_eq!(app.activity_bar_position, Top);
    assert_eq!(App::setting_field_kind(id), "dropdown");
    assert_eq!(App::settings_section_for_id(id), Some("Layout"));
    assert_eq!(app.setting_dropdown_options(id).unwrap(), ["Top", "Left"]);
    assert!(
        app.menu_entries(3)
            .iter()
            .any(|entry| entry.label == "Move Activity Bar to Left"
                && entry.command == "toggle_activity_bar_position")
    );

    app.apply_settings_dropdown_value(id, "Left");
    assert_eq!(app.activity_bar_position, Left);
    assert_eq!(
        saved(&app, SettingsScope::Global)
            .activity_bar_position
            .as_deref(),
        Some("left")
    );

    app.settings_scope = SettingsScope::Workspace;
    app.apply_settings_dropdown_value(id, "Top");
    assert_eq!(app.activity_bar_position, Top);
    assert_eq!(
        saved(&app, SettingsScope::Workspace)
            .activity_bar_position
            .as_deref(),
        Some("top")
    );

    let mut reopened = App::new(directory.path().to_path_buf());
    reopened.settings_global_path = app.settings_global_path.clone();
    reopened.settings_workspace_path = app.settings_workspace_path.clone();
    reopened.settings_global = saved(&app, SettingsScope::Global);
    reopened.settings_workspace = saved(&app, SettingsScope::Workspace);
    reopened.settings_persistence_enabled = true;
    reopened.apply_effective_settings();
    assert_eq!(reopened.activity_bar_position, Top);
    reopened.settings_scope = SettingsScope::Workspace;
    assert!(reopened.reset_setting_in_selected_scope(id));
    assert_eq!(reopened.activity_bar_position, Left);
    reopened.settings_scope = SettingsScope::Global;
    assert!(reopened.reset_setting_in_selected_scope(id));
    assert_eq!(reopened.activity_bar_position, Top);
}

#[test]
fn sidebar_auto_hide_persists_scopes_without_saving_hover_visibility() {
    let (directory, mut app) = fixture();
    app.tabs.push(Tab::new_file(app.new_editor()));
    app.active_pane = crate::app::ActivePane::Editor;
    app.toggle_setting("sidebar_auto_hide");
    assert!(app.sidebar_auto_hide.enabled);
    assert_eq!(
        saved(&app, SettingsScope::Global).sidebar_auto_hide,
        Some(true)
    );
    assert_eq!(saved(&app, SettingsScope::Global).show_explorer, None);
    let persisted = std::fs::read(&app.settings_global_path).unwrap();

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 35)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.explorer_area.is_none());
    let edge = app.sidebar_auto_hide.edge.unwrap();
    let moved = |column, row| crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    crate::mouse::handle_mouse(&mut app, moved(edge.x, edge.y + 2));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.sidebar_is_visible());
    let code = app.code_area.unwrap();
    crate::mouse::handle_mouse(&mut app, moved(code.right() - 2, code.y + 2));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert!(app.explorer_area.is_none());
    assert_eq!(app.current_settings().show_explorer, Some(true));
    assert!(app.build_session().show_explorer);
    app.flush_live_settings();
    assert_eq!(std::fs::read(&app.settings_global_path).unwrap(), persisted);

    let mut restarted = App::new(directory.path().to_owned());
    restarted.active_pane = crate::app::ActivePane::Editor;
    restarted.settings_global = saved(&app, SettingsScope::Global);
    restarted.apply_effective_settings();
    assert!(restarted.sidebar_auto_hide.enabled);
    assert!(restarted.show_explorer);
    assert!(
        !restarted.sidebar_is_visible(),
        "hover state is not restored after restarting"
    );

    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting("sidebar_auto_hide");
    assert_eq!(
        saved(&app, SettingsScope::Workspace).sidebar_auto_hide,
        Some(false)
    );
    assert!(!app.sidebar_auto_hide.enabled);
    assert!(app.reset_setting_in_selected_scope("sidebar_auto_hide"));
    assert!(
        app.sidebar_auto_hide.enabled,
        "reset inherits the user preference"
    );
    app.settings_scope = SettingsScope::Global;
    assert!(app.reset_setting_in_selected_scope("sidebar_auto_hide"));
    assert!(!app.sidebar_auto_hide.enabled, "default remains off");
}

#[test]
fn sidebar_auto_hide_animation_and_duration_persist_independently_by_scope() {
    let (directory, mut app) = fixture();
    let toggle = "sidebar_auto_hide_animation";
    let duration = "sidebar_auto_hide_animation_duration_ms";
    assert_eq!(App::setting_field_kind(toggle), "checkbox");
    assert_eq!(App::setting_field_kind(duration), "number");
    assert_eq!(App::settings_section_for_id(toggle), Some("Layout"));
    assert_eq!(App::settings_section_for_id(duration), Some("Layout"));

    app.flush_live_settings();
    assert_eq!(
        saved(&app, SettingsScope::Global).sidebar_auto_hide_animation,
        None
    );
    assert_eq!(
        saved(&app, SettingsScope::Global).sidebar_auto_hide_animation_duration_ms,
        None
    );
    app.toggle_setting(toggle);
    assert!(!app.sidebar_auto_hide.animation_enabled);
    assert_eq!(
        saved(&app, SettingsScope::Global).sidebar_auto_hide_animation,
        Some(false)
    );

    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting(toggle);
    app.begin_numeric_setting_edit(duration, "420");
    assert!(app.commit_numeric_setting_edit());
    let mut restarted = App::new(directory.path().to_owned());
    restarted.settings_global = saved(&app, SettingsScope::Global);
    restarted.settings_workspace = saved(&app, SettingsScope::Workspace);
    restarted.apply_effective_settings();
    assert!(restarted.sidebar_auto_hide.animation_enabled);
    assert_eq!(restarted.sidebar_auto_hide.animation_duration_ms, 420);
    assert!(!restarted.sidebar_auto_hide.enabled);

    app.begin_numeric_setting_edit(duration, "99999");
    assert!(app.commit_numeric_setting_edit());
    assert_eq!(app.sidebar_auto_hide.animation_duration_ms, 5000);
    assert!(app.reset_setting_in_selected_scope(duration));
    assert_eq!(app.sidebar_auto_hide.animation_duration_ms, 180);
    assert!(app.reset_setting_in_selected_scope(toggle));
    assert!(!app.sidebar_auto_hide.animation_enabled);
    assert!(!app.sidebar_auto_hide.enabled);
}

#[test]
fn ui_commands_update_existing_workspace_overrides_and_otherwise_user_settings() {
    let (_dir, mut app) = fixture();
    app.settings_global.theme = Some("dark".into());
    app.settings_global.show_minimap = Some(false);
    app.settings_workspace.theme = Some("light".into());
    app.settings_workspace.tab_size = Some(8);
    app.apply_effective_settings();

    app.settings_scope = SettingsScope::Global;
    app.execute_palette_command(&crate::app_theme::theme_command_id("dark"));
    assert_eq!(
        saved(&app, SettingsScope::Workspace).theme.as_deref(),
        Some("dark")
    );
    assert!(!app.settings_global_path.exists());

    // The last visited Settings scope is not the destination for UI commands.
    app.settings_scope = SettingsScope::Workspace;
    app.execute_palette_command("toggle_minimap");
    assert_eq!(saved(&app, SettingsScope::Global).show_minimap, Some(true));
    assert_eq!(saved(&app, SettingsScope::Global).tab_size, None);
    assert_eq!(app.settings_workspace.show_minimap, None);
    assert_eq!(app.settings_workspace.tab_size, Some(8));
    app.toggle_setting("line_numbers");
    assert_eq!(app.theme_key, "dark");
    assert!(app.show_minimap);
    assert_eq!(app.default_tab_size, 8);
    assert_eq!(app.settings_global.show_line_numbers, None);
    assert!(app.settings_workspace.show_line_numbers.is_some());
}

#[test]
fn settings_commands_use_the_explicit_scope_without_saving_temporary_values() {
    for setting in [
        "inlay_hints",
        "code_lens",
        "semantic_highlighting",
        "format_on_type",
        "screencast_mode",
        "zen",
    ] {
        let (_dir, mut app) = fixture();
        app.settings_scope = SettingsScope::Workspace;
        app.toggle_setting(setting);
        let key = App::setting_json_key(setting).unwrap();
        let workspace = serde_json::to_value(saved(&app, SettingsScope::Workspace)).unwrap();
        assert!(!workspace[key].is_null(), "{setting}");
        assert!(!app.settings_global_path.exists(), "{setting}");
        assert_eq!(app.settings_workspace.show_explorer, None);
        assert_eq!(app.settings_workspace.show_minimap, None);
        assert!(app.reset_setting_in_selected_scope(setting));
        assert!(!app.settings_global_path.exists(), "{setting}");
    }
}

#[test]
fn canceled_theme_previews_do_not_get_saved_by_other_ui_changes() {
    for settings_dropdown in [false, true] {
        let (_dir, mut app) = fixture();
        let light_name = app
            .loaded_themes
            .iter()
            .find(|theme| theme.config_key == "light")
            .unwrap()
            .name
            .clone();
        if settings_dropdown {
            app.open_settings_dropdown("theme", "Dark+");
            app.preview_settings_dropdown_value("theme", &light_name);
        } else {
            app.open_palette();
            let theme_id = crate::app_theme::theme_command_id("light");
            let index = app
                .palette
                .commands
                .iter()
                .position(|command| command.id == theme_id)
                .unwrap();
            app.palette.filtered = vec![index];
            app.palette.selected = 0;
            app.preview_palette_theme();
        }
        assert_eq!(app.theme_key, "light");
        app.execute_palette_command("toggle_minimap");
        assert_eq!(app.theme_key, "light");
        assert_eq!(saved(&app, SettingsScope::Global).theme, None);
        assert_eq!(app.current_settings().theme.as_deref(), Some("dark"));
        if settings_dropdown {
            app.close_settings_dropdown();
        } else {
            app.close_palette();
        }
        app.toggle_setting("line_numbers");
        assert_eq!(app.theme_key, "dark");
        assert_eq!(saved(&app, SettingsScope::Global).theme, None);
    }
}

#[test]
fn confirmed_settings_theme_preview_only_writes_the_selected_scope() {
    let (_dir, mut app) = fixture();
    let light_name = app
        .loaded_themes
        .iter()
        .find(|theme| theme.config_key == "light")
        .unwrap()
        .name
        .clone();
    app.settings_scope = SettingsScope::Workspace;
    app.open_settings_dropdown("theme", "Dark+");
    app.preview_settings_dropdown_value("theme", &light_name);
    app.apply_settings_dropdown_value("theme", &light_name);
    app.close_settings_dropdown();
    assert_eq!(
        saved(&app, SettingsScope::Workspace).theme.as_deref(),
        Some("light")
    );
    assert!(!app.settings_global_path.exists());
    app.toggle_setting("minimap");
    assert_eq!(app.theme_key, "light");
}

#[test]
fn search_buttons_persist_and_survive_unrelated_settings_edits() {
    let (_dir, mut app) = fixture();
    for scope in [SearchScope::File, SearchScope::Workspace] {
        for control in [
            SearchControl::MatchCase,
            SearchControl::WholeWord,
            SearchControl::Regex,
            SearchControl::PreserveCase,
        ] {
            crate::ui_search_controls::activate(&mut app, scope, control);
        }
        let expected_file = (true, true, true, true);
        let expected_workspace = if scope == SearchScope::File {
            (false, false, false, false)
        } else {
            (true, true, true, true)
        };
        let global = saved(&app, SettingsScope::Global);
        assert_eq!(
            (
                global.search_case_sensitive.unwrap_or(false),
                global.search_whole_word.unwrap_or(false),
                global.search_regex.unwrap_or(false),
                global.search_preserve_case.unwrap_or(false)
            ),
            expected_file
        );
        assert_eq!(
            (
                global.global_search_case_sensitive.unwrap_or(false),
                global.global_search_whole_word.unwrap_or(false),
                global.global_search_regex.unwrap_or(false),
                global.global_search_preserve_case.unwrap_or(false)
            ),
            expected_workspace
        );
        app.toggle_setting("minimap");
        assert_eq!(
            (
                app.search_case_sensitive,
                app.search_whole_word,
                app.search_regex,
                app.search_preserve_case
            ),
            expected_file
        );
        assert_eq!(
            (
                app.global_search_case_sensitive,
                app.global_search_whole_word,
                app.global_search_regex,
                app.global_search_preserve_case
            ),
            expected_workspace
        );
    }
}

#[test]
fn independent_search_preferences_reload_and_follow_settings_scopes() {
    let (_dir, mut app) = fixture();
    app.settings_scope = SettingsScope::Global;
    app.toggle_setting("search_case_sensitive");
    app.toggle_setting("search_preserve_case");
    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting("global_search_whole_word");
    app.toggle_setting("global_search_regex");
    let global = saved(&app, SettingsScope::Global);
    let workspace = saved(&app, SettingsScope::Workspace);
    assert_eq!(global.search_case_sensitive, Some(true));
    assert_eq!(workspace.search_case_sensitive, None);
    assert_eq!(global.global_search_whole_word, None);
    assert_eq!(workspace.global_search_whole_word, Some(true));
    let mut restored = App::test_new();
    restored.apply_settings(&global.merge(&workspace));
    assert!(restored.search_case_sensitive && restored.search_preserve_case);
    assert!(!restored.search_whole_word && !restored.search_regex);
    assert!(!restored.global_search_case_sensitive && !restored.global_search_preserve_case);
    assert!(restored.global_search_whole_word && restored.global_search_regex);
}

#[test]
fn pending_layout_changes_survive_opening_editing_and_resetting_settings() {
    let (_dir, mut app) = fixture();
    app.explorer_width = 47;
    app.open_settings_tab();
    assert_eq!(saved(&app, SettingsScope::Global).explorer_width, Some(47));
    app.show_open_editors = true;
    app.toggle_setting("minimap");
    assert!(app.show_open_editors);
    assert_eq!(
        saved(&app, SettingsScope::Global).show_open_editors,
        Some(true)
    );
    app.panel_height = 21;
    assert!(app.reset_setting_in_selected_scope("minimap"));
    assert_eq!(app.panel_height, 21);
    assert_eq!(saved(&app, SettingsScope::Global).panel_height, Some(21));
}

#[test]
fn unrelated_settings_preserve_document_choices_but_explicit_defaults_propagate() {
    let (_dir, mut app) = fixture();
    app.tabs.push(Tab::new_file(app.new_editor()));
    app.execute_palette_command("indent_2");
    app.execute_palette_command("toggle_read_only");
    app.tabs[0].editor.word_wrap = true;
    app.tabs[0].editor.whitespace_mode = WhitespaceMode::All;
    app.settings_workspace.tab_size = Some(8);
    app.apply_effective_settings();
    app.tabs[0].editor.tab_size = 2;
    // Editing User settings must not temporarily propagate User indentation
    // over this document while an unrelated workspace override is active.
    app.open_settings_tab();
    app.toggle_setting("minimap");
    numeric(&mut app, "scroll_speed", "6");
    app.apply_settings_dropdown_value("cursor_style", "Block");
    assert_eq!(app.tabs[0].editor.tab_size, 2);
    assert!(app.tabs[0].editor.read_only);
    assert!(app.tabs[0].editor.word_wrap);
    assert_eq!(app.tabs[0].editor.whitespace_mode, WhitespaceMode::All);
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.tab_size, None);
    assert_eq!(global.read_only, None);
    assert_eq!(global.word_wrap, None);
    assert_eq!(global.whitespace_mode, None);

    app.settings_scope = SettingsScope::Workspace;
    numeric(&mut app, "tab_size", "6");
    assert_eq!(app.tabs[0].editor.tab_size, 6);
    assert_eq!(app.new_editor().tab_size, 6);
    app.apply_settings_dropdown_value("whitespace", "Boundary");
    assert_eq!(app.tabs[0].editor.whitespace_mode, WhitespaceMode::Boundary);
}

#[test]
fn opening_settings_without_changes_does_not_create_override_files() {
    let (_dir, mut app) = fixture();
    app.open_settings_tab();
    app.open_settings_tab();
    app.flush_live_settings();
    assert!(!app.settings_global_path.exists());
    assert!(!app.settings_workspace_path.exists());
}

#[test]
fn keybinding_capture_preserves_ui_changes_and_workspace_defaults() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (_dir, mut app) = fixture();
    app.settings_workspace.tab_size = Some(8);
    app.settings_workspace.theme = Some("light".into());
    app.apply_effective_settings();
    app.tabs.push(Tab::new_file(app.new_editor()));
    app.tabs[0].editor.tab_size = 2;
    app.open_settings_tab();
    app.execute_palette_command("toggle_minimap");
    let minimap = app.show_minimap;

    // The Settings editor captures keys in the selected User scope while the
    // workspace theme, indentation and other live preferences remain visible.
    app.settings_editor_search = "Save File".into();
    let items = app.settings_items();
    let (index, (_, _, id)) = items
        .iter()
        .enumerate()
        .find(|(_, (_, _, id))| id.starts_with("kb_"))
        .unwrap();
    let id = id.clone();
    app.settings_selected = index;
    app.toggle_setting(&id);
    assert!(app.settings_kb_editing);
    assert_eq!(app.theme_key, "light");
    assert_eq!(app.tabs[0].editor.tab_size, 2);
    crate::input_keyboard::handle_keyboard_event(
        &mut app,
        KeyEvent::new(KeyCode::F(12), KeyModifiers::CONTROL | KeyModifiers::ALT),
    );
    assert!(
        app.settings_kb_editing,
        "recording previews the binding until Save"
    );
    crate::input_keyboard::handle_keyboard_event(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    assert!(!app.settings_kb_editing);
    assert_eq!(app.theme_key, "light");
    assert_eq!(app.show_minimap, minimap);
    assert_eq!(app.tabs[0].editor.tab_size, 2);
    let global = saved(&app, SettingsScope::Global);
    assert!(global.keybindings.is_some());
    assert_eq!(global.tab_size, None);
    assert_eq!(global.theme, None);
    assert_eq!(app.settings_workspace.keybindings, None);
}

#[test]
fn cursor_smear_when_typing_saves_in_its_own_scope_and_resets_to_inherited() {
    use crate::animation_config::AnimationEffect;

    let (_dir, mut app) = fixture();
    let id = "animation_cursor_smear_when_typing";
    app.settings_global.animation_cursor_smear = Some(true);
    app.apply_effective_settings();
    assert!(!app.animation_settings.cursor_smear_when_typing);

    app.toggle_setting(id);
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.animation_cursor_smear_when_typing, Some(true));
    assert_eq!(global.animation_cursor_smear, Some(true));

    app.settings_scope = SettingsScope::Workspace;
    app.toggle_setting(id);
    assert!(!app.animation_settings.cursor_smear_when_typing);
    let workspace = saved(&app, SettingsScope::Workspace);
    assert_eq!(workspace.animation_cursor_smear_when_typing, Some(false));
    assert_eq!(workspace.animation_cursor_smear, None);
    assert!(app.animation_settings.enabled(AnimationEffect::CursorSmear));

    assert!(app.reset_setting_in_selected_scope(id));
    assert!(app.animation_settings.cursor_smear_when_typing);
    assert_eq!(app.setting_source_label(id), "Inherited · Global");
    assert_eq!(
        saved(&app, SettingsScope::Workspace).animation_cursor_smear_when_typing,
        None
    );
}

#[test]
fn unrelated_settings_keep_color_customizations_and_animation_inheritance() {
    let (_dir, mut app) = fixture();
    app.settings_global
        .workbench_color_customizations
        .insert("editor.background".into(), "#123456".into());
    app.settings_global.animation_duration_ms = Some(430);
    app.settings_workspace.animation_scope_bubble_duration_ms = Some(730);
    app.apply_effective_settings();
    app.execute_palette_command("toggle_minimap");
    numeric(&mut app, "scroll_speed", "8");
    assert_eq!(
        app.colors.bg_editor,
        ratatui::style::Color::Rgb(0x12, 0x34, 0x56)
    );
    let global = saved(&app, SettingsScope::Global);
    assert_eq!(global.animation_duration_ms, Some(430));
    assert_eq!(global.animation_scope_bubble_duration_ms, None);
    assert_eq!(global.animation_cursor_smear_duration_ms, None);
    assert_eq!(
        app.settings_workspace.animation_scope_bubble_duration_ms,
        Some(730)
    );
}
