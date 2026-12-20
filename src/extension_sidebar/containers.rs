//! One activity bar button, title and saved state per extension. The active
//! container's state lives in `App::custom_sidebar`. The others are parked
//! here, so returning to one finds its view, filter, pin and scroll position.
use super::*;
use crate::app::ContextMenuItem;
use crate::ui_chrome::{ActivityButton, CUSTOM_ACTIVITY_INDEX};

pub(crate) const TOGGLE_ID: &str = "activity_bar_toggle_extension";
pub(crate) const COMMAND_PREFIX: &str = "extension_views:";
const GENERIC_ICON: &str = "◈";
const ICON_CELLS: usize = 3;

struct Container {
    owner: String,
    title: String,
    icon: String,
    state: State,
}

#[derive(Default)]
pub(crate) struct Containers {
    list: Vec<Container>,
    active: usize,
    /// The user asked for extension views before discovery had run.
    pub(crate) requested: bool,
    /// The owner a restored session was showing, until discovery finds it.
    restore: Option<String>,
}

impl State {
    /// Only the visible container collects replies, so an unanswered request
    /// has to be sent again when the user comes back.
    fn park(&mut self) {
        self.keyboard_at = None;
        if self.requests != [None; 2] || self.trail.pending {
            self.invalidate();
        }
    }
}

/// `RTL Navigator` becomes `RTL`, and `C/C++ Navigator` becomes `C++`.
fn short_name(name: &str) -> String {
    let words: Vec<String> = name
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '+' | '#'))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    words
        .iter()
        .find(|word| word.width() > 1)
        .or(words.first())
        .map(|word| crate::ui_pickers::truncate_to_width(word, ICON_CELLS))
        .unwrap_or_else(|| GENERIC_ICON.into())
}

fn unique_icon(name: &str, others: &[Container]) -> String {
    let base = short_name(name);
    let free = |icon: &String| others.iter().all(|other| other.icon != *icon);
    if free(&base) {
        return base;
    }
    (2..100)
        .map(|n| {
            let n = n.to_string();
            let start = crate::ui_pickers::truncate_to_width(&base, ICON_CELLS - n.len());
            format!("{start}{n}")
        })
        .find(free)
        .unwrap_or(base)
}

impl App {
    // A window with no folder discovers extensions lazily. Let the activity
    // button initiate discovery without eagerly starting any providers.
    pub(crate) fn offer_custom_views(&self) -> bool {
        self.has_custom_views()
            || (!self.has_open_folder()
                && (self.extension_scan_generation == 0 || self.bg_extension_scan_running))
    }

    pub(crate) fn has_custom_views(&self) -> bool {
        !self.sidebar_containers.list.is_empty()
    }

    pub(crate) fn refresh_custom_views(&mut self) {
        let mut list: Vec<Container> = Vec::new();
        for record in &self.extension_manager.records {
            let manifest = &record.manifest;
            if record.state != crate::extensions::ExtensionState::Loaded
                || record.user_unloaded
                || !manifest.enabled
                || manifest.sidebar_views.is_empty()
            {
                continue;
            }
            let declared = |text: &str, fallback: &dyn Fn() -> String| match text.trim() {
                "" => fallback(),
                text => text.to_owned(),
            };
            let title = declared(&manifest.sidebar.title, &|| manifest.name.clone());
            let icon = declared(&manifest.sidebar.icon, &|| {
                unique_icon(&manifest.name, &list)
            });
            let server = manifest.language_server.as_ref();
            let scope = server.and_then(|server| server.source_scope.as_ref());
            let views: Vec<_> = manifest
                .sidebar_views
                .iter()
                .map(|view| View {
                    owner: manifest.id.clone(),
                    id: view.id.clone(),
                    title: view.title.clone(),
                    provider: title.clone(),
                    group: view.group.trim().to_owned(),
                    description: view.description.trim().to_owned(),
                    source_first: view.source_first,
                    source_browser: view.source_browser && scope.is_some(),
                    file_lists: scope.is_some_and(|scope| !scope.file_list_patterns.is_empty()),
                    share_trail: view.share_trail,
                    inspect: view.inspect,
                    language: server.map(|server| server.language.clone()),
                })
                .collect();
            list.push(Container {
                owner: manifest.id.clone(),
                title,
                icon,
                state: State {
                    groups: controls::groups(&views),
                    views,
                    ..Default::default()
                },
            });
        }

        let waiting = self.has_open_folder()
            && (self.extension_scan_generation == 0 || self.bg_extension_scan_running);
        let bar = &mut self.sidebar_containers;
        if let Some(container) = bar.list.get_mut(bar.active) {
            container.state = std::mem::take(&mut self.custom_sidebar);
        }
        // Installing or updating one extension must not disturb the others.
        for container in &mut list {
            if let Some(old) = bar.list.iter_mut().find(|old| {
                old.owner == container.owner && old.state.views == container.state.views
            }) {
                container.state = std::mem::take(&mut old.state);
            }
        }
        let restore = bar.restore.take();
        let shown = restore
            .clone()
            .or_else(|| bar.list.get(bar.active).map(|old| old.owner.clone()));
        let reordered = !bar
            .list
            .iter()
            .map(|old| (&old.owner, &old.title))
            .eq(list.iter().map(|new| (&new.owner, &new.title)));
        bar.list = list;
        let found = shown
            .as_ref()
            .and_then(|owner| bar.list.iter().position(|c| c.owner == *owner));
        if found.is_none() && waiting {
            bar.restore = restore;
        }
        bar.active = found.unwrap_or(0);
        // Close the panel of a removed extension instead of showing another one.
        let lost =
            found.is_none() && bar.restore.is_none() && (shown.is_some() || bar.list.is_empty());
        if let Some(container) = bar.list.get_mut(bar.active) {
            self.custom_sidebar = std::mem::take(&mut container.state);
        }
        if self.sidebar_view == SidebarView::Custom {
            if lost {
                self.sidebar_view = SidebarView::Explorer;
            }
            self.sync_activity_bar_selection();
        }
        // Menu entries refer to buttons by position.
        if reordered
            && (self.activity_overflow_menu_open()
                || self
                    .context_menu_items
                    .first()
                    .is_some_and(|item| item.id == TOGGLE_ID))
        {
            self.context_menu_active = false;
        }
    }

    fn show_extension_container(&mut self, index: usize) {
        let bar = &mut self.sidebar_containers;
        if index != bar.active && index < bar.list.len() {
            let next = std::mem::take(&mut bar.list[index].state);
            let mut previous = std::mem::replace(&mut self.custom_sidebar, next);
            previous.park();
            bar.list[bar.active].state = previous;
            bar.active = index;
        }
        bar.restore = None;
        if self.sidebar_view == SidebarView::Custom {
            self.sync_activity_bar_selection();
        }
    }

    /// Make an extension's container the active one without opening the sidebar.
    pub(super) fn select_extension_container(&mut self, owner: &str) -> bool {
        let index = self
            .sidebar_containers
            .list
            .iter()
            .position(|container| container.owner == owner);
        if let Some(index) = index {
            self.show_extension_container(index);
        }
        index.is_some()
    }

    pub(crate) fn open_extension_sidebar(&mut self, index: usize) {
        self.show_extension_container(index);
        self.open_custom_views();
    }

    pub(crate) fn open_extension_sidebar_command(&mut self, id: &str) {
        let owner = id.strip_prefix(COMMAND_PREFIX).unwrap_or_default();
        if self.select_extension_container(owner) {
            self.open_custom_views();
        } else {
            self.notify("That extension is not loaded");
        }
    }

    /// Open the active extension's container.
    pub(crate) fn open_custom_views(&mut self) {
        if !self.has_custom_views() {
            if self.offer_custom_views() {
                self.sidebar_containers.requested = true;
                self.start_empty_window_extension_services();
            }
            return;
        }
        if !self.custom_sidebar.pinned
            && let Some(index) = self.custom_sidebar.files_index()
            && !self.active_source_matches(index)
        {
            self.custom_sidebar.select_view(index);
        }
        self.sidebar_view = SidebarView::Custom;
        self.global_search_active = false;
        self.active_pane = ActivePane::Explorer;
        self.reveal_sidebar();
        self.sync_activity_bar_selection();
        self.poll_custom_sidebar();
    }

    /// Sources or their language servers changed, so no saved result is current.
    pub(crate) fn invalidate_extension_sidebars(&mut self) {
        self.custom_sidebar.invalidate();
        for container in &mut self.sidebar_containers.list {
            container.state.invalidate();
        }
    }

    pub(crate) fn active_extension_activity(&self) -> usize {
        CUSTOM_ACTIVITY_INDEX + self.sidebar_containers.active
    }

    fn sidebar_extension_hidden(&self, owner: &str) -> bool {
        self.settings_effective
            .hidden_sidebar_extensions
            .as_ref()
            .is_some_and(|hidden| hidden.iter().any(|id| id == owner))
    }

    /// Buttons in bar order. A hidden extension shows its button while open.
    pub(crate) fn extension_activity_buttons(&self) -> Vec<ActivityButton> {
        if !self.has_custom_views() {
            return if self.offer_custom_views() {
                vec![ActivityButton {
                    index: CUSTOM_ACTIVITY_INDEX,
                    cells: 1,
                }]
            } else {
                Vec::new()
            };
        }
        let open =
            (self.sidebar_view == SidebarView::Custom).then(|| self.active_extension_activity());
        self.sidebar_containers
            .list
            .iter()
            .enumerate()
            .map(|(i, container)| (CUSTOM_ACTIVITY_INDEX + i, container))
            .filter(|(index, container)| {
                open == Some(*index) || !self.sidebar_extension_hidden(&container.owner)
            })
            .map(|(index, container)| ActivityButton {
                index,
                cells: container.icon.width() as u16,
            })
            .collect()
    }

    fn container_at(&self, index: usize) -> Option<&Container> {
        self.sidebar_containers
            .list
            .get(index.checked_sub(CUSTOM_ACTIVITY_INDEX)?)
    }

    pub(crate) fn extension_activity_icon(&self, index: usize) -> &str {
        self.container_at(index)
            .map_or(GENERIC_ICON, |container| &container.icon)
    }

    pub(crate) fn extension_activity_title(&self, index: usize) -> &str {
        self.container_at(index)
            .map_or("Extension Views", |container| &container.title)
    }

    pub(crate) fn extension_activity_command(&self, index: usize) -> String {
        self.container_at(index).map_or_else(
            || "extension_views".into(),
            |container| format!("{COMMAND_PREFIX}{}", container.owner),
        )
    }

    /// The left bar spells out what a bare symbol means.
    pub(crate) fn extension_activity_caption(&self, index: usize) -> String {
        let Some(container) = self.container_at(index) else {
            return "VIEW".into();
        };
        if container.icon.width() > 1 {
            return String::new();
        }
        let word = container.title.split_whitespace().next().unwrap_or("");
        crate::ui_pickers::truncate_to_width(&word.to_uppercase(), 4)
    }

    /// Palette titles and command IDs, one per extension.
    pub(crate) fn extension_sidebar_commands(&self) -> Vec<(String, String)> {
        let buttons = if self.has_custom_views() {
            self.sidebar_containers.list.len()
        } else {
            usize::from(self.offer_custom_views())
        };
        (CUSTOM_ACTIVITY_INDEX..CUSTOM_ACTIVITY_INDEX + buttons)
            .map(|index| {
                (
                    format!("View: Show {}", self.extension_activity_title(index)),
                    self.extension_activity_command(index),
                )
            })
            .collect()
    }

    /// Right-click on the activity bar: choose which extensions keep a button.
    pub(crate) fn open_activity_context_menu(&mut self, col: u16, row: u16) {
        if !self.has_custom_views() {
            return;
        }
        self.context_menu_items = self
            .sidebar_containers
            .list
            .iter()
            .map(|container| ContextMenuItem {
                label: format!(
                    "{} {}",
                    if self.sidebar_extension_hidden(&container.owner) {
                        ' '
                    } else {
                        '✓'
                    },
                    container.title
                ),
                shortcut: String::new(),
                id: TOGGLE_ID,
                separator_after: false,
            })
            .collect();
        self.context_menu_pos = (col, row.saturating_add(1));
        self.context_menu_inner = None;
        self.context_menu_selected = 0;
        self.context_menu_scroll = 0;
        self.context_menu_button_drag = None;
        self.context_menu_active = true;
        self.clear_drag_states();
        self.reset_hover_states();
    }

    pub(crate) fn toggle_selected_sidebar_extension(&mut self) {
        let index = self.context_menu_selected;
        let Some(container) = self.sidebar_containers.list.get(index) else {
            return;
        };
        let owner = container.owner.clone();
        let hide = !self.sidebar_extension_hidden(&owner);
        self.set_sidebar_extension_hidden(&owner, hide);
        if hide
            && self.sidebar_view == SidebarView::Custom
            && self.sidebar_containers.active == index
        {
            self.sidebar_view = SidebarView::Explorer;
            self.sync_activity_bar_selection();
        }
    }

    pub(crate) fn extension_sidebar_session_key(&self) -> String {
        let bar = &self.sidebar_containers;
        bar.restore
            .as_ref()
            .or_else(|| bar.list.get(bar.active).map(|container| &container.owner))
            .map_or_else(|| "custom".into(), |owner| format!("custom:{owner}"))
    }

    /// Sessions are restored before extensions are discovered.
    pub(crate) fn restore_extension_sidebar(&mut self, owner: Option<&str>) {
        let Some(owner) = owner else { return };
        if !self.select_extension_container(owner) {
            self.sidebar_containers.restore = Some(owner.to_owned());
            if !self.has_custom_views() {
                self.custom_sidebar.status = "Loading extensions…".into();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ActivityBarPosition;

    fn install(app: &mut App, extensions: &[(&str, &str, serde_json::Value)]) {
        let temp = tempfile::tempdir().unwrap();
        for (id, name, sidebar) in extensions {
            let dir = temp.path().join(id);
            std::fs::create_dir(&dir).unwrap();
            let manifest = json!({
                "id": id, "name": name, "version": "1.0.0", "apiVersion": "3",
                "main": "main.wat", "sidebar": sidebar,
                "sidebarViews": [
                    {"id":"one","title":"One","group":"Browse"},
                    {"id":"two","title":"Two","group":"Browse"},
                    {"id":"three","title":"Three","group":"Trace"}
                ]
            });
            std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
            std::fs::write(
                dir.join("main.wat"),
                r#"(module (memory (export "memory") 1)
                    (func (export "vtcode_activate") (result i32) i32.const 0))"#,
            )
            .unwrap();
        }
        let (found, notices) =
            crate::extension_manifest::discover_extensions(&[temp.path().to_path_buf()]);
        assert_eq!(found.len(), extensions.len(), "{notices:?}");
        app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
    }

    fn pair(app: &mut App) {
        install(
            app,
            &[
                ("cpp", "C/C++ Navigator", json!({})),
                ("rtl", "RTL Navigator", json!({})),
            ],
        );
    }

    #[test]
    fn short_names_come_from_the_extension_name() {
        for (name, expected) in [
            ("RTL Navigator", "RTL"),
            ("C/C++ Navigator", "C++"),
            ("Gerrit", "Ger"),
            ("Go", "Go"),
            ("···", GENERIC_ICON),
        ] {
            assert_eq!(short_name(name), expected);
        }
    }

    #[test]
    fn every_extension_gets_its_own_button_title_and_state() {
        let mut app = App::test_new();
        pair(&mut app);
        let (cpp, rtl) = (CUSTOM_ACTIVITY_INDEX, CUSTOM_ACTIVITY_INDEX + 1);
        let buttons = app.extension_activity_buttons();
        assert_eq!(
            buttons.iter().map(|b| b.index).collect::<Vec<_>>(),
            [cpp, rtl]
        );
        assert_eq!(app.extension_activity_icon(cpp), "C++");
        assert_eq!(app.extension_activity_icon(rtl), "RTL");

        app.activate_activity_item(rtl);
        assert_eq!(app.activity_bar_selected, rtl);
        assert_eq!(app.custom_sidebar.views.len(), 3);
        assert!(app.custom_sidebar.views.iter().all(|v| v.owner == "rtl"));
        assert_eq!(app.custom_sidebar.groups.len(), 2);
        for _ in 0..3 {
            key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
            assert_eq!(app.activity_bar_selected, rtl);
        }
        app.custom_sidebar.select_view(1);
        app.custom_sidebar.filter = "clock".into();

        app.activate_activity_item(cpp);
        assert_eq!(app.activity_bar_selected, cpp);
        assert!(app.sidebar_is_visible());
        assert!(app.custom_sidebar.views.iter().all(|v| v.owner == "cpp"));
        assert_eq!(app.custom_sidebar.current, 0);
        assert!(app.custom_sidebar.filter.is_empty());

        app.activate_activity_item(rtl);
        assert_eq!(app.custom_sidebar.current, 1);
        assert_eq!(app.custom_sidebar.filter, "clock");
        app.activate_activity_item(rtl);
        assert!(
            !app.sidebar_is_visible(),
            "its own button hides the sidebar"
        );
    }

    #[test]
    fn a_hidden_container_resends_unanswered_requests() {
        let mut app = App::test_new();
        pair(&mut app);
        app.custom_sidebar.document = Some((1, 1));
        app.custom_sidebar.requests[0] = Some(7);
        app.open_extension_sidebar(1);
        app.open_extension_sidebar(0);
        assert_eq!(app.custom_sidebar.requests, [None; 2]);
        assert!(app.custom_sidebar.document.is_none());
    }

    #[test]
    fn manifest_icons_win_and_derived_ones_stay_distinct() {
        let mut app = App::test_new();
        install(
            &mut app,
            &[
                ("a", "RTL Lint", json!({})),
                ("b", "RTL Navigator", json!({})),
                ("c", "Waves", json!({"icon":"∿","title":"Waveforms"})),
            ],
        );
        let index = |i| CUSTOM_ACTIVITY_INDEX + i;
        assert_eq!(app.extension_activity_icon(index(0)), "RTL");
        assert_eq!(app.extension_activity_icon(index(1)), "RT2");
        assert_eq!(app.extension_activity_icon(index(2)), "∿");
        assert_eq!(app.extension_activity_title(index(2)), "Waveforms");
        assert_eq!(app.extension_activity_caption(index(0)), "");
        assert_eq!(app.extension_activity_caption(index(2)), "WAVE");
    }

    #[test]
    fn palette_commands_open_each_extension() {
        let mut app = App::test_new();
        pair(&mut app);
        let command = app
            .palette
            .commands
            .iter()
            .find(|command| command.name == "View: Show RTL Navigator")
            .unwrap()
            .id
            .clone();
        app.execute_palette_command(&command);
        assert_eq!(app.activity_bar_selected, CUSTOM_ACTIVITY_INDEX + 1);
        assert_eq!(app.custom_sidebar.views[0].owner, "rtl");
    }

    #[test]
    fn removing_or_adding_an_extension_keeps_the_open_one() {
        let mut app = App::test_new();
        pair(&mut app);
        app.open_extension_sidebar(1);
        app.custom_sidebar.filter = "clock".into();
        let cpp = app.extension_manager.records.remove(0);
        app.refresh_custom_views();
        assert_eq!(app.custom_sidebar.filter, "clock");
        assert_eq!(app.activity_bar_selected, CUSTOM_ACTIVITY_INDEX);
        app.extension_manager.records.insert(0, cpp);
        app.refresh_custom_views();
        assert_eq!(app.custom_sidebar.filter, "clock");
        assert_eq!(app.activity_bar_selected, CUSTOM_ACTIVITY_INDEX + 1);
        app.extension_manager.records.pop();
        app.refresh_custom_views();
        assert_eq!(app.sidebar_view, SidebarView::Explorer);
        assert_eq!(app.activity_bar_selected, 0);
    }

    #[test]
    fn sessions_reopen_the_same_extension_after_discovery() {
        let mut app = App::test_new();
        pair(&mut app);
        app.open_extension_sidebar(1);
        let session = app.build_session();
        assert_eq!(session.sidebar_view.as_deref(), Some("custom:rtl"));
        let mut restored = App::test_new();
        restored.restore_session(&session);
        assert_eq!(restored.sidebar_view, SidebarView::Custom);
        assert_eq!(
            restored.build_session().sidebar_view,
            session.sidebar_view,
            "closing early must not forget it"
        );
        pair(&mut restored);
        assert_eq!(restored.sidebar_view, SidebarView::Custom);
        assert_eq!(restored.custom_sidebar.views[0].owner, "rtl");
        assert_eq!(restored.activity_bar_selected, CUSTOM_ACTIVITY_INDEX + 1);
    }

    #[test]
    fn buttons_can_be_hidden_and_shown_from_the_context_menu() {
        let mut app = App::test_new();
        pair(&mut app);
        app.open_extension_sidebar(1);
        let toggle = |app: &mut App, row: usize| {
            app.open_activity_context_menu(0, 0);
            app.context_menu_selected = row;
            crate::input_pickers::handle_context_menu_key(app, KeyCode::Enter);
        };
        toggle(&mut app, 1);
        assert_eq!(app.sidebar_view, SidebarView::Explorer);
        assert_eq!(app.extension_activity_buttons().len(), 1);
        app.execute_palette_command("extension_views:rtl");
        assert_eq!(
            app.extension_activity_buttons().len(),
            2,
            "an open extension keeps its button"
        );
        app.activate_activity_item(0);
        assert_eq!(app.extension_activity_buttons().len(), 1);
        toggle(&mut app, 1);
        assert_eq!(app.extension_activity_buttons().len(), 2);
    }

    #[test]
    fn the_window_names_each_button_and_draws_one_extensions_tabs() {
        use crate::app_theme::EditorTheme;
        let mut app = App::test_new();
        install(
            &mut app,
            &[
                ("cpp", "C/C++ Navigator", json!({"icon":"C++"})),
                ("rtl", "RTL Navigator", json!({"icon":"RTL"})),
                ("wave", "Waveforms", json!({"icon":"∿"})),
            ],
        );
        app.show_panel = false;
        app.explorer_width = 44;
        app.tabs = vec![crate::app::Tab::new_file(crate::editor::Editor::new())];
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
        for position in [ActivityBarPosition::Top, ActivityBarPosition::Left] {
            app.activity_bar_position = position;
            for (theme, index) in [(EditorTheme::Dark, 1), (EditorTheme::Light, 2)] {
                app.colors = theme.colors();
                app.open_extension_sidebar(index);
                term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
                let buffer = term.backend().buffer();
                let text = |area: Rect| -> Vec<String> {
                    (area.y..area.bottom())
                        .map(|y| {
                            (area.x..area.right())
                                .map(|x| buffer[(x, y)].symbol())
                                .collect()
                        })
                        .collect()
                };
                let bar = text(app.activity_bar_area.unwrap()).join("\n");
                for icon in ["C++", "RTL", "∿"] {
                    assert_eq!(bar.matches(icon).count(), 1, "{bar}");
                }
                let sidebar = text(app.explorer_area.unwrap());
                let title = app.custom_sidebar.views[0].provider.clone();
                assert!(sidebar[0].contains(&title), "{sidebar:?}");
                assert_eq!(sidebar[1].matches("Browse").count(), 1, "{sidebar:?}");
                assert!(sidebar[2].contains("One") && sidebar[2].contains("Two"));
                if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
                    let name = format!("{position:?}");
                    super::super::tests::dump(&name, theme.syntax_theme_key(), buffer);
                }
            }
        }
    }

    #[test]
    fn a_dozen_extensions_stay_reachable_in_both_bar_positions() {
        let mut app = App::test_new();
        let names: Vec<_> = (0..12)
            .map(|i| (format!("ext-{i:02}"), format!("T{i:02} Tool")))
            .collect();
        let extensions: Vec<_> = names
            .iter()
            .map(|(id, name)| (id.as_str(), name.as_str(), json!({})))
            .collect();
        install(&mut app, &extensions);
        for (position, area) in [
            (ActivityBarPosition::Top, Rect::new(0, 0, 40, 1)),
            (ActivityBarPosition::Left, Rect::new(0, 0, 6, 24)),
        ] {
            app.activity_bar_position = position;
            app.activity_bar_area = Some(area);
            let (button, hidden) = crate::ui_chrome::activity_overflow_button(&app).unwrap();
            assert_eq!(button.intersection(area), button);
            let direct = crate::ui_chrome::activity_layout(
                area,
                position,
                &app.extension_activity_buttons(),
            )
            .regions;
            let mut reachable: Vec<_> = direct
                .iter()
                .map(|&(_, index)| index)
                .filter(|&index| index != crate::ui_chrome::ACTIVITY_OVERFLOW_INDEX)
                .chain(hidden.iter().copied())
                .collect();
            reachable.sort_unstable();
            assert_eq!(
                reachable,
                (0..CUSTOM_ACTIVITY_INDEX + 12).collect::<Vec<_>>()
            );
            app.open_activity_overflow();
            assert_eq!(app.context_menu_items.len(), hidden.len());
            app.context_menu_selected = hidden.len() - 1;
            crate::input_pickers::handle_context_menu_key(&mut app, KeyCode::Enter);
            assert_eq!(app.activity_bar_selected, CUSTOM_ACTIVITY_INDEX + 11);
            assert_eq!(app.custom_sidebar.views[0].owner, "ext-11");
            app.activate_activity_item(0);
        }
    }
}
