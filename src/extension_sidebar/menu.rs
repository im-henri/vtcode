//! Native right-click menus. Keep extension IDs out of the editor command
//! namespace. Only invoke a guest after the user picks a registered command.
use super::*;
use crate::app::ContextMenuItem;
use crate::extension_manifest::{EditorMenuAction, MenuCondition};
use lsp_types::Location;

pub(crate) const ID: &str = "extension_context_action";

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub(crate) struct RowAction {
    title: String,
    action: Action,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    Copy(String),
    Location(Location),
    Command(String),
    #[serde(skip)]
    View(String, Option<Location>),
    #[serde(skip)]
    Shortcut(usize, String),
    #[serde(skip)]
    Branch(usize, String),
    #[serde(skip)]
    Follow(usize, Navigation),
    #[serde(skip)]
    Toggle(String),
    #[serde(skip)]
    FoldAll(bool),
    #[serde(skip)]
    Pin,
    #[serde(skip)]
    Sources(crate::lsp::wasm::Choice),
    #[serde(skip)]
    PickSources(bool),
}

impl RowAction {
    pub(super) fn valid(&self) -> bool {
        !self.title.trim().is_empty()
            && self.title.len() <= 80
            && !self.title.chars().any(char::is_control)
            && match &self.action {
                Action::Copy(text) => {
                    !text.is_empty()
                        && text.len() <= 32 * 1024
                        && !text
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
                }
                Action::Command(id) => !id.is_empty() && id.len() <= 128,
                Action::Location(loc) => loc.uri.scheme() == "file",
                _ => false,
            }
    }

    pub(crate) fn allowed(&self, check: impl FnOnce(&str) -> bool) -> bool {
        match &self.action {
            Action::Location(loc) => check(loc.uri.as_str()),
            _ => true,
        }
    }
}

#[derive(Default)]
pub(super) struct Menu {
    entries: Vec<(String, Action)>,
    document: Option<(u64, u64)>,
    position: Option<(usize, usize)>,
}

fn document(app: &App) -> Option<(u64, u64)> {
    app.editor()
        .map(|ed| (ed.navigation_id, ed.content_version))
}

impl Menu {
    fn push(
        &mut self,
        items: &mut Vec<ContextMenuItem>,
        owner: &str,
        title: &str,
        hint: &str,
        action: Action,
    ) {
        items.push(ContextMenuItem {
            label: title.into(),
            shortcut: hint.into(),
            id: ID,
            separator_after: false,
        });
        self.entries.push((owner.into(), action));
    }
}

pub(crate) fn editor(app: &mut App, position: (usize, usize)) {
    let Some(ed) = app.editor().filter(|ed| !ed.bg_loading) else {
        return;
    };
    let word = ed
        .rope
        .get_line(position.0)
        .and_then(|line| line.get_char(position.1))
        .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '$'));
    let mut menu = Menu {
        document: document(app),
        position: Some(position),
        ..Default::default()
    };
    let mut items = Vec::new();
    for record in &app.extension_manager.records {
        let manifest = &record.manifest;
        if manifest.editor_context_menu.is_empty()
            || record.state != crate::extensions::ExtensionState::Loaded
            || record.user_unloaded
            || !manifest.enabled
        {
            continue;
        }
        let caption = manifest
            .sidebar_views
            .first()
            .and_then(|v| v.title.split_once(" · "))
            .map_or(manifest.name.as_str(), |(name, _)| name);
        let hint = clip(caption, 16);
        for item in &manifest.editor_context_menu {
            let patterns = if item.file_patterns.is_empty() {
                manifest
                    .language_server
                    .as_ref()
                    .map(|s| s.file_patterns.as_slice())
                    .unwrap_or_default()
            } else {
                item.file_patterns.as_slice()
            };
            if !patterns.is_empty()
                && !ed
                    .file_path
                    .as_deref()
                    .is_some_and(|p| crate::lsp::matches_file_patterns(patterns, p))
            {
                continue;
            }
            if !match item.when {
                MenuCondition::Word => word,
                MenuCondition::Selection => ed.has_selection(),
                MenuCondition::Always => true,
            } {
                continue;
            }
            let action = match &item.action {
                EditorMenuAction::Command(id) if record.commands.iter().any(|c| c.id == *id) => {
                    Action::Command(id.clone())
                }
                EditorMenuAction::View(id)
                    if app
                        .custom_sidebar
                        .views
                        .iter()
                        .any(|v| v.owner == manifest.id && v.id == *id) =>
                {
                    Action::View(id.clone(), None)
                }
                _ => continue,
            };
            menu.push(&mut items, &manifest.id, &item.title, &hint, action);
        }
    }
    app.custom_sidebar.menu = menu;
    if let Some(last) = items.last_mut() {
        last.separator_after = true;
        let insert = app
            .context_menu_items
            .iter()
            .position(|item| item.id == "paste")
            .map_or(0, |i| i + 1);
        app.context_menu_items.splice(insert..insert, items);
    }
}

pub(crate) struct SourcePicker {
    pub patterns: Vec<String>,
    language: String,
    file: Option<std::path::PathBuf>,
}

#[cfg(test)]
impl SourcePicker {
    pub(crate) fn test(patterns: &[&str]) -> Self {
        Self {
            patterns: patterns.iter().map(|p| p.to_string()).collect(),
            language: "test".into(),
            file: None,
        }
    }
}

pub(crate) struct SourceLaunch {
    root: std::path::PathBuf,
    owner: String,
    list: Option<std::ffi::OsString>,
}

// A choice made in an empty window opens its folder first. Wait for that
// workspace's own extension discovery before applying the selection once.
pub(crate) fn resume_sources(app: &mut App) -> bool {
    if app.workspace_opening() || app.workspaces.request.is_some() || app.bg_extension_scan_running
    {
        return false;
    }
    let Some(launch) = app.workspaces.source_launch.take() else {
        return false;
    };
    let root = &app.explorer.root;
    if crate::portable::workspace_dir(root) != crate::portable::workspace_dir(&launch.root) {
        return false;
    }
    let Some(index) = app
        .custom_sidebar
        .views
        .iter()
        .position(|v| v.source_browser && v.owner == launch.owner)
    else {
        app.notify("The source browser is unavailable in this workspace");
        return true;
    };
    let view = &app.custom_sidebar.views[index];
    let Some(language) = view.language.as_deref() else {
        return false;
    };
    use crate::lsp::wasm::Choice;
    let choice = match launch.list {
        Some(name) => Choice::List(root.join(name)),
        None => Choice::Folder(root.clone()),
    };
    if !app
        .lsp_manager
        .select_wasm_scope(language, None, choice, true)
    {
        app.notify("Could not start the source browser in this workspace");
        return true;
    }
    app.custom_sidebar.select_view(index);
    app.custom_sidebar.invalidate();
    app.open_custom_views();
    true
}

pub(super) fn pick_sources(app: &mut App, list: bool) {
    use crate::{folder_browser::Mode, lsp::wasm::Choice, text_input::TextInputId};
    let s = &app.custom_sidebar;
    let Some(language) = s.views.get(s.current).and_then(|v| v.language.as_ref()) else {
        return;
    };
    if s.pinned {
        app.notify("Unpin the view to change sources");
        return;
    }
    let Some(config) = app
        .lsp_manager
        .wasm_servers
        .get(language)
        .and_then(|p| p.source_scope.as_ref())
    else {
        return;
    };
    if list && config.file_list_patterns.is_empty() {
        return;
    }
    let start = match s.scope.as_ref().map(|info| &info.active) {
        Some(Choice::Folder(path)) => path.to_owned(),
        Some(Choice::List(path)) => path
            .parent()
            .unwrap_or(&app.lsp_manager.workspace_root)
            .to_owned(),
        None if app.has_open_folder() => app.lsp_manager.workspace_root.clone(),
        None => std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(Into::into)
            .unwrap_or_default(),
    };
    let picker = SourcePicker {
        patterns: config.file_list_patterns.clone(),
        language: language.clone(),
        file: s
            .scope
            .as_ref()
            .and_then(|i| i.file.clone())
            .filter(|_| app.active_source_matches(s.current)),
    };
    app.open_path_browser_at(
        if list {
            Mode::OpenFile
        } else {
            Mode::OpenFolder
        },
        start,
        Some(picker),
    );
    app.focus_text_input(TextInputId::FolderName);
    if !list {
        app.folder_browser.folder_anchor = Some(0);
    }
}

pub(crate) fn confirm_sources(app: &mut App, path: std::path::PathBuf) {
    confirm_sources_at(app, path, false);
}

/// `checked`: a remote path the host has already resolved and found.
pub(crate) fn confirm_sources_at(app: &mut App, path: std::path::PathBuf, checked: bool) {
    use crate::{
        folder_browser::{Action as BrowserAction, Mode},
        lsp::wasm::Choice,
    };
    if app.folder_browser.source.is_none() {
        return;
    }
    let list = app.folder_browser.mode == Mode::OpenFile;
    let empty = !app.has_open_folder();
    let remote = app.folder_browser_remote().is_some();
    if list
        && let Some(picker) = &app.folder_browser.source
        && !crate::lsp::matches_file_patterns(&picker.patterns, &path)
    {
        app.folder_browser.error = Some(format!(
            "Choose a file list matching {}",
            picker.patterns.join(", ")
        ));
        return;
    }
    if !empty && !checked && app.resolve_remote_source(&path, true) {
        return;
    }
    let root = &app.lsp_manager.workspace_root;
    let path = if empty || remote {
        path
    } else {
        crate::lsp::wasm::workspace_spelling(root, &path).unwrap_or(path)
    };
    let Some(picker) = &app.folder_browser.source else {
        return;
    };
    let error = if let Some(problem) = (!empty)
        .then(|| crate::lsp::wasm::source_path_problem(root, &path))
        .flatten()
    {
        Some(problem)
    } else if !remote && list && !path.is_file() {
        Some("Choose an existing file list.".to_owned())
    } else if !remote && !list && !path.is_dir() {
        Some("Choose an existing source folder.".to_owned())
    } else {
        None
    };
    if let Some(error) = error {
        app.folder_browser.error = Some(error);
        return;
    }
    let s = &app.custom_sidebar;
    let Some(view) = s
        .views
        .get(s.current)
        .filter(|v| v.language.as_ref() == Some(&picker.language))
    else {
        return;
    };
    let target = s
        .views
        .iter()
        .position(|v| v.owner == view.owner && v.source_browser);
    if empty && target.is_some() {
        let root = if list {
            path.parent().unwrap().to_owned()
        } else {
            path.clone()
        };
        app.workspaces.source_launch = Some(SourceLaunch {
            root: root.clone(),
            owner: view.owner.clone(),
            list: list.then(|| path.file_name().unwrap().to_owned()),
        });
        app.folder_browser_action(BrowserAction::Close);
        app.workspaces.request = Some(crate::app_workspaces::Request::Open(root));
        return;
    }
    let choice = if list {
        Choice::List(path)
    } else {
        Choice::Folder(path)
    };
    if picker.file.is_some()
        && s.scope.as_ref().and_then(|info| info.file.as_ref()) != picker.file.as_ref()
        || !app.lsp_manager.select_wasm_scope(
            &picker.language,
            picker.file.as_deref(),
            choice,
            target.is_some(),
        )
    {
        app.folder_browser.error =
            Some("The active source changed. Cancel and reopen this picker.".into());
        return;
    }
    app.folder_browser_action(BrowserAction::Close);
    if let Some(index) = target {
        app.custom_sidebar.select_view(index);
    }
    refresh_sources(app);
}

pub(super) fn refresh(app: &mut App) {
    if let Some(info) = &app.custom_sidebar.scope {
        apply_choice(app, info.active.clone());
    }
}

fn apply_choice(app: &mut App, choice: crate::lsp::wasm::Choice) {
    let s = &app.custom_sidebar;
    if let Some(language) = s.views.get(s.current).and_then(|v| v.language.as_deref())
        && let Some(info) = &s.scope
        && (choice == info.active || info.options.contains(&choice))
    {
        let file = info
            .file
            .as_deref()
            .filter(|_| app.active_source_matches(s.current));
        let independent = file.is_none()
            || (choice == info.active && file.is_some_and(|path| !info.contains(path)));
        if app
            .lsp_manager
            .select_wasm_scope(language, file, choice, independent)
        {
            refresh_sources(app);
            return;
        }
    }
    app.notify("Source selection changed. Open the menu again.");
}

fn refresh_sources(app: &mut App) {
    let state = &mut app.custom_sidebar;
    state.invalidate();
    if state.file_browser() {
        state.filter.clear();
        state.folded.clear();
    }
    app.lsp_inlay_hints.clear();
    app.lsp_document_links.clear();
    app.lsp_document_links_last_version = u64::MAX;
    app.poll_custom_sidebar();
}

pub(super) fn sources(app: &mut App, x: u16, y: u16) {
    use crate::lsp::wasm::Choice;
    let s = &app.custom_sidebar;
    let Some(view) = s.views.get(s.current) else {
        return;
    };
    if s.pinned {
        app.notify("Unpin the view to change sources");
        return;
    }
    let mut menu = Menu {
        document: document(app),
        ..Default::default()
    };
    let mut items = Vec::new();
    menu.push(
        &mut items,
        &view.owner,
        "Choose folder…",
        "",
        Action::PickSources(false),
    );
    if view.file_lists {
        menu.push(
            &mut items,
            &view.owner,
            "Choose file list…",
            "",
            Action::PickSources(true),
        );
    }
    if let Some(info) = &s.scope {
        items.last_mut().unwrap().separator_after = true;
        let name = source_name(info.active.path());
        menu.push(
            &mut items,
            &view.owner,
            "Refresh sources",
            &symbol_label(&name, 24),
            Action::Sources(info.active.clone()),
        );
        if app.active_source_matches(s.current)
            && let Some(folder) = info.file.as_deref().and_then(|file| file.parent())
        {
            let title = if folder == app.lsp_manager.workspace_root {
                "Use current folder (Workspace)"
            } else {
                "Use current file’s folder"
            };
            menu.push(
                &mut items,
                &view.owner,
                title,
                "",
                Action::Sources(Choice::Folder(folder.to_owned())),
            );
        }
        if app.active_source_matches(s.current) {
            // A few nearby shortcuts are useful. Ancestors are available in the picker.
            let mut names = std::collections::HashSet::new();
            for choice in info
                .options
                .iter()
                .filter(|c| matches!(c, Choice::List(_)) && **c != info.active)
                .filter(|c| names.insert(c.path().file_name()))
                .take(3)
            {
                let name = source_name(choice.path());
                menu.push(
                    &mut items,
                    &view.owner,
                    &format!("Use {}", symbol_label(&name, 34)),
                    "",
                    Action::Sources(choice.clone()),
                );
            }
        }
    }
    app.custom_sidebar.menu = menu;
    app.active_pane = ActivePane::Explorer;
    app.context_menu_pos = (x, y);
    app.context_menu_inner = None;
    app.context_menu_scroll = 0;
    app.context_menu_selected = 0;
    app.context_menu_items = items;
    app.context_menu_active = true;
}

pub(crate) fn sidebar(app: &mut App, x: u16, y: u16) {
    let Some(area) = app.explorer_area else {
        return;
    };
    if app.custom_sidebar.has_sources() && y == area.y + app.custom_sidebar.scope_row() as u16 {
        sources(app, x, y);
        return;
    }
    let mut menu = Menu {
        document: document(app),
        ..Default::default()
    };
    let state = &mut app.custom_sidebar;
    let Some(view) = state.views.get(state.current) else {
        return;
    };
    let owner = &view.owner;
    let mut items = Vec::new();
    let first = area.y + state.first_row() as u16;
    if let Some(offset) = y
        .checked_sub(first)
        .map(usize::from)
        .filter(|&n| n < state.height)
        && let Some(&idx) = state.visible.get(state.scroll + offset)
    {
        state.selected = state.scroll + offset;
        let row = state.row(idx);
        if row.kind == "section" {
            if state.filter.is_empty() {
                menu.push(
                    &mut items,
                    owner,
                    match (view.source_browser, state.is_folded(row)) {
                        (true, true) => "Expand folder",
                        (true, false) => "Collapse folder",
                        (false, true) => "Expand section",
                        (false, false) => "Collapse section",
                    },
                    "Enter",
                    Action::Toggle(row.label.clone()),
                );
            }
        } else {
            if let Some(key) = state.branch_at(idx) {
                let expanded = state.trail.expanded.contains(key);
                menu.push(
                    &mut items,
                    owner,
                    if expanded {
                        "Collapse branch"
                    } else {
                        "Expand branch"
                    },
                    if expanded { "←" } else { "→" },
                    Action::Branch(idx, key.into()),
                );
            }
            let primary = state.row_target(idx, area.width as usize, None);
            if let RowTarget::View(next) = primary {
                let v = &state.views[next];
                menu.push(
                    &mut items,
                    owner,
                    &format!("Show {}", v.caption()),
                    "Enter",
                    Action::Shortcut(idx, v.id.clone()),
                );
            }
            if let Some(nav) = &row.navigation
                && state.can_navigate(idx)
            {
                menu.push(
                    &mut items,
                    owner,
                    if matches!(nav, Navigation::Back(_)) {
                        "Go back in sidebar"
                    } else {
                        "Follow in sidebar"
                    },
                    if primary == RowTarget::Follow {
                        "Enter"
                    } else {
                        "Shift+Enter"
                    },
                    Action::Follow(idx, nav.clone()),
                );
            }
            if let Some(loc) = &row.location {
                menu.push(
                    &mut items,
                    owner,
                    if view.source_browser {
                        "Open file"
                    } else {
                        "Go to source"
                    },
                    if primary == RowTarget::Source {
                        "Enter"
                    } else {
                        "F12"
                    },
                    Action::Location(loc.clone()),
                );
            } else if let Some(id) = &row.command {
                menu.push(
                    &mut items,
                    owner,
                    "Run command",
                    "Enter",
                    Action::Command(id.clone()),
                );
            }
            for item in &row.actions {
                let title = if matches!(item.action, Action::Copy(_)) {
                    format!("Copy {}", item.title)
                } else {
                    item.title.clone()
                };
                menu.push(&mut items, owner, &title, "", item.action.clone());
            }
            if let Some(loc) = &row.location {
                for other in state
                    .views
                    .iter()
                    .filter(|v| {
                        v.owner == *owner
                            && v.id != view.id
                            && !v.source_browser
                            && v.inspect
                            && v.language.is_some()
                    })
                    .take(if view.source_browser { 1 } else { 5 })
                {
                    let tab = other.title.rsplit(" · ").next().unwrap_or(&other.title);
                    let label = if view.source_browser {
                        format!("Open file and show {tab}")
                    } else {
                        format!("Go to source and show {tab}")
                    };
                    menu.push(
                        &mut items,
                        owner,
                        &label,
                        "",
                        Action::View(other.id.clone(), Some(loc.clone())),
                    );
                }
            }
            menu.push(
                &mut items,
                owner,
                if view.source_browser && row.location.is_some() {
                    "Copy file name"
                } else {
                    "Copy label"
                },
                "Ctrl+C",
                Action::Copy(row.label.clone()),
            );
            if !view.source_browser
                && let Some(loc) = &row.location
                && let Ok(path) = loc.uri.to_file_path()
            {
                menu.push(
                    &mut items,
                    owner,
                    "Copy source location",
                    "",
                    Action::Copy(format!(
                        "{}:{}",
                        app.remote_workspace
                            .as_ref()
                            .and_then(|remote| remote.context_path(&path).ok())
                            .unwrap_or_else(|| path.display().to_string()),
                        u64::from(loc.range.start.line) + 1
                    )),
                );
            }
            if let Some(last) = items.last_mut() {
                last.separator_after = true;
            }
        }
    }
    let split = items.len();
    if !view.source_browser && state.document.is_some() && state.requests == [None; 2] {
        menu.push(
            &mut items,
            owner,
            if state.pinned {
                "Resume following"
            } else {
                "Pin this view"
            },
            "Space",
            Action::Pin,
        );
    }
    if state.filter.is_empty()
        && state
            .inspect
            .iter()
            .chain(&state.outline)
            .any(|r| r.kind == "section")
    {
        menu.push(&mut items, owner, "Expand all", "", Action::FoldAll(false));
        menu.push(&mut items, owner, "Collapse all", "", Action::FoldAll(true));
    }
    if items.is_empty() {
        return;
    }
    if items.len() == split {
        items.last_mut().unwrap().separator_after = false;
    }
    state.menu = menu;
    app.active_pane = ActivePane::Explorer;
    app.context_menu_pos = (x, y);
    app.context_menu_inner = None;
    app.context_menu_scroll = 0;
    app.context_menu_selected = 0;
    app.context_menu_items = items;
    app.context_menu_active = true;
}

pub(super) fn copy(app: &mut App, text: String) {
    let failed = crate::clipboard::set_text(&text).is_err();
    crate::clipboard::remember_line_copy(&text, false);
    app.push_clipboard_history(&text);
    if let Some(ed) = app.editor_mut() {
        ed.clipboard = text;
        ed.clipboard_is_line = false;
        ed.clipboard_failed = failed;
    }
    if failed {
        app.notify_copy_failure();
    } else {
        app.notify("Copied to clipboard");
    }
}

pub(crate) fn execute(app: &mut App) {
    let menu = std::mem::take(&mut app.custom_sidebar.menu);
    let index = app.context_menu_items[..app.context_menu_selected]
        .iter()
        .filter(|item| item.id == ID)
        .count();
    let Some((owner, action)) = menu.entries.into_iter().nth(index) else {
        return;
    };
    if menu.document != document(app)
        || !app.extension_manager.records.iter().any(|r| {
            r.manifest.id == owner
                && r.state == crate::extensions::ExtensionState::Loaded
                && r.manifest.enabled
                && !r.user_unloaded
        })
    {
        app.notify("Context changed. Open the menu again.");
        return;
    }
    match action {
        Action::Command(id) => {
            let path = app
                .editor()
                .and_then(|ed| ed.file_path.clone())
                .filter(|_| app.remote_workspace.is_none());
            app.run_extension_command_at_position(&owner, &id, path.as_deref(), menu.position);
        }
        Action::Copy(text) => copy(app, text),
        Action::Location(loc) => {
            navigation::open_source(app, &loc);
        }
        Action::View(id, loc) => {
            let Some(index) = app
                .custom_sidebar
                .views
                .iter()
                .position(|v| v.owner == owner && v.id == id)
            else {
                return;
            };
            if let Some(loc) = loc
                && !jump(app, &loc)
            {
                return;
            }
            if let Some((line, col)) = menu.position
                && let Some(ed) = app.editor_mut()
            {
                if (line, col) != (ed.cursor_line, ed.cursor_col) {
                    ed.clear_selection();
                    ed.set_mouse_cursor(line, col);
                }
            }
            let state = &mut app.custom_sidebar;
            state.select_view(index);
            state.invalidate();
            state.filter.clear();
            state.scroll = 0;
            state.selected = 0;
            state.rebuild();
            app.open_custom_views();
        }
        Action::Shortcut(idx, id) => {
            let s = &mut app.custom_sidebar;
            if s.can_navigate(idx)
                && let RowTarget::View(next) = s.row_target(idx, 0, None)
                && s.views[next].owner == owner
                && s.views[next].id == id
            {
                s.switch_view(next, true);
                app.open_custom_views();
            }
        }
        Action::Follow(idx, nav) => {
            let s = &mut app.custom_sidebar;
            if s.views.get(s.current).is_some_and(|v| v.owner == owner)
                && s.can_navigate(idx)
                && s.row(idx).navigation.as_ref() == Some(&nav)
            {
                s.navigate(nav);
            }
        }
        Action::Branch(idx, key) => {
            let s = &mut app.custom_sidebar;
            if s.views.get(s.current).is_some_and(|v| v.owner == owner)
                && s.branch_at(idx) == Some(&key)
            {
                s.toggle_branch(idx);
            }
        }
        Action::Pin => app.custom_sidebar.toggle_pin(),
        Action::PickSources(list) => pick_sources(app, list),
        Action::Sources(choice) => {
            let state = &app.custom_sidebar;
            if state
                .views
                .get(state.current)
                .is_some_and(|v| v.owner == owner)
            {
                apply_choice(app, choice);
            }
        }
        Action::Toggle(name) => app.custom_sidebar.toggle_section(name),
        Action::FoldAll(fold) => {
            let state = &mut app.custom_sidebar;
            state.folded = state
                .inspect
                .iter()
                .chain(&state.outline)
                .filter(|r| r.kind == "section" && r.collapsed != fold)
                .map(|r| r.label.clone())
                .collect();
            state.scroll = 0;
            state.selected = 0;
            state.rebuild();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Tab, editor::Editor};
    use crossterm::event::KeyCode;

    fn choose(app: &mut App, label: &str) {
        app.context_menu_selected = app
            .context_menu_items
            .iter()
            .position(|i| i.label == label)
            .unwrap();
        crate::input_pickers::handle_context_menu_key(app, KeyCode::Enter);
    }

    #[test]
    fn editor_actions_filter_and_send_click_and_selection_to_wasm() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let manifest = json!({
            "id":"menu-test","name":"Board","version":"1.0.0","apiVersion":"3","main":"board.wat",
            "sidebarViews":[{"id":"board","title":"Board"}],
            "editorContextMenu":[
                {"title":"Inspect selection","when":"selection","filePatterns":["*.sv"],"action":{"command":"probe"}},
                {"title":"Unknown","action":{"command":"not-registered"}},
                {"title":"Open board","when":"word","filePatterns":["*.sv"],"action":{"view":"board"}}
            ]
        });
        std::fs::write(root.join("extension.json"), manifest.to_string()).unwrap();
        std::fs::write(
            root.join("board.wat"),
            r#"(module
          (import "vtcode" "host_register_command" (func $reg (param i32 i32 i32 i32)))
          (import "vtcode" "host_cursor_col" (func $col (result i32)))
          (import "vtcode" "host_selection_end_col" (func $end (result i32)))
          (import "vtcode" "host_set_status" (func $status (param i32 i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "probeok")
          (func (export "vtcode_activate") (result i32)
            i32.const 0 i32.const 5 i32.const 0 i32.const 5 call $reg i32.const 0)
          (func (export "vtcode_run_command") (param i32) (result i32)
            call $col i32.const 2 i32.eq call $end i32.const 5 i32.eq i32.and
            if i32.const 5 i32.const 2 call $status end i32.const 0))"#,
        )
        .unwrap();
        let mut app = App::test_new();
        let (found, notices) =
            crate::extension_manifest::discover_extensions(&[root.to_path_buf()]);
        let notices = app.extension_manager.sync_discovered(found, notices);
        app.refresh_palette_commands();
        assert!(app.has_custom_views(), "{notices:?}");
        let mut ed = Editor::test_with_text("clock + reset");
        ed.file_path = Some(root.join("a.txt"));
        app.tabs = vec![Tab::new_file(ed)];
        app.active_tab = 0;
        app.code_area = Some(Rect::new(0, 0, 50, 12));
        let click = |app: &mut App, x| crate::mouse_selection::handle_right_button_down(app, x, 0);
        click(&mut app, 2);
        assert!(app.context_menu_items.iter().all(|i| i.id != ID));
        app.tabs[0].editor.file_path = Some(root.join("a.sv"));
        click(&mut app, 5);
        assert!(app.context_menu_items.iter().all(|i| i.id != ID));
        let ed = &mut app.tabs[0].editor;
        ed.set_cursor(0, 5);
        ed.selection_anchor = Some((0, 0));
        click(&mut app, 2);
        assert_eq!(
            app.context_menu_items.iter().filter(|i| i.id == ID).count(),
            2
        );
        assert_eq!(app.editor().unwrap().selection_range(), Some((0, 0, 0, 5)));
        choose(&mut app, "Inspect selection");
        app.wait_for_background(std::time::Duration::from_secs(8), |a| {
            !a.extension_manager.busy_extension_ids.contains("menu-test")
        });
        assert_eq!(app.extension_views()[0].status_text, "ok");
        click(&mut app, 2);
        app.tabs[0].editor.content_version += 1;
        choose(&mut app, "Open board");
        assert_ne!(app.sidebar_view, SidebarView::Custom);
        click(&mut app, 2);
        choose(&mut app, "Open board");
        assert_eq!(app.sidebar_view, SidebarView::Custom);
        assert_eq!(app.editor().unwrap().cursor_col, 2);
    }

    #[test]
    fn row_actions_validate_and_respect_document_allowlist() {
        let rows = decode(json!([{"label":"clock","actions":[
            {"title":"port","action":{"copy":"clk"}},
            {"title":"bad\nlabel","action":{"copy":"no"}},
            {"title":"jump","action":{"location":{"uri":"file:///x.sv","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":3}}}}}
        ]}]));
        assert_eq!(rows[0].actions.len(), 2);
        assert!(rows[0].actions[0].allowed(|_| false));
        assert!(!rows[0].actions[1].allowed(|_| false));
    }
}
